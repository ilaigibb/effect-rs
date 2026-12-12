//! The client: Effect's `RpcClient.make`. Calls are typed by the group's RPCs, failures come back
//! as [`RpcError`], and dropping a call or a stream interrupts it on the server, as interrupting
//! an Effect client call does.

use std::any::Any;
use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::marker::PhantomData;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};

use futures_util::Stream;
use rsfx::tracer::{self, Span};
use rsfx::{Cause, Defect, Exit, Reason};
use serde_json::{Map, Value, json};
use tokio::sync::oneshot;

use crate::rpc::Headers;
use crate::rpc::rpc_message::{RequestId, headers_to_value};
use crate::rpc::rpc_middleware::BoxFuture;
use crate::rpc::{Member, Rpc, RpcClientError, RpcGroup, Streaming, Unary};
use crate::schema::SchemaError;

/// Values a stream may hold before the client stops acknowledging chunks, which pauses the
/// server: Effect's default `streamBufferSize`.
const STREAM_BUFFER: usize = 16;

/// Why a call did not succeed.
#[derive(Debug, Clone, PartialEq)]
pub enum RpcError<E> {
    /// The RPC's typed failure.
    Failure(E),
    /// The server died, crashed, or sent something this client could not decode.
    Defect(Defect),
    /// The request was interrupted on the server.
    Interrupted,
    /// The transport failed.
    Client(RpcClientError),
}

impl<E> From<Cause<E>> for RpcError<E> {
    /// Keeps the most important reason, as `Cause.squash`.
    fn from(cause: Cause<E>) -> Self {
        match cause.squash() {
            Reason::Fail { error } => Self::Failure(error),
            Reason::Die { defect } => Self::Defect(defect),
            Reason::Interrupt { .. } => Self::Interrupted,
        }
    }
}

impl<E: fmt::Debug> fmt::Display for RpcError<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Failure(error) => write!(f, "RPC failed: {error:?}"),
            Self::Defect(defect) => write!(f, "RPC died: {defect}"),
            Self::Interrupted => f.write_str("RPC was interrupted"),
            Self::Client(error) => write!(f, "{error}"),
        }
    }
}

impl<E: fmt::Debug> std::error::Error for RpcError<E> {}

/// Per-call options, as the options argument of an Effect client call.
#[derive(Debug, Clone, Default)]
pub struct CallOptions {
    pub headers: Headers,
    /// The span to continue. Without one the call continues the
    /// [current span](rsfx::tracer::current_span), or starts a new trace when there is none, as
    /// Effect's client does.
    pub parent: Option<Span>,
}

impl CallOptions {
    pub fn header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers.set(name, value);
        self
    }

    pub fn parent(mut self, parent: Span) -> Self {
        self.parent = Some(parent);
        self
    }
}

/// How a client reaches a server. Implemented by the memory, websocket and HTTP protocols.
pub(crate) trait Transport: Send + Sync + 'static {
    /// Sends one message. Responses come back through the [`Dispatcher`] the transport was
    /// built with.
    fn send(&self, message: Value) -> BoxFuture<'static, Result<(), RpcClientError>>;
    /// Whether the server waits for an `Ack` per stream chunk.
    fn supports_ack(&self) -> bool;
}

/// How a call ended: the server's `Exit`, or a transport failure.
enum Reply {
    Exit(Exit<Value, Value>),
    Client(RpcClientError),
}

enum Entry {
    Unary {
        discard: bool,
        reply: oneshot::Sender<Reply>,
    },
    Stream(Arc<Mutex<StreamState>>),
}

/// A stream value, decoded as the stream's type when its chunk arrives.
type Decoded = Box<dyn Any + Send>;

struct StreamState {
    decode: fn(Value) -> Result<Decoded, SchemaError>,
    values: VecDeque<Decoded>,
    end: Option<Reply>,
    waker: Option<Waker>,
    ack_owed: bool,
}

impl StreamState {
    fn new<R: Rpc>() -> Self {
        Self {
            decode: |value| Ok(Box::new(R::decode_success(value)?)),
            values: VecDeque::new(),
            end: None,
            waker: None,
            ack_owed: false,
        }
    }

    fn finish(&mut self, end: Reply) {
        self.end = Some(end);
        if let Some(waker) = self.waker.take() {
            waker.wake();
        }
    }
}

/// Routes server messages to the calls waiting for them. Shared by the client and its transport.
#[derive(Clone, Default)]
pub(crate) struct Dispatcher {
    entries: Arc<Mutex<HashMap<RequestId, Entry>>>,
    /// The client's transport, for the acks and interrupts the dispatcher sends itself.
    transport: Arc<Mutex<Option<Arc<dyn Transport>>>>,
}

impl Dispatcher {
    /// Handles one message from the server.
    pub(crate) fn dispatch(&self, message: Value) {
        match message.get("_tag").and_then(Value::as_str) {
            Some("Chunk") => {
                let Some(request_id) = message.get("requestId").and_then(RequestId::from_value)
                else {
                    return;
                };
                let Some(Value::Array(values)) = message.get("values") else {
                    return;
                };
                let entries = self.entries.lock().unwrap();
                let Some(Entry::Stream(stream)) = entries.get(&request_id) else {
                    return;
                };
                let stream = Arc::clone(stream);
                drop(entries);
                let mut state = stream.lock().unwrap();
                match values
                    .iter()
                    .cloned()
                    .map(state.decode)
                    .collect::<Result<Vec<_>, _>>()
                {
                    Ok(values) => state.values.extend(values),
                    // Effect drops the chunk unacknowledged, fails the stream and interrupts
                    // the request.
                    Err(error) => {
                        let defect = format!("Invalid stream value from server: {error}");
                        state.finish(Reply::Exit(Exit::die(defect)));
                        drop(state);
                        if self.entries.lock().unwrap().remove(&request_id).is_some() {
                            self.send(
                                json!({ "_tag": "Interrupt", "requestId": request_id.to_value() }),
                            );
                        }
                        return;
                    }
                }
                let ack = state.values.len() <= STREAM_BUFFER;
                state.ack_owed = !ack;
                // Wake after deciding the ack: the consumer may owe it next.
                let waker = state.waker.take();
                drop(state);
                if ack {
                    self.ack(request_id);
                }
                if let Some(waker) = waker {
                    waker.wake();
                }
            }
            Some("Exit") => {
                let Some(request_id) = message.get("requestId").and_then(RequestId::from_value)
                else {
                    return;
                };
                let Some(entry) = self.entries.lock().unwrap().remove(&request_id) else {
                    return;
                };
                let exit = serde_json::from_value::<Exit<Value, Value>>(message["exit"].clone())
                    .unwrap_or_else(|error| {
                        Exit::die(format!("Invalid Exit from server: {error}"))
                    });
                match entry {
                    // A discarded call's success is its acknowledgement and carries no value.
                    Entry::Unary {
                        discard: true,
                        reply,
                    } if exit.is_success() => {
                        let _ = reply.send(Reply::Exit(Exit::succeed(Value::Null)));
                    }
                    Entry::Unary { reply, .. } => {
                        let _ = reply.send(Reply::Exit(exit));
                    }
                    Entry::Stream(stream) => stream.lock().unwrap().finish(Reply::Exit(exit)),
                }
            }
            Some("Defect") => {
                let defect = Defect(message.get("defect").cloned().unwrap_or(Value::Null));
                self.fail_all(|| Reply::Exit(Exit::die(defect.clone())));
            }
            _ => {}
        }
    }

    /// Fails every waiting call, for a transport that broke.
    pub(crate) fn fail_all_client(&self, error: RpcClientError) {
        self.fail_all(|| Reply::Client(error.clone()));
    }

    fn fail_all(&self, end: impl Fn() -> Reply) {
        let entries: Vec<_> = self
            .entries
            .lock()
            .unwrap()
            .drain()
            .map(|(_, entry)| entry)
            .collect();
        for entry in entries {
            match entry {
                Entry::Unary { reply, .. } => {
                    let _ = reply.send(end());
                }
                Entry::Stream(stream) => stream.lock().unwrap().finish(end()),
            }
        }
    }

    fn send(&self, message: Value) {
        if let Some(transport) = self.transport.lock().unwrap().clone() {
            tokio::spawn(transport.send(message));
        }
    }

    fn ack(&self, request_id: RequestId) {
        let supports_ack = self
            .transport
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|transport| transport.supports_ack());
        if supports_ack {
            self.send(json!({ "_tag": "Ack", "requestId": request_id.to_value() }));
        }
    }
}

/// A client for group `G`.
pub struct RpcClient<G: RpcGroup> {
    inner: Arc<ClientInner>,
    group: PhantomData<fn() -> G>,
}

impl<G: RpcGroup> Clone for RpcClient<G> {
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
            group: PhantomData,
        }
    }
}

struct ClientInner {
    transport: Arc<dyn Transport>,
    dispatcher: Dispatcher,
    next_id: AtomicU64,
}

impl Drop for ClientInner {
    fn drop(&mut self) {
        // Break the cycle through the dispatcher so the transport can shut down.
        self.dispatcher.transport.lock().unwrap().take();
    }
}

fn decode_reply<A, E>(
    reply: Reply,
    decode: fn(Value) -> Result<A, SchemaError>,
    decode_failure: fn(Value) -> Result<E, SchemaError>,
) -> Result<A, RpcError<E>> {
    let exit = match reply {
        Reply::Exit(exit) => exit,
        Reply::Client(error) => return Err(RpcError::Client(error)),
    };
    match exit {
        Exit::Success { value } => decode(value).map_err(|error| {
            RpcError::Defect(Defect::message(format!(
                "Invalid success from server: {error}"
            )))
        }),
        Exit::Failure { cause } => Err(RpcError::from(decode_cause(cause, decode_failure))),
    }
}

fn decode_cause<E>(
    cause: Cause<Value>,
    decode_failure: fn(Value) -> Result<E, SchemaError>,
) -> Cause<E> {
    Cause {
        reasons: cause
            .reasons
            .into_iter()
            .map(|reason| match reason {
                Reason::Fail { error } => match decode_failure(error) {
                    Ok(error) => Reason::Fail { error },
                    Err(issue) => Reason::Die {
                        defect: Defect::message(format!("Invalid error from server: {issue}")),
                    },
                },
                Reason::Die { defect } => Reason::Die { defect },
                Reason::Interrupt { fiber_id } => Reason::Interrupt { fiber_id },
            })
            .collect(),
    }
}

impl<G: RpcGroup> RpcClient<G> {
    pub(crate) fn from_transport(transport: Arc<dyn Transport>, dispatcher: Dispatcher) -> Self {
        *dispatcher.transport.lock().unwrap() = Some(Arc::clone(&transport));
        Self {
            inner: Arc::new(ClientInner {
                transport,
                dispatcher,
                next_id: AtomicU64::new(0),
            }),
            group: PhantomData,
        }
    }

    /// Calls a unary RPC.
    pub async fn call<R>(&self, payload: R) -> Result<R::Success, RpcError<R::Failure>>
    where
        R: Rpc<Kind = Unary> + Member<G>,
    {
        self.call_with(payload, CallOptions::default()).await
    }

    pub async fn call_with<R>(
        &self,
        payload: R,
        options: CallOptions,
    ) -> Result<R::Success, RpcError<R::Failure>>
    where
        R: Rpc<Kind = Unary> + Member<G>,
    {
        decode_reply(
            self.unary(R::TAG, payload, options, false).await?,
            R::decode_success,
            R::decode_failure,
        )
    }

    /// Sends a unary RPC and returns once the server has started its handler, without waiting
    /// for the result, as Effect's `discard: true`.
    pub async fn discard<R>(
        &self,
        payload: R,
        options: CallOptions,
    ) -> Result<(), RpcError<R::Failure>>
    where
        R: Rpc<Kind = Unary> + Member<G>,
    {
        decode_reply(
            self.unary(R::TAG, payload, options, true).await?,
            |value| {
                serde_json::from_value(value).map_err(|error| SchemaError::Serde(error.to_string()))
            },
            R::decode_failure,
        )
    }

    async fn unary<E>(
        &self,
        tag: &'static str,
        payload: impl serde::Serialize,
        options: CallOptions,
        discard: bool,
    ) -> Result<Reply, RpcError<E>> {
        let (id, request) = self.request(tag, payload, options, discard)?;
        let (reply, response) = oneshot::channel();
        self.inner
            .dispatcher
            .entries
            .lock()
            .unwrap()
            .insert(id.clone(), Entry::Unary { discard, reply });
        let mut guard = InterruptOnDrop {
            inner: Arc::clone(&self.inner),
            id: Some(id.clone()),
        };
        if let Err(error) = self.inner.transport.send(request).await {
            self.inner.dispatcher.entries.lock().unwrap().remove(&id);
            guard.disarm();
            return Err(RpcError::Client(error));
        }
        let exit = response.await;
        guard.disarm();
        exit.map_err(|_| RpcError::Client(RpcClientError::Closed))
    }

    /// Calls a streaming RPC. The request is sent when the stream is first polled.
    pub fn stream<R>(&self, payload: R) -> RpcStream<R::Success, R::Failure>
    where
        R: Rpc<Kind = Streaming> + Member<G>,
    {
        self.stream_with(payload, CallOptions::default())
    }

    pub fn stream_with<R>(
        &self,
        payload: R,
        options: CallOptions,
    ) -> RpcStream<R::Success, R::Failure>
    where
        R: Rpc<Kind = Streaming> + Member<G>,
    {
        let (request, failed) = match self.request(R::TAG, payload, options, false) {
            Ok(request) => (Some(request), None),
            Err(error) => (None, Some(error)),
        };
        RpcStream {
            inner: Arc::clone(&self.inner),
            state: Arc::new(Mutex::new(StreamState::new::<R>())),
            request,
            sending: None,
            guard: None,
            failed,
            done: false,
            decode_failure: R::decode_failure,
            item: PhantomData,
        }
    }

    fn request<E>(
        &self,
        tag: &'static str,
        payload: impl serde::Serialize,
        options: CallOptions,
        discard: bool,
    ) -> Result<(RequestId, Value), RpcError<E>> {
        let payload = serde_json::to_value(payload).map_err(|error| {
            RpcError::Defect(Defect::message(format!(
                "Failed to encode payload: {error}"
            )))
        })?;
        let id = RequestId::from(self.inner.next_id.fetch_add(1, Ordering::Relaxed));
        let span = options
            .parent
            .or_else(tracer::current_span)
            .map_or_else(Span::root, |parent| parent.child());
        // Key order matches what Effect's client writes.
        let mut request = Map::new();
        request.insert("_tag".into(), "Request".into());
        request.insert("id".into(), id.to_value());
        request.insert("tag".into(), tag.into());
        request.insert("payload".into(), payload);
        request.insert("traceId".into(), span.trace_id.into());
        request.insert("spanId".into(), span.span_id.into());
        request.insert("sampled".into(), span.sampled.into());
        request.insert("headers".into(), headers_to_value(&options.headers));
        if discard {
            request.insert("discard".into(), true.into());
        }
        Ok((id, Value::Object(request)))
    }
}

/// Sends `Interrupt` for a call dropped before it finished.
struct InterruptOnDrop {
    inner: Arc<ClientInner>,
    id: Option<RequestId>,
}

impl InterruptOnDrop {
    fn disarm(&mut self) {
        self.id = None;
    }
}

impl Drop for InterruptOnDrop {
    fn drop(&mut self) {
        let Some(id) = self.id.take() else { return };
        if self
            .inner
            .dispatcher
            .entries
            .lock()
            .unwrap()
            .remove(&id)
            .is_none()
        {
            return;
        }
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(
                self.inner
                    .transport
                    .send(json!({ "_tag": "Interrupt", "requestId": id.to_value() })),
            );
        }
    }
}

/// The values of a streaming call. Dropping it before it ends interrupts the call.
// Values are held as `Any` once decoded. Bounding `A` here, not only on the impls, implies the
// bound wherever an `RpcStream<A, E>` is taken, so code generic over one need not repeat it.
pub struct RpcStream<A: 'static, E> {
    inner: Arc<ClientInner>,
    state: Arc<Mutex<StreamState>>,
    /// The request, until the first poll sends it.
    request: Option<(RequestId, Value)>,
    /// The send in flight. Over HTTP it lasts the whole exchange while values arrive.
    sending: Option<BoxFuture<'static, Result<(), RpcClientError>>>,
    guard: Option<InterruptOnDrop>,
    failed: Option<RpcError<E>>,
    done: bool,
    decode_failure: fn(Value) -> Result<E, SchemaError>,
    item: PhantomData<fn() -> A>,
}

impl<A, E> Unpin for RpcStream<A, E> {}

impl<A, E> RpcStream<A, E> {
    fn end(
        &mut self,
        item: Option<Result<A, RpcError<E>>>,
    ) -> Poll<Option<Result<A, RpcError<E>>>> {
        self.done = true;
        self.sending = None;
        if let Some(guard) = self.guard.as_mut() {
            guard.disarm();
        }
        Poll::Ready(item)
    }
}

impl<A, E> Stream for RpcStream<A, E>
where
    E: serde::de::DeserializeOwned,
{
    type Item = Result<A, RpcError<E>>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        if self.done {
            return Poll::Ready(None);
        }
        if let Some(error) = self.failed.take() {
            return self.end(Some(Err(error)));
        }
        if let Some((id, request)) = self.request.take() {
            let entry = Entry::Stream(Arc::clone(&self.state));
            self.inner
                .dispatcher
                .entries
                .lock()
                .unwrap()
                .insert(id.clone(), entry);
            self.guard = Some(InterruptOnDrop {
                inner: Arc::clone(&self.inner),
                id: Some(id),
            });
            self.sending = Some(self.inner.transport.send(request));
        }
        if let Some(sending) = self.sending.as_mut() {
            match sending.as_mut().poll(cx) {
                Poll::Pending => {}
                Poll::Ready(Ok(())) => self.sending = None,
                Poll::Ready(Err(error)) => {
                    if let Some(id) = self.guard.as_ref().and_then(|guard| guard.id.clone()) {
                        self.inner.dispatcher.entries.lock().unwrap().remove(&id);
                    }
                    return self.end(Some(Err(RpcError::Client(error))));
                }
            }
        }
        let mut state = self.state.lock().unwrap();
        if let Some(value) = state.values.pop_front() {
            let ack = state.ack_owed && state.values.len() <= STREAM_BUFFER;
            if ack {
                state.ack_owed = false;
            }
            drop(state);
            if ack && let Some(id) = self.guard.as_ref().and_then(|guard| guard.id.clone()) {
                self.inner.dispatcher.ack(id);
            }
            let value = value.downcast().expect("decoded as the stream's values");
            return Poll::Ready(Some(Ok(*value)));
        }
        match state.end.take() {
            Some(end) => {
                drop(state);
                match decode_reply::<Value, E>(end, Ok, self.decode_failure) {
                    Ok(_) => self.end(None),
                    Err(error) => self.end(Some(Err(error))),
                }
            }
            None => {
                state.waker = Some(cx.waker().clone());
                Poll::Pending
            }
        }
    }
}
