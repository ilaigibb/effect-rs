//! The server: Effect's `RpcServer.make`, message for message.
//!
//! A transport opens a [`Connection`] per client, feeds it decoded messages in order with
//! [`Connection::receive`], and writes what comes out of its outbox. Each request runs as an
//! [`rsfx::Fiber`]; its `Exit` is sent once the fiber (and its `ensuring` finalizers) is done,
//! and the request's [`Scope`] is closed after that, which is the order Effect uses.

use std::any::{Any, TypeId};
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::marker::PhantomData;
use std::ops::ControlFlow;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::task::Poll;

use crate::http::http::Extensions;
use futures_util::{Stream, StreamExt};
use rsfx::tracer::Span;
use rsfx::{Cause, Defect, Exit, Fiber, FiberId, InterruptHandle, Reason, Scope};
use serde_json::{Value, json};
use tokio::sync::{Notify, Semaphore, mpsc};
use tokio_util::task::TaskTracker;
use tracing::Instrument;

use crate::rpc::Headers;
use crate::rpc::json::js_display;
use crate::rpc::rpc_failure::Failure;
use crate::rpc::rpc_message::{RequestId, headers_from_value};
use crate::rpc::rpc_middleware::{BoxFuture, ErasedMiddleware};
use crate::rpc::{
    Includes, Member, MiddlewareKey, Rpc, RpcGroup, RpcInfo, RpcKind, RpcMiddleware, Streaming,
    Unary,
};
use crate::schema;

/// The most values sent in one `Chunk`. Effect sends whatever its stream pulled at once;
/// a Rust stream yields one value at a time, so we gather what is ready, up to this many. The
/// last poll may start a value's work and leave it until the `Ack`, so a stream whose poll holds
/// something, such as a database connection, must do that work in its own fiber, as
/// [`Reactivity::stream`](crate::reactivity::Reactivity::stream) does.
const MAX_CHUNK: usize = 4096;

type BoxStream = Pin<Box<dyn Stream<Item = Result<Value, Failed>> + Send>>;

/// Why a handler did not succeed, before it becomes a `Cause`.
enum Failed {
    /// A typed failure, already encoded.
    Fail(Value),
    /// The handler's [`Failure::Die`]: it crosses as a `Die`, as from `Effect.die`.
    Die(Defect),
    /// The success could not be encoded. Effect answers this request with a defect `Exit`.
    Encode(String),
}

enum Run {
    Unary(BoxFuture<'static, Result<Value, Failed>>),
    Stream(BoxStream),
}

/// A decoded payload waiting for the context its middleware completes.
type Prepared = Box<dyn FnOnce(RpcContext) -> Run + Send>;

/// Decodes a payload before anything runs: Effect rejects a bad payload before its request
/// reaches the server, even after the client has ended.
type Decode = dyn Fn(Value) -> Result<Prepared, String> + Send + Sync;

struct Handler {
    stream: bool,
    decode: Arc<Decode>,
    /// The RPC's info in the group it was registered for, until `build` sets the serving group's.
    info: &'static RpcInfo,
}

/// Options matching `RpcServer.make`'s.
#[derive(Debug, Clone, Default)]
pub struct RpcServerOptions {
    /// Send a handler's defect as a failed `Exit` for that request instead of a connection-wide
    /// `Defect` message. Effect defaults to fatal defects, and so do we.
    pub disable_fatal_defects: bool,
    /// The most requests running at once. `None` is unbounded, Effect's default.
    pub concurrency: Option<usize>,
    /// Prefix for the request span name, as Effect's `spanPrefix`.
    pub span_prefix: Option<String>,
    /// No span per request, as Effect's `disableTracing`: [`RpcContext::span`] is `None` and
    /// no `rpc.server` tracing span is entered.
    pub disable_tracing: bool,
}

/// The RPCs a middleware runs for.
#[derive(Clone, Copy)]
enum Only {
    Every,
    Rpc(&'static str),
    Group(&'static [RpcInfo]),
}

impl Only {
    fn covers(self, tag: &str) -> bool {
        match self {
            Only::Every => true,
            Only::Rpc(only) => only == tag,
            Only::Group(rpcs) => rpcs.iter().any(|rpc| rpc.tag == tag),
        }
    }
}

/// Builds an [`RpcServer`] for group `G`, as `group.toLayer({...})` in Effect.
pub struct RpcServerBuilder<G: RpcGroup> {
    handlers: HashMap<&'static str, Handler>,
    middlewares: Vec<(Only, Arc<dyn ErasedMiddleware>)>,
    provided: HashMap<&'static str, Arc<dyn ErasedMiddleware>>,
    options: RpcServerOptions,
    group: PhantomData<G>,
}

/// Group RPCs a server would not serve: ones without a handler, ones Rust cannot make, and
/// ones whose middleware has no implementation. Each is a bug Effect's callers would meet at
/// runtime, so it is reported before anything is served.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MissingHandlers {
    pub group: &'static str,
    pub missing: Vec<&'static str>,
    /// Keys of middleware the group's RPCs list and nothing [`provide`](RpcServerBuilder::provide)s.
    pub middleware: Vec<&'static str>,
    /// [`RpcGroup::UNUSABLE`]: each tag, with why Rust cannot make it.
    pub unusable: Vec<(&'static str, &'static str)>,
}

impl std::fmt::Display for MissingHandlers {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "RpcServer for group `{}`", self.group)?;
        if !self.unusable.is_empty() {
            let unusable: Vec<String> = self
                .unusable
                .iter()
                .map(|(tag, why)| format!("`{tag}` ({why})"))
                .collect();
            write!(
                f,
                " cannot serve RPCs Rust cannot make: {}",
                unusable.join("; ")
            )?;
        }
        if !self.missing.is_empty() {
            let and = if self.unusable.is_empty() {
                ""
            } else {
                ", and"
            };
            write!(f, "{and} has no handler for {}", self.missing.join(", "))?;
        }
        if !self.middleware.is_empty() {
            let and = match self.unusable.is_empty() && self.missing.is_empty() {
                true => "",
                false => ", and",
            };
            write!(
                f,
                "{and} has no implementation of the middleware {}. Fix: `provide` each",
                self.middleware.join(", ")
            )?;
        }
        Ok(())
    }
}

impl std::error::Error for MissingHandlers {}

/// `R`'s success as JSON. Effect encodes a unary success as the `value` of its exit, so its issues
/// are reported at `["value"]`.
/// `tag`'s info in `G`. `Member<G>` holds only for RPCs `rpc_group!` lists in `G::RPCS`.
fn info_of<G: RpcGroup>(tag: &str) -> &'static RpcInfo {
    G::RPCS
        .iter()
        .find(|info| info.tag == tag)
        .expect("a member of a group is among its RPCS")
}

fn encode_success<R: Rpc>(value: &R::Success) -> Result<Value, Failed> {
    R::encode_success(value).map_err(|error| {
        let error = match R::Kind::STREAM {
            true => error,
            false => schema::codec::at(error, &"\"value\""),
        };
        Failed::Encode(format!(
            "Failed to encode response for RPC \"{}\": {error}",
            R::TAG
        ))
    })
}

fn encode_error<R: Rpc>(failure: Failure<R::Error>) -> Failed {
    let error = match failure {
        Failure::Fail(error) => error,
        Failure::Die(defect) => return Failed::Die(defect),
    };
    match R::encode_error(&error) {
        Ok(error) => Failed::Fail(error),
        Err(error) => Failed::Encode(format!(
            "Failed to encode response for RPC \"{}\": {error}",
            R::TAG
        )),
    }
}

impl<G: RpcGroup> RpcServerBuilder<G> {
    pub fn new() -> Self {
        Self {
            handlers: HashMap::new(),
            middlewares: Vec::new(),
            provided: HashMap::new(),
            options: RpcServerOptions::default(),
            group: PhantomData,
        }
    }

    /// Handles a unary RPC: `|payload, context| async move { ... }`. It fails with a
    /// [`Failure`]: the RPC's error, which `?` converts, or a defect.
    pub fn handle<R, F, Fut>(mut self, handler: F) -> Self
    where
        R: Rpc<Kind = Unary> + Member<G>,
        F: Fn(R, RpcContext) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<R::Success, Failure<R::Error>>> + Send + 'static,
    {
        let handler = Arc::new(handler);
        let decode = move |payload: Value| -> Result<Prepared, String> {
            let payload: R = serde_json::from_value(payload).map_err(|error| error.to_string())?;
            let handler = Arc::clone(&handler);
            Ok(Box::new(move |context| {
                let future = handler(payload, context);
                Run::Unary(Box::pin(async move {
                    match future.await {
                        Ok(value) => encode_success::<R>(&value),
                        Err(failure) => Err(encode_error::<R>(failure)),
                    }
                }))
            }))
        };
        self.handlers.insert(
            R::TAG,
            Handler {
                stream: false,
                decode: Arc::new(decode),
                info: info_of::<G>(R::TAG),
            },
        );
        self
    }

    /// Handles a streaming RPC: `|payload, context| stream`. Each item is a value or the
    /// [`Failure`] that ends the stream.
    pub fn handle_stream<R, F, S>(mut self, handler: F) -> Self
    where
        R: Rpc<Kind = Streaming> + Member<G>,
        F: Fn(R, RpcContext) -> S + Send + Sync + 'static,
        S: Stream<Item = Result<R::Success, Failure<R::Error>>> + Send + 'static,
    {
        let handler = Arc::new(handler);
        let decode = move |payload: Value| -> Result<Prepared, String> {
            let payload: R = serde_json::from_value(payload).map_err(|error| error.to_string())?;
            let handler = Arc::clone(&handler);
            Ok(Box::new(move |context| {
                let stream = handler(payload, context).map(|item| match item {
                    Ok(value) => encode_success::<R>(&value),
                    Err(failure) => Err(encode_error::<R>(failure)),
                });
                Run::Stream(Box::pin(stream))
            }))
        };
        self.handlers.insert(
            R::TAG,
            Handler {
                stream: true,
                decode: Arc::new(decode),
                info: info_of::<G>(R::TAG),
            },
        );
        self
    }

    /// Provides the implementation of the middleware `K`, as Effect's `Layer.succeed(K)(...)`. It
    /// runs on the RPCs whose contract lists `K`, after this builder's plain
    /// [`middleware`](Self::middleware), in Effect's order: the key an RPC lists last runs first,
    /// so a group's middleware runs before an RPC's own.
    pub fn provide<K: MiddlewareKey>(
        mut self,
        middleware: impl RpcMiddleware<Error = K::Error>,
    ) -> Self {
        self.provided.insert(K::KEY, Arc::new(middleware));
        self
    }

    /// Runs `middleware` before every handler of the group.
    pub fn middleware(mut self, middleware: impl RpcMiddleware) -> Self {
        self.middlewares.push((Only::Every, Arc::new(middleware)));
        self
    }

    /// Runs `middleware` before the handler of `R` only.
    pub fn middleware_for<R: Member<G>>(mut self, middleware: impl RpcMiddleware) -> Self {
        self.middlewares
            .push((Only::Rpc(R::TAG), Arc::new(middleware)));
        self
    }

    /// Registers the handlers of a group `G` holds, written once for `H`:
    /// `builder.include(engine::serve)` with `fn serve(RpcServerBuilder<H>) -> RpcServerBuilder<H>`.
    /// Middleware `serve` adds runs for `H`'s RPCs only, as `H.middleware(...)` does in Effect.
    /// Its handlers replace any registered for the same RPCs; options stay this builder's.
    pub fn include<H: RpcGroup>(
        mut self,
        serve: impl FnOnce(RpcServerBuilder<H>) -> RpcServerBuilder<H>,
    ) -> Self
    where
        G: Includes<H>,
    {
        // Sound because `Includes` promises the shared RPCs are the same Rust types.
        let included = serve(RpcServerBuilder::new());
        self.handlers.extend(included.handlers);
        self.provided.extend(included.provided);
        self.middlewares
            .extend(included.middlewares.into_iter().map(|(only, middleware)| {
                let only = match only {
                    Only::Every => Only::Group(H::RPCS),
                    only => only,
                };
                (only, middleware)
            }));
        self
    }

    pub fn options(mut self, options: RpcServerOptions) -> Self {
        self.options = options;
        self
    }

    pub fn build(self) -> Result<RpcServer, MissingHandlers> {
        let missing: Vec<_> = G::RPCS
            .iter()
            .map(|rpc| rpc.tag)
            .filter(|tag| !self.handlers.contains_key(tag))
            .collect();
        let mut middleware: Vec<&'static str> = G::RPCS
            .iter()
            .flat_map(|rpc| rpc.middleware.iter().copied())
            .filter(|key| !self.provided.contains_key(key))
            .collect();
        middleware.sort_unstable();
        middleware.dedup();
        if !missing.is_empty() || !G::UNUSABLE.is_empty() || !middleware.is_empty() {
            return Err(MissingHandlers {
                group: G::NAME,
                missing,
                middleware,
                unusable: G::UNUSABLE.to_vec(),
            });
        }
        let mut handlers = self.handlers;
        for info in G::RPCS {
            if let Some(handler) = handlers.get_mut(info.tag) {
                handler.info = info;
            }
        }
        let semaphore = self
            .options
            .concurrency
            .map(|permits| Arc::new(Semaphore::new(permits)));
        Ok(RpcServer {
            inner: Arc::new(Inner {
                handlers,
                middlewares: self.middlewares,
                provided: self.provided,
                options: self.options,
                semaphore,
                next_client: AtomicU64::new(0),
                connections: Mutex::new(HashMap::new()),
                shutdown: AtomicBool::new(false),
                tasks: TaskTracker::new(),
            }),
        })
    }
}

impl<G: RpcGroup> Default for RpcServerBuilder<G> {
    fn default() -> Self {
        Self::new()
    }
}

/// A running RPC server. Cheap to clone; serves any number of transports at once.
#[derive(Clone)]
pub struct RpcServer {
    inner: Arc<Inner>,
}

struct Inner {
    handlers: HashMap<&'static str, Handler>,
    middlewares: Vec<(Only, Arc<dyn ErasedMiddleware>)>,
    provided: HashMap<&'static str, Arc<dyn ErasedMiddleware>>,
    options: RpcServerOptions,
    semaphore: Option<Arc<Semaphore>>,
    next_client: AtomicU64,
    connections: Mutex<HashMap<u64, Weak<Conn>>>,
    shutdown: AtomicBool,
    tasks: TaskTracker,
}

/// What a transport supports, as the capability flags on Effect's `RpcServer.Protocol`.
#[derive(Debug, Clone, Default)]
pub struct ConnectionOptions {
    /// Streams wait for an `Ack` per chunk. Socket transports support it, HTTP does not.
    pub supports_ack: bool,
    /// Requests may carry a parent span. HTTP drops it, as Effect's HTTP protocol does.
    pub supports_span_propagation: bool,
    /// Transport headers (a websocket upgrade's, an HTTP request's) put before each request's own.
    pub headers: Vec<(String, String)>,
    /// What the transport knows about the client, such as its address. Every request reads them
    /// through [`RpcContext::client`].
    pub annotations: Extensions,
}

/// One client of a server, as Effect's `Rpc.ServerClient`.
#[derive(Debug, Clone)]
pub struct ServerClient {
    id: u64,
    annotations: Arc<Extensions>,
}

impl ServerClient {
    pub fn id(&self) -> u64 {
        self.id
    }

    /// A value the transport annotated the client with. The websocket and HTTP handlers annotate
    /// it with the request's extensions, such as [`RemoteAddress`](crate::http::RemoteAddress).
    pub fn get<T: Send + Sync + 'static>(&self) -> Option<&T> {
        self.annotations.get()
    }
}

/// What a connection asks its transport to do.
#[derive(Debug, Clone, PartialEq)]
pub enum Outgoing {
    /// Send this message.
    Message(Value),
    /// The client has ended and nothing is in flight (`ClientEnd`). HTTP finishes its response.
    End,
}

impl RpcServer {
    pub fn builder<G: RpcGroup>() -> RpcServerBuilder<G> {
        RpcServerBuilder::new()
    }

    /// Opens a connection for one client. Messages to send arrive on the returned receiver.
    pub fn connect(
        &self,
        mut options: ConnectionOptions,
    ) -> (Connection, mpsc::UnboundedReceiver<Outgoing>) {
        let (outbox, receiver) = mpsc::unbounded_channel();
        let id = self.inner.next_client.fetch_add(1, Ordering::Relaxed);
        // Effect names the fiber reading the connection as the interrupter of its requests.
        let interruptor = rsfx::new_fiber_id();
        let client = ServerClient {
            id,
            annotations: Arc::new(std::mem::take(&mut options.annotations)),
        };
        let conn = Arc::new(Conn {
            client,
            outbox,
            options,
            interruptor,
            disconnected: AtomicBool::new(false),
            state: Mutex::new(ConnState::default()),
        });
        self.inner
            .connections
            .lock()
            .unwrap()
            .insert(id, Arc::downgrade(&conn));
        (
            Connection {
                server: self.clone(),
                conn,
            },
            receiver,
        )
    }

    /// Stops the server: interrupts every request and waits for them to finish cleaning up.
    pub async fn shutdown(&self) {
        self.inner.shutdown.store(true, Ordering::Release);
        let connections: Vec<_> = self
            .inner
            .connections
            .lock()
            .unwrap()
            .values()
            .filter_map(Weak::upgrade)
            .collect();
        for conn in connections {
            conn.interrupt_all();
        }
        self.inner.tasks.close();
        self.inner.tasks.wait().await;
    }

    pub(crate) fn tasks(&self) -> &TaskTracker {
        &self.inner.tasks
    }
}

/// One client of an [`RpcServer`]. Dropping it interrupts the client's requests, as a
/// transport disconnect does in Effect.
pub struct Connection {
    server: RpcServer,
    conn: Arc<Conn>,
}

struct Conn {
    client: ServerClient,
    outbox: mpsc::UnboundedSender<Outgoing>,
    options: ConnectionOptions,
    interruptor: FiberId,
    /// Set when the transport drops the connection. Like Effect, nothing is sent after that,
    /// not even the Exits of the requests it interrupts.
    disconnected: AtomicBool,
    state: Mutex<ConnState>,
}

#[derive(Default)]
struct ConnState {
    fibers: HashMap<RequestId, InterruptHandle>,
    latches: HashMap<RequestId, Arc<Latch>>,
    /// Requests still owed an `Exit`.
    pending: HashSet<RequestId>,
    ended: bool,
    notifications: u64,
}

impl Conn {
    fn send(&self, message: Value) {
        if self.disconnected.load(Ordering::Acquire) {
            return;
        }
        let _ = self.outbox.send(Outgoing::Message(message));
    }

    fn send_exit(&self, request_id: &RequestId, exit: Value) {
        self.send(json!({ "_tag": "Exit", "requestId": request_id.to_value(), "exit": exit }));
    }

    fn send_defect(&self, defect: Value) {
        self.send(json!({ "_tag": "Defect", "defect": defect }));
    }

    /// `ClientEnd`: forget the client, so a later message starts a fresh one, and tell the
    /// transport.
    fn end_client(&self, state: &mut ConnState) {
        *state = ConnState {
            notifications: state.notifications,
            ..ConnState::default()
        };
        let _ = self.outbox.send(Outgoing::End);
    }

    fn interrupt_all(&self) {
        for fiber in self.state.lock().unwrap().fibers.values() {
            fiber.interrupt_as(Some(self.interruptor));
        }
    }
}

/// `exit` with each [`Failed::Die`] a handler returned as the `Die` it is, as Effect would hold it.
fn lift(exit: Exit<Value, Failed>) -> Exit<Value, Failed> {
    let Exit::Failure { cause } = exit else {
        return exit;
    };
    let reasons = cause.reasons.into_iter().map(|reason| match reason {
        Reason::Fail {
            error: Failed::Die(defect),
        } => Reason::Die { defect },
        other => other,
    });
    Exit::Failure {
        cause: Cause {
            reasons: reasons.collect(),
        },
    }
}

/// `success`, `failure`, `interrupt` or `defect`, for the `rpc.outcome` span field.
fn outcome(exit: &Exit<Value, Failed>) -> &'static str {
    match exit {
        Exit::Success { .. } => "success",
        Exit::Failure { cause } if cause.has_interrupts() => "interrupt",
        Exit::Failure { cause } if cause.has_dies() => "defect",
        Exit::Failure { .. } => "failure",
    }
}

fn die_exit(defect: impl Into<Value>) -> Value {
    json!({ "_tag": "Failure", "cause": [{ "_tag": "Die", "defect": defect.into() }] })
}

impl Connection {
    pub fn id(&self) -> u64 {
        self.conn.client.id
    }

    /// Sends a connection-level defect, for a frame the transport could not decode.
    pub fn defect(&self, defect: Value) {
        self.conn.send_defect(defect);
    }

    /// Handles one decoded client message. Call it in the order messages arrived.
    ///
    /// `Break` means Effect would stop reading this connection: the client sent something
    /// after `Eof` that it cannot take. The transport should close it.
    pub fn receive(&self, message: Value) -> ControlFlow<()> {
        let tag = message.get("_tag");
        match tag.and_then(Value::as_str) {
            Some("Request") => return self.request(message),
            Some("Ping") => self.conn.send(json!({ "_tag": "Pong" })),
            Some("Eof") => {
                let mut state = self.conn.state.lock().unwrap();
                if self.dropped_after_end(&state, None) {
                    return ControlFlow::Break(());
                }
                state.ended = true;
                if state.fibers.is_empty() {
                    self.conn.end_client(&mut state);
                }
            }
            Some("Ack") => {
                let request_id = message.get("requestId").and_then(RequestId::from_value);
                let state = self.conn.state.lock().unwrap();
                if self.dropped_after_end(&state, request_id.as_ref()) {
                    return ControlFlow::Break(());
                }
                if let Some(latch) = request_id.and_then(|id| state.latches.get(&id)) {
                    latch.open();
                }
            }
            Some("Interrupt") => {
                let request_id = message.get("requestId").and_then(RequestId::from_value);
                let state = self.conn.state.lock().unwrap();
                if self.dropped_after_end(&state, request_id.as_ref()) {
                    return ControlFlow::Break(());
                }
                // With no request to interrupt, Effect's reply has no encoder and is dropped.
                if let Some(fiber) = request_id.and_then(|id| state.fibers.get(&id)) {
                    fiber.interrupt_as(Some(self.conn.interruptor));
                }
            }
            #[cfg(feature = "testing")]
            Some(tag) if tag.starts_with("Rsfx") && rsfx::testing::is_enabled() => {
                let conn = Arc::downgrade(&self.conn);
                rsfx::testing::receive(
                    &message,
                    self.conn.interruptor,
                    Arc::new(move |message| {
                        if let Some(conn) = conn.upgrade() {
                            conn.send(message);
                        }
                    }),
                );
            }
            _ => self
                .conn
                .send_defect(format!("Unknown request tag: {}", js_display(tag)).into()),
        }
        ControlFlow::Continue(())
    }

    /// After `Eof`, Effect takes nothing but acks and interrupts for live requests.
    fn dropped_after_end(&self, state: &ConnState, request_id: Option<&RequestId>) -> bool {
        self.server.inner.shutdown.load(Ordering::Acquire)
            || (state.ended && request_id.is_none_or(|id| !state.fibers.contains_key(id)))
    }

    fn request(&self, message: Value) -> ControlFlow<()> {
        let conn = &self.conn;
        let inner = &self.server.inner;
        let is_notification = message.get("isNotification") == Some(&Value::Bool(true));
        let request_id = if is_notification {
            let mut state = conn.state.lock().unwrap();
            let id = format!("@effect/rpc/notification/{}", state.notifications);
            state.notifications += 1;
            RequestId::String(id)
        } else {
            match message.get("id").and_then(RequestId::from_value) {
                Some(id) => id,
                None => {
                    let id = js_display(message.get("id"));
                    conn.send_defect(format!("Invalid request id: {id}").into());
                    return ControlFlow::Continue(());
                }
            }
        };
        let tag_value = message.get("tag").cloned().unwrap_or_else(|| "".into());
        let reject = |defect: String| {
            if is_notification {
                tracing::debug!(%defect, "Dropped RPC notification");
            } else {
                conn.send_exit(&request_id, die_exit(defect));
            }
            ControlFlow::Continue(())
        };
        let Some((&tag, handler)) = tag_value
            .as_str()
            .and_then(|tag| inner.handlers.get_key_value(tag))
        else {
            return reject(format!(
                "Unknown request tag: {}",
                js_display(Some(&tag_value))
            ));
        };

        // Effect reads an absent key as no headers, but appends it after a transport's own
        // headers as `undefined`, which it rejects.
        let mut wire_headers = message.get("headers").cloned().unwrap_or_else(|| {
            if conn.options.headers.is_empty() {
                json!([])
            } else {
                Value::Null
            }
        });
        if !conn.options.headers.is_empty() {
            let mut merged: Vec<Value> = conn
                .options
                .headers
                .iter()
                .map(|(key, value)| json!([key, value]))
                .collect();
            match wire_headers {
                Value::Array(own) => merged.extend(own),
                other => merged.push(other),
            }
            wire_headers = Value::Array(merged);
        }
        let headers = headers_from_value(&wire_headers);

        let remote = match (
            message.get("traceId").and_then(Value::as_str),
            message.get("spanId").and_then(Value::as_str),
        ) {
            (Some(trace_id), Some(span_id))
                if conn.options.supports_span_propagation
                    && !trace_id.is_empty()
                    && !span_id.is_empty() =>
            {
                Some(Span {
                    trace_id: trace_id.to_owned(),
                    span_id: span_id.to_owned(),
                    sampled: message
                        .get("sampled")
                        .and_then(Value::as_bool)
                        .unwrap_or(true),
                    parent_span_id: None,
                })
            }
            _ => None,
        };
        // Without a span of its own, a request continues the one it arrived in, as Effect's
        // `withSpan` does: over HTTP, the POST's `traceparent`.
        let span = (!inner.options.disable_tracing).then(|| {
            remote
                .or_else(rsfx::tracer::current_span)
                .map_or_else(Span::root, |parent| parent.child())
        });
        // Effect decodes an absent payload as `undefined`, which even a void payload rejects.
        let Some(payload) = message.get("payload").cloned() else {
            return reject("Expected a payload, got undefined".into());
        };
        // Effect wraps the handler in each of `rpc.middlewares` in turn, so the last runs first.
        // `build` saw that each is provided.
        let keyed = handler.info.middleware.iter().rev();
        let middlewares: Vec<_> = inner
            .middlewares
            .iter()
            .filter(|(only, _)| only.covers(tag))
            .map(|(_, middleware)| middleware)
            .chain(keyed.filter_map(|key| inner.provided.get(key)))
            .map(Arc::clone)
            .collect();
        let scope = Scope::new();
        let context = RpcContext {
            client: conn.client.clone(),
            request_id: request_id.clone(),
            tag,
            info: handler.info,
            headers: headers.clone().unwrap_or_default(),
            span,
            payload: if middlewares.is_empty() {
                Value::Null
            } else {
                payload.clone()
            },
            scope: scope.clone(),
            extensions: HashMap::new(),
        };
        let prepared = match (handler.decode)(payload) {
            Ok(prepared) => prepared,
            Err(issue) => return reject(issue),
        };
        if headers.is_none() {
            return reject("Invalid request headers".into());
        }

        let mut state = conn.state.lock().unwrap();
        if !is_notification {
            state.pending.insert(request_id.clone());
        }
        if self.dropped_after_end(&state, None) {
            return ControlFlow::Break(());
        }
        if state.fibers.contains_key(&request_id) {
            return ControlFlow::Continue(());
        }
        let is_discard = !is_notification && message.get("discard") == Some(&Value::Bool(true));
        let silent = is_notification || is_discard;
        let latch = (handler.stream && conn.options.supports_ack && !silent).then(|| {
            Arc::clone(
                state
                    .latches
                    .entry(request_id.clone())
                    .or_insert_with(|| Arc::new(Latch::new())),
            )
        });
        let request = Arc::new(Request {
            id: request_id.clone(),
            is_notification,
            is_discard,
            acknowledged: AtomicBool::new(false),
        });
        // Wrapping a call for spans or metrics is a `tracing` layer on this span.
        let tracing_span = match &context.span {
            None => tracing::Span::none(),
            Some(span) => tracing::info_span!(
                "rpc.server",
                otel.name = %inner.options.span_prefix.as_deref().map_or_else(|| tag.to_owned(), |prefix| format!("{prefix}.{tag}")),
                otel.kind = "server",
                rpc.system.name = "effect_rpc",
                rpc.method = tag,
                rpc.outcome = tracing::field::Empty,
                trace_id = %span.trace_id,
                span_id = %span.span_id,
                parent_span_id = span.parent_span_id.as_deref(),
            ),
        };
        let outcome_span = tracing_span.clone();
        // The handler's span, or the caller's when tracing is off: Effect then runs the handler
        // in the context the request arrived in.
        let span = context.span.clone().or_else(rsfx::tracer::current_span);
        let semaphore = inner.semaphore.clone();
        let body = {
            let conn = Arc::clone(conn);
            let request = Arc::clone(&request);
            let mut context = context;
            async move {
                let _permit = match semaphore {
                    Some(semaphore) => Some(
                        semaphore
                            .acquire_owned()
                            .await
                            .expect("semaphore is never closed"),
                    ),
                    None => None,
                };
                for middleware in middlewares {
                    middleware.call(&mut context).await.map_err(Failed::Fail)?;
                }
                if request.is_discard {
                    conn.respond(&request, json!({ "_tag": "Success", "value": null }));
                    request.acknowledged.store(true, Ordering::Release);
                }
                match prepared(context) {
                    Run::Unary(future) => future.await,
                    Run::Stream(stream) => {
                        run_stream(&conn, &request.id, silent, latch, stream).await
                    }
                }
            }
            .instrument(tracing_span)
        };
        // Calls the handler makes continue its span, as in an Effect handler.
        let body = {
            let span = span.clone();
            async move {
                match span {
                    Some(span) => rsfx::tracer::with_span(span, body).await,
                    None => body.await,
                }
            }
        };
        // In test mode a unary request keeps the program busy until its Exit is sent, unless it
        // sleeps on the clock. A stream's fiber is busy only while it runs.
        #[cfg(feature = "testing")]
        let hold = (!handler.stream).then(rsfx::testing::Hold::new).flatten();
        #[cfg(feature = "testing")]
        let body = rsfx::testing::held(hold.as_ref(), body);
        let fiber = Fiber::spawn(body);
        state.fibers.insert(request_id, fiber.handle());
        drop(state);

        let conn = Arc::clone(conn);
        let fatal_defects = !inner.options.disable_fatal_defects;
        let respond = async move {
            #[cfg(feature = "testing")]
            let _hold = hold;
            let exit = lift(fiber.join().await);
            outcome_span.record("rpc.outcome", outcome(&exit));
            conn.finish(&request, exit, fatal_defects);
            // Effect closes the request's scope inside the handler's span.
            match span {
                Some(span) => rsfx::tracer::with_span(span, scope.close()).await,
                None => scope.close().await,
            }
            let mut state = conn.state.lock().unwrap();
            state.fibers.remove(&request.id);
            state.latches.remove(&request.id);
            if state.ended && state.fibers.is_empty() {
                conn.end_client(&mut state);
            }
        };
        #[cfg(feature = "testing")]
        let respond = rsfx::testing::track(respond);
        self.server.tasks().spawn(respond);
        ControlFlow::Continue(())
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        self.conn.disconnected.store(true, Ordering::Release);
        self.conn.interrupt_all();
        self.server
            .inner
            .connections
            .lock()
            .unwrap()
            .remove(&self.conn.client.id);
    }
}

struct Request {
    id: RequestId,
    is_notification: bool,
    is_discard: bool,
    acknowledged: AtomicBool,
}

impl Conn {
    /// Sends a request's `Exit` unless it is a notification or an acknowledged discard.
    fn respond(&self, request: &Request, exit: Value) {
        if request.is_notification || request.acknowledged.load(Ordering::Acquire) {
            return;
        }
        if self.state.lock().unwrap().pending.remove(&request.id) {
            self.send_exit(&request.id, exit);
        }
    }

    fn finish(&self, request: &Request, exit: Exit<Value, Failed>, fatal_defects: bool) {
        let cause = match exit {
            Exit::Success { value } => {
                return self.respond(request, json!({ "_tag": "Success", "value": value }));
            }
            Exit::Failure { cause } => cause,
        };
        let encode_failure = cause.reasons.iter().find_map(|reason| match reason {
            Reason::Fail {
                error: Failed::Encode(message),
            } => Some(message.clone()),
            _ => None,
        });
        if let Some(message) = encode_failure {
            tracing::error!(%message, "RPC response could not be encoded");
            return self.respond(request, die_exit(message));
        }
        let cause: Cause<Value> = cause.map_error(|failure| match failure {
            Failed::Fail(error) => error,
            Failed::Encode(message) => Value::String(message),
            // `lift` made each a `Die` when the fiber ended.
            Failed::Die(defect) => defect.0,
        });
        if cause.has_dies() || cause.has_fails() {
            tracing::error!(?cause, "RPC handler failed");
        }
        if fatal_defects
            && !request.is_notification
            && !request.is_discard
            && cause.has_dies()
            && !cause.has_interrupts()
        {
            let defect = match cause.squash() {
                Reason::Fail { error } => error,
                Reason::Die { defect } => defect.0,
                Reason::Interrupt { .. } => Value::Null,
            };
            return self.send_defect(defect);
        }
        let exit: Exit<Value, Value> = Exit::Failure { cause };
        self.respond(
            request,
            serde_json::to_value(exit).expect("JSON values always serialize"),
        );
    }
}

async fn run_stream(
    conn: &Conn,
    request_id: &RequestId,
    silent: bool,
    latch: Option<Arc<Latch>>,
    mut stream: BoxStream,
) -> Result<Value, Failed> {
    loop {
        let mut values = match stream.next().await {
            None => return Ok(Value::Null),
            Some(Err(failure)) => return Err(failure),
            Some(Ok(value)) => vec![value],
        };
        let mut end = None;
        while values.len() < MAX_CHUNK {
            match std::future::poll_fn(|cx| Poll::Ready(stream.poll_next_unpin(cx))).await {
                Poll::Ready(Some(Ok(value))) => values.push(value),
                Poll::Ready(Some(Err(failure))) => {
                    end = Some(Err(failure));
                    break;
                }
                Poll::Ready(None) => {
                    end = Some(Ok(Value::Null));
                    break;
                }
                Poll::Pending => break,
            }
        }
        if !silent {
            if let Some(latch) = &latch {
                latch.close();
            }
            conn.send(
                json!({ "_tag": "Chunk", "requestId": request_id.to_value(), "values": values }),
            );
            if let Some(latch) = &latch {
                latch.wait().await;
            }
        }
        if let Some(end) = end {
            return end;
        }
    }
}

/// Opens once per stream chunk on `Ack`.
struct Latch {
    open: AtomicBool,
    notify: Notify,
}

impl Latch {
    fn new() -> Self {
        Self {
            open: AtomicBool::new(false),
            notify: Notify::new(),
        }
    }

    fn open(&self) {
        self.open.store(true, Ordering::Release);
        self.notify.notify_waiters();
    }

    fn close(&self) {
        self.open.store(false, Ordering::Release);
    }

    async fn wait(&self) {
        loop {
            let notified = self.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.open.load(Ordering::Acquire) {
                return;
            }
            notified.await;
        }
    }
}

type Provided = HashMap<TypeId, Arc<dyn Any + Send + Sync>>;

/// What a handler and its middleware know about the request.
pub struct RpcContext {
    client: ServerClient,
    request_id: RequestId,
    tag: &'static str,
    info: &'static RpcInfo,
    headers: Headers,
    span: Option<Span>,
    payload: Value,
    scope: Scope,
    extensions: Provided,
}

impl RpcContext {
    pub fn client(&self) -> &ServerClient {
        &self.client
    }

    pub fn request_id(&self) -> &RequestId {
        &self.request_id
    }

    pub fn tag(&self) -> &'static str {
        self.tag
    }

    /// The RPC as the served group holds it, as Effect's `options.rpc`: its middleware keys and
    /// annotations there.
    pub fn rpc(&self) -> &'static RpcInfo {
        self.info
    }

    /// The RPC's annotation under `key` in the served group, as Effect reads `rpc.annotations`.
    /// See [`RpcInfo::annotation`].
    pub fn annotation(&self, key: &str) -> Option<Value> {
        self.info.annotation(key)
    }

    /// [`annotation`](Self::annotation) as a `T`: `None` when absent or not a `T`.
    pub fn annotation_as<T: serde::de::DeserializeOwned>(&self, key: &str) -> Option<T> {
        self.info.annotation_as(key)
    }

    pub fn headers(&self) -> &Headers {
        &self.headers
    }

    /// The request's span, unless the server runs with `disable_tracing`. Its parent is the
    /// client's span when the transport propagated one. The handler runs inside it, so its
    /// [`rsfx::tracer::current_span`] and the calls it makes continue the trace.
    pub fn span(&self) -> Option<&Span> {
        self.span.as_ref()
    }

    /// The payload as JSON, already validated against the RPC's payload type. Set for
    /// middleware, which may branch on it as Effect's do; handlers get the typed payload.
    pub fn payload(&self) -> &Value {
        &self.payload
    }

    /// The request's scope. It closes after the request's `Exit` is sent, as in Effect; use
    /// [`rsfx::ensuring`] for cleanup that must finish before the `Exit`.
    pub fn scope(&self) -> &Scope {
        &self.scope
    }

    /// Makes `value` available to the handler, as a middleware's `provides` in Effect.
    pub fn provide<T: Any + Send + Sync>(&mut self, value: T) {
        self.extensions.insert(TypeId::of::<T>(), Arc::new(value));
    }

    /// A value a middleware provided.
    pub fn get<T: Any + Send + Sync>(&self) -> Option<&T> {
        self.extensions.get(&TypeId::of::<T>())?.downcast_ref()
    }
}
