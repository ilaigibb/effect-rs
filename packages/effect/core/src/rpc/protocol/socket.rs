//! The socket protocol on top of `socket`: Effect's `RpcServer.layerProtocolSocketServer`
//! and `layerProtocolWebsocket` on the server, `RpcClient.layerProtocolSocket` on the client.
//! One encoded message per write, acks supported.

use std::future::Future;
use std::ops::ControlFlow;
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use crate::http::http::Extensions;
use crate::socket::{CloseEvent, Frame, Socket, SocketError};
use futures_util::StreamExt;
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio::time::{Instant, MissedTickBehavior};
use tokio_util::sync::CancellationToken;

use crate::rpc::rpc_client::{Dispatcher, Transport};
use crate::rpc::rpc_middleware::BoxFuture;
use crate::rpc::rpc_serialization::{DecodeError, Parser};
use crate::rpc::rpc_server::{ConnectionOptions, Outgoing};
use crate::rpc::{RpcClient, RpcClientError, RpcGroup, RpcSerialization, RpcServer};

/// Serves one client over `socket` until it disconnects, as Effect's
/// `RpcServer.layerProtocolSocketServer` does for each socket its `SocketServer` accepts.
///
/// A byte stream has no message boundaries, so use a serialization that frames its messages
/// (`ndjson` or `ndJsonRpc`); websockets work with any.
pub async fn serve_socket(server: RpcServer, socket: Socket, serialization: RpcSerialization) {
    serve_socket_annotated(server, socket, serialization, Extensions::new()).await
}

/// [`serve_socket`] for a client the transport knows something about, such as the address or
/// certificate of the peer that opened a QUIC stream. Handlers read `annotations` through
/// [`RpcContext::client`](crate::rpc::RpcContext::client).
pub async fn serve_socket_annotated(
    server: RpcServer,
    socket: Socket,
    serialization: RpcSerialization,
    annotations: Extensions,
) {
    serve_socket_with_headers(server, socket, serialization, Vec::new(), annotations).await
}

#[cfg(feature = "websocket")]
mod websocket {
    use std::future::Future;
    use std::sync::Arc;

    use crate::http::http::request::Parts;
    use crate::http::http::{Request, StatusCode};
    use crate::http::{Body, Handler, WebSocketUpgrade, empty_response};

    use super::serve_socket_with_headers;
    use crate::rpc::protocol::http::{Connect, fixed, header_pairs, per_client};
    use crate::rpc::{RpcSerialization, RpcServer};

    impl RpcServer {
        /// Upgrades requests to RPC websockets, as Effect's `RpcServer.toHttpEffectWebsocket`.
        /// Add it to an [`HttpRouter`](crate::http::HttpRouter) as a `GET` route.
        pub fn websocket_handler(&self, serialization: RpcSerialization) -> impl Handler + use<> {
            websocket_handler(fixed(self), serialization)
        }

        /// [`websocket_handler`](Self::websocket_handler) serving each socket with the server
        /// `connect` picks, as t3code builds a server per authenticated connection. An `Err`
        /// status refuses the upgrade.
        pub fn websocket_handler_per_client<F, Fut>(
            serialization: RpcSerialization,
            connect: F,
        ) -> impl Handler
        where
            F: Fn(&Parts) -> Fut + Send + Sync + 'static,
            Fut: Future<Output = Result<RpcServer, StatusCode>> + Send + 'static,
        {
            websocket_handler(per_client(connect), serialization)
        }
    }

    fn websocket_handler(connect: Connect, serialization: RpcSerialization) -> impl Handler {
        move |mut request: Request<Body>| {
            let connect = Arc::clone(&connect);
            async move {
                let Some(upgrade) = WebSocketUpgrade::from_request(&mut request) else {
                    return empty_response(StatusCode::BAD_REQUEST);
                };
                let headers = header_pairs(request.headers());
                let (parts, _) = request.into_parts();
                let server = match connect(&parts).await {
                    Ok(server) => server,
                    Err(code) => return empty_response(code),
                };
                upgrade.accept(move |socket| {
                    serve_socket_with_headers(
                        server,
                        socket,
                        serialization,
                        headers,
                        parts.extensions,
                    )
                })
            }
        }
    }
}

/// [`serve_socket`] for a websocket whose upgrade request carried `headers`, which Effect puts
/// before each request's own.
async fn serve_socket_with_headers(
    server: RpcServer,
    socket: Socket,
    serialization: RpcSerialization,
    headers: Vec<(String, String)>,
    annotations: Extensions,
) {
    let (reader, mut writer) = socket.split();
    let options = ConnectionOptions {
        supports_ack: true,
        supports_span_propagation: true,
        headers,
        annotations,
    };
    let (connection, mut outbox) = server.connect(options);
    // One parser per connection: JSON-RPC answers a batch with one frame, so encoding needs to
    // know what decoding saw.
    let parser = Arc::new(Mutex::new(serialization.parser()));
    let stop = CancellationToken::new();
    let overflow = CancellationToken::new();
    let write = tokio::spawn({
        let parser = Arc::clone(&parser);
        let stop = stop.clone();
        let overflow = overflow.clone();
        async move {
            loop {
                let outgoing = tokio::select! {
                    // Once reading stops nothing new is sent, so flush what is already queued.
                    _ = stop.cancelled() => outbox.try_recv().ok(),
                    outgoing = outbox.recv() => outgoing,
                };
                let Some(outgoing) = outgoing else { break };
                let Outgoing::Message(message) = outgoing else {
                    continue;
                };
                let Some(frame) = parser.lock().unwrap().encode(&message) else {
                    continue;
                };
                if writer.write(Frame::Text(frame)).await.is_err() {
                    return;
                }
            }
            let event = if overflow.is_cancelled() {
                CloseEvent::new(1009, DecodeError::MaxBufferSizeExceeded.to_string())
            } else {
                // Effect's socket closes as "going away" when the server stops reading it.
                CloseEvent::new(1001, "")
            };
            let _ = writer.close(event).await;
        }
    });
    let mut reader = reader.text();
    while let Some(Ok(text)) = reader.next().await {
        let decoded = parser.lock().unwrap().decode(&text);
        let received = match decoded {
            Ok(messages) => messages
                .into_iter()
                .try_for_each(|message| connection.receive(message)),
            Err(error) => {
                connection.defect(error.defect());
                // Nothing after a frame past the limit can be framed, so Effect stops reading.
                if error == DecodeError::MaxBufferSizeExceeded {
                    overflow.cancel();
                    ControlFlow::Break(())
                } else {
                    ControlFlow::Continue(())
                }
            }
        };
        if received.is_break() {
            break;
        }
    }
    drop(connection);
    stop.cancel();
    let _ = write.await;
    if overflow.is_cancelled() {
        // Closing with frames unread resets the connection, and the client would miss the 1009.
        while let Some(Ok(_)) = reader.next().await {}
    }
}

/// Where a socket client's requests go: the open connection, or why there is none, as Effect's
/// `currentError`.
enum Link {
    Open {
        frames: mpsc::UnboundedSender<String>,
        parser: Parser,
    },
    Failed(RpcClientError),
}

struct SocketTransport {
    link: Mutex<Link>,
}

impl SocketTransport {
    /// Points the client at a new connection, with a fresh parser as Effect makes per connection.
    fn open(&self, serialization: RpcSerialization) -> mpsc::UnboundedReceiver<String> {
        let (frames, outgoing) = mpsc::unbounded_channel();
        let parser = serialization.parser();
        *self.link.lock().unwrap() = Link::Open { frames, parser };
        outgoing
    }

    fn send_frame(&self, frame: String) {
        if let Link::Open { frames, .. } = &*self.link.lock().unwrap() {
            let _ = frames.send(frame);
        }
    }
}

impl Transport for SocketTransport {
    fn send(&self, message: Value) -> BoxFuture<'static, Result<(), RpcClientError>> {
        let sent = match &mut *self.link.lock().unwrap() {
            Link::Open { frames, parser } => match parser.encode(&message) {
                Some(frame) => frames.send(frame).map_err(|_| RpcClientError::Closed),
                None => Ok(()),
            },
            Link::Failed(error) => Err(error.clone()),
        };
        Box::pin(std::future::ready(sent))
    }

    fn supports_ack(&self) -> bool {
        true
    }
}

/// How a socket client checks the server is still there, as the options of Effect's
/// `RpcClient.makeProtocolSocket`. It pings every `interval`; when nothing has come back for
/// `timeout` (the interval when `None`) at a ping, it drops the connection.
#[derive(Debug, Clone, Copy)]
pub struct PingOptions {
    pub interval: Duration,
    pub timeout: Option<Duration>,
}

impl Default for PingOptions {
    fn default() -> Self {
        Self {
            interval: Duration::from_secs(5),
            timeout: None,
        }
    }
}

type Connect = Box<dyn Fn() -> BoxFuture<'static, Result<Socket, SocketError>> + Send + Sync>;

impl<G: RpcGroup> RpcClient<G> {
    /// A client over `socket`, as Effect's `RpcClient.layerProtocolSocket`. Over a byte
    /// stream, use a serialization that frames its messages. One socket cannot be reopened, so
    /// once it drops every call fails; [`reconnecting`](Self::reconnecting) reopens.
    pub fn socket(socket: Socket, serialization: RpcSerialization) -> Self {
        Self::socket_with_ping(socket, serialization, PingOptions::default())
    }

    /// [`socket`](Self::socket), pinging as `ping` says.
    pub fn socket_with_ping(
        socket: Socket,
        serialization: RpcSerialization,
        ping: PingOptions,
    ) -> Self {
        Self::spawn(socket, serialization, ping, None)
    }

    /// A socket client that opens each connection with `connect`, as Effect's
    /// `RpcClient.layerProtocolSocket` over a socket that reopens, such as
    /// `Socket.layerWebSocket`. When a connection drops, its calls and streams fail and new calls
    /// fail at once until `connect` succeeds again. It retries after 500 ms, growing 1.5 times
    /// per failure over the client's life up to 5 s, as Effect's default `retryPolicy`. Nothing
    /// is sent again. Unlike Effect's lazy layer, the first `connect` must succeed.
    pub async fn reconnecting<F, Fut>(
        connect: F,
        serialization: RpcSerialization,
        ping: PingOptions,
    ) -> Result<Self, RpcClientError>
    where
        F: Fn() -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Socket, SocketError>> + Send + 'static,
    {
        let socket = connect().await.map_err(open_error)?;
        let connect: Connect = Box::new(move || Box::pin(connect()));
        Ok(Self::spawn(socket, serialization, ping, Some(connect)))
    }

    fn spawn(
        socket: Socket,
        serialization: RpcSerialization,
        ping: PingOptions,
        connect: Option<Connect>,
    ) -> Self {
        let transport = Arc::new(SocketTransport {
            link: Mutex::new(Link::Failed(RpcClientError::Closed)),
        });
        let outgoing = transport.open(serialization);
        let dispatcher = Dispatcher::default();
        let connection = ClientConnection {
            // Weak, so dropping the client ends the connection and closes the socket.
            transport: Arc::downgrade(&transport),
            dispatcher: dispatcher.clone(),
            serialization,
            ping,
        };
        tokio::spawn(connection.run(socket, outgoing, connect));
        Self::from_transport(transport, dispatcher)
    }

    /// Connects to a websocket RPC server such as Effect's `RpcServer.layerProtocolWebsocket`,
    /// reconnecting as [`reconnecting`](Self::reconnecting) does.
    #[cfg(feature = "websocket")]
    pub async fn websocket(
        url: &str,
        serialization: RpcSerialization,
    ) -> Result<Self, RpcClientError> {
        Self::websocket_with_headers(url, serialization, &crate::rpc::Headers::default()).await
    }

    /// [`websocket`](Self::websocket), sending `headers` with each upgrade request, such as the
    /// `authorization` a server checks before it accepts the socket.
    #[cfg(feature = "websocket")]
    pub async fn websocket_with_headers(
        url: &str,
        serialization: RpcSerialization,
        headers: &crate::rpc::Headers,
    ) -> Result<Self, RpcClientError> {
        let (url, headers) = (url.to_owned(), headers.clone());
        let connect = move || {
            let (url, headers) = (url.clone(), headers.clone());
            async move { Socket::connect_websocket(&url, headers.iter()).await }
        };
        Self::reconnecting(connect, serialization, PingOptions::default()).await
    }
}

fn open_error(error: SocketError) -> RpcClientError {
    RpcClientError::Connect {
        message: error.to_string(),
    }
}

/// The delay before the `failures`th reconnect: Effect's default `retryPolicy`,
/// `Schedule.min([Schedule.exponential(500, 1.5), Schedule.spaced(5000)])`. Its count never
/// resets, because the read loop it retries never succeeds.
fn retry_delay(failures: u32) -> Duration {
    let millis = 500.0 * 1.5_f64.powi(failures.saturating_sub(1).min(64) as i32);
    Duration::from_millis(millis.min(5000.0) as u64)
}

struct ClientConnection {
    transport: Weak<SocketTransport>,
    dispatcher: Dispatcher,
    serialization: RpcSerialization,
    ping: PingOptions,
}

impl ClientConnection {
    async fn run(
        self,
        mut socket: Socket,
        mut outgoing: mpsc::UnboundedReceiver<String>,
        connect: Option<Connect>,
    ) {
        let mut failures = 0;
        loop {
            let mut error = self.serve(socket, outgoing).await;
            (socket, outgoing) = loop {
                let Some(transport) = self.transport.upgrade() else {
                    return;
                };
                // Fail the link before the calls, so a call they start fails too.
                *transport.link.lock().unwrap() = Link::Failed(error.clone());
                drop(transport);
                self.dispatcher.fail_all_client(error.clone());
                let Some(connect) = &connect else { return };
                failures += 1;
                tokio::time::sleep(retry_delay(failures)).await;
                if self.transport.strong_count() == 0 {
                    return;
                }
                match connect().await {
                    Ok(socket) => {
                        let Some(transport) = self.transport.upgrade() else {
                            return;
                        };
                        break (socket, transport.open(self.serialization));
                    }
                    Err(open) => error = open_error(open),
                }
            };
        }
    }

    /// Runs one connection until it drops, and returns why.
    async fn serve(
        &self,
        socket: Socket,
        mut outgoing: mpsc::UnboundedReceiver<String>,
    ) -> RpcClientError {
        let (reader, mut writer) = socket.split();
        let stop = CancellationToken::new();
        let overflow = CancellationToken::new();
        let close = stop.clone();
        let too_large = overflow.clone();
        tokio::spawn(async move {
            loop {
                let frame = tokio::select! {
                    frame = outgoing.recv() => frame,
                    () = close.cancelled() => None,
                };
                let Some(frame) = frame else { break };
                if writer.write(Frame::Text(frame)).await.is_err() {
                    return;
                }
            }
            let event = if too_large.is_cancelled() {
                CloseEvent::new(1009, "")
            } else {
                CloseEvent::default()
            };
            let _ = writer.close(event).await;
        });
        let _stop = stop.drop_guard();
        let mut parser = self.serialization.parser();
        let ping_frame = self
            .serialization
            .parser()
            .encode(&json!({ "_tag": "Ping" }));
        let interval = self.ping.interval;
        let timeout = self.ping.timeout.unwrap_or(interval);
        let mut ticks = tokio::time::interval_at(Instant::now() + interval, interval);
        ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let (mut last_seen, mut awaiting) = (Instant::now(), false);
        let mut reader = reader.text();
        loop {
            let text = tokio::select! {
                text = reader.next() => text,
                _ = ticks.tick() => {
                    if awaiting && last_seen.elapsed() > timeout {
                        tracing::warn!("no frame from the RPC server in {timeout:?}, dropping it");
                        return RpcClientError::Closed;
                    }
                    awaiting = true;
                    if let (Some(frame), Some(transport)) = (&ping_frame, self.transport.upgrade()) {
                        transport.send_frame(frame.clone());
                    }
                    continue;
                }
            };
            let Some(Ok(text)) = text else {
                return RpcClientError::Closed;
            };
            match parser.decode(&text) {
                Ok(messages) => {
                    // Any message the server sends, not only a Pong, shows it is there.
                    if !messages.is_empty() {
                        (last_seen, awaiting) = (Instant::now(), false);
                    }
                    messages
                        .into_iter()
                        .for_each(|message| self.dispatcher.dispatch(message));
                }
                // The rest of the stream cannot be framed, so Effect drops the connection.
                Err(error) => {
                    tracing::error!("Error decoding RPC message: {error}");
                    if error == DecodeError::MaxBufferSizeExceeded {
                        overflow.cancel();
                    }
                    return RpcClientError::Closed;
                }
            }
        }
    }
}
