//! The socket protocol on top of `rsfx-socket`: Effect's `RpcServer.layerProtocolSocketServer`
//! and `layerProtocolWebsocket` on the server, `RpcClient.layerProtocolSocket` on the client.
//! One encoded message per write, acks supported.

use std::ops::ControlFlow;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::StreamExt;
use rsfx_http::http::Extensions;
use rsfx_socket::{CloseEvent, Frame, Socket};
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio::time::{Instant, MissedTickBehavior};
use tokio_util::sync::CancellationToken;

use crate::rpc_client::{Dispatcher, Transport};
use crate::rpc_middleware::BoxFuture;
use crate::rpc_serialization::DecodeError;
use crate::rpc_server::{ConnectionOptions, Outgoing};
use crate::{RpcClient, RpcClientError, RpcGroup, RpcSerialization, RpcServer};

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
/// [`RpcContext::client`](crate::RpcContext::client).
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

    use rsfx_http::http::request::Parts;
    use rsfx_http::http::{Request, StatusCode};
    use rsfx_http::{Body, Handler, WebSocketUpgrade, empty_response};

    use super::serve_socket_with_headers;
    use crate::protocol::http::{Connect, fixed, header_pairs, per_client};
    use crate::{RpcSerialization, RpcServer};

    impl RpcServer {
        /// Upgrades requests to RPC websockets, as Effect's `RpcServer.toHttpEffectWebsocket`.
        /// Add it to an [`HttpRouter`](rsfx_http::HttpRouter) as a `GET` route.
        pub fn websocket_handler(&self, serialization: RpcSerialization) -> impl Handler {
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
                    _ = overflow.cancelled() => {
                        let reason = DecodeError::MaxBufferSizeExceeded.to_string();
                        let _ = writer.close(CloseEvent::new(1009, reason)).await;
                        return;
                    }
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
            // Effect's socket closes as "going away" when the server stops reading it.
            let _ = writer.close(CloseEvent::new(1001, "")).await;
        }
    });
    let mut reader = reader.text();
    while let Some(Ok(text)) = reader.next().await {
        let decoded = parser.lock().unwrap().decode(&text);
        let received = match decoded {
            Ok(messages) => messages
                .into_iter()
                .try_for_each(|message| connection.receive(message)),
            // Effect closes the socket but keeps reading it.
            Err(DecodeError::MaxBufferSizeExceeded) => {
                overflow.cancel();
                ControlFlow::Continue(())
            }
            Err(error) => {
                connection.defect(error.defect());
                ControlFlow::Continue(())
            }
        };
        if received.is_break() {
            break;
        }
    }
    drop(connection);
    stop.cancel();
    let _ = write.await;
}

struct SocketTransport {
    frames: mpsc::UnboundedSender<String>,
    parser: Mutex<crate::rpc_serialization::Parser>,
}

impl Transport for SocketTransport {
    fn send(&self, message: Value) -> BoxFuture<'static, Result<(), RpcClientError>> {
        let sent = match self.parser.lock().unwrap().encode(&message) {
            Some(frame) => self.frames.send(frame).map_err(|_| RpcClientError::Closed),
            None => Ok(()),
        };
        Box::pin(std::future::ready(sent))
    }

    fn supports_ack(&self) -> bool {
        true
    }
}

/// How a socket client checks the server is still there, as the options of Effect's
/// `RpcClient.makeProtocolSocket`. It pings every `interval`; when nothing has come back for
/// `timeout` (the interval when `None`) at a ping, it fails its calls and closes.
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

impl<G: RpcGroup> RpcClient<G> {
    /// A client over `socket`, as Effect's `RpcClient.layerProtocolSocket`. Over a byte
    /// stream, use a serialization that frames its messages.
    pub fn socket(socket: Socket, serialization: RpcSerialization) -> Self {
        Self::socket_with_ping(socket, serialization, PingOptions::default())
    }

    /// [`socket`](Self::socket), pinging as `ping` says. It never reconnects.
    pub fn socket_with_ping(
        socket: Socket,
        serialization: RpcSerialization,
        ping: PingOptions,
    ) -> Self {
        let (reader, mut writer) = socket.split();
        let (frames, mut outgoing) = mpsc::unbounded_channel::<String>();
        let silent = CancellationToken::new();
        let close = silent.clone();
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
            let _ = writer.close(CloseEvent::default()).await;
        });
        let dispatcher = Dispatcher::default();
        let dispatch = dispatcher.clone();
        // Weak, so dropping the client still ends the writer and closes the socket.
        let pings = frames.downgrade();
        tokio::spawn(async move {
            let mut parser = serialization.parser();
            let ping_frame = serialization.parser().encode(&json!({ "_tag": "Ping" }));
            let timeout = ping.timeout.unwrap_or(ping.interval);
            let mut ticks = tokio::time::interval_at(Instant::now() + ping.interval, ping.interval);
            ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
            let (mut last_seen, mut awaiting) = (Instant::now(), false);
            let mut reader = reader.text();
            loop {
                let text = tokio::select! {
                    text = reader.next() => text,
                    _ = ticks.tick() => {
                        if awaiting && last_seen.elapsed() > timeout {
                            tracing::warn!("no frame from the RPC server in {timeout:?}, closing");
                            silent.cancel();
                            break;
                        }
                        awaiting = true;
                        if let (Some(frame), Some(pings)) = (&ping_frame, pings.upgrade()) {
                            let _ = pings.send(frame.clone());
                        }
                        continue;
                    }
                };
                let Some(Ok(text)) = text else { break };
                match parser.decode(&text) {
                    Ok(messages) => {
                        // Any message the server sends, not only a Pong, shows it is there.
                        if !messages.is_empty() {
                            (last_seen, awaiting) = (Instant::now(), false);
                        }
                        messages
                            .into_iter()
                            .for_each(|message| dispatch.dispatch(message));
                    }
                    Err(error) => dispatch.fail_all_client(RpcClientError::Protocol {
                        message: format!("Error decoding message: {error}"),
                    }),
                }
            }
            dispatch.fail_all_client(RpcClientError::Closed);
        });
        let transport = SocketTransport {
            frames,
            parser: Mutex::new(serialization.parser()),
        };
        Self::from_transport(Arc::new(transport), dispatcher)
    }

    /// Connects to a websocket RPC server such as Effect's `RpcServer.layerProtocolWebsocket`.
    #[cfg(feature = "websocket")]
    pub async fn websocket(
        url: &str,
        serialization: RpcSerialization,
    ) -> Result<Self, RpcClientError> {
        Self::websocket_with_headers(url, serialization, &crate::Headers::default()).await
    }

    /// [`websocket`](Self::websocket), sending `headers` with the upgrade request, such as the
    /// `authorization` a server checks before it accepts the socket.
    #[cfg(feature = "websocket")]
    pub async fn websocket_with_headers(
        url: &str,
        serialization: RpcSerialization,
        headers: &crate::Headers,
    ) -> Result<Self, RpcClientError> {
        let socket = Socket::connect_websocket(url, headers.iter())
            .await
            .map_err(|error| RpcClientError::Connect {
                message: error.to_string(),
            })?;
        Ok(Self::socket(socket, serialization))
    }
}
