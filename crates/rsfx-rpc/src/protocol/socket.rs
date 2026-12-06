//! The websocket protocol: Effect's `RpcServer.layerProtocolWebsocket` and
//! `RpcClient.layerProtocolSocket`. One frame per encoded message, acks supported.

use std::ops::ControlFlow;
use std::sync::{Arc, Mutex};

use futures_util::{SinkExt, StreamExt};
use serde_json::Value;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::mpsc;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::{HeaderName, HeaderValue};
use tokio_tungstenite::tungstenite::protocol::CloseFrame;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_util::sync::CancellationToken;

use crate::rpc_client::{Dispatcher, Transport};
use crate::rpc_middleware::BoxFuture;
use crate::rpc_server::{ConnectionOptions, Outgoing};
use crate::{Headers, RpcClient, RpcClientError, RpcGroup, RpcServer, Serialization};

fn frame_text(message: Message) -> Option<String> {
    match message {
        Message::Text(text) => Some(text.as_str().to_owned()),
        Message::Binary(bytes) => Some(String::from_utf8_lossy(&bytes).into_owned()),
        _ => None,
    }
}

/// Serves one websocket client until it disconnects. `headers` are the upgrade request's,
/// which Effect puts before each request's own.
pub(crate) async fn serve_socket<S>(
    server: RpcServer,
    socket: WebSocketStream<S>,
    serialization: Serialization,
    headers: Vec<(String, String)>,
) where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let (mut sink, mut source) = socket.split();
    let options = ConnectionOptions {
        supports_ack: true,
        supports_span_propagation: true,
        headers,
    };
    let (connection, mut outbox) = server.connect(options);
    // One parser per connection: JSON-RPC answers a batch with one frame, so encoding needs to
    // know what decoding saw.
    let parser = Arc::new(Mutex::new(serialization.parser()));
    let stop = CancellationToken::new();
    let writer = tokio::spawn({
        let parser = Arc::clone(&parser);
        let stop = stop.clone();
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
                if sink.send(Message::text(frame)).await.is_err() {
                    return;
                }
            }
            // Effect's socket closes as "going away" when the server stops reading it.
            let close = CloseFrame {
                code: CloseCode::Away,
                reason: "".into(),
            };
            let _ = sink.send(Message::Close(Some(close))).await;
        }
    });
    while let Some(Ok(frame)) = source.next().await {
        let Some(text) = frame_text(frame) else {
            continue;
        };
        let decoded = parser.lock().unwrap().decode(&text);
        let received = match decoded {
            Ok(messages) => messages
                .into_iter()
                .try_for_each(|message| connection.receive(message)),
            Err(error) => {
                connection.defect(error.0);
                ControlFlow::Continue(())
            }
        };
        if received.is_break() {
            break;
        }
    }
    drop(connection);
    stop.cancel();
    let _ = writer.await;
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

impl<G: RpcGroup> RpcClient<G> {
    /// Connects to a websocket RPC server such as Effect's `RpcServer.layerProtocolWebsocket`.
    pub async fn websocket(
        url: &str,
        serialization: Serialization,
    ) -> Result<Self, RpcClientError> {
        Self::websocket_with_headers(url, serialization, &Headers::default()).await
    }

    /// [`websocket`](Self::websocket), sending `headers` with the upgrade request, such as the
    /// `authorization` a server checks before it accepts the socket.
    pub async fn websocket_with_headers(
        url: &str,
        serialization: Serialization,
        headers: &Headers,
    ) -> Result<Self, RpcClientError> {
        let connect = |error: &dyn std::fmt::Display| RpcClientError::Connect {
            message: error.to_string(),
        };
        let mut request = url.into_client_request().map_err(|e| connect(&e))?;
        for (name, value) in headers.iter() {
            let name = HeaderName::from_bytes(name.as_bytes()).map_err(|e| connect(&e))?;
            let value = HeaderValue::from_str(value).map_err(|e| connect(&e))?;
            request.headers_mut().append(name, value);
        }
        let (socket, _) = tokio_tungstenite::connect_async(request)
            .await
            .map_err(|e| connect(&e))?;
        let (mut sink, mut source) = socket.split();
        let (frames, mut outgoing) = mpsc::unbounded_channel::<String>();
        tokio::spawn(async move {
            while let Some(frame) = outgoing.recv().await {
                if sink.send(Message::text(frame)).await.is_err() {
                    return;
                }
            }
            let _ = sink.close().await;
        });
        let dispatcher = Dispatcher::default();
        let reader = dispatcher.clone();
        tokio::spawn(async move {
            let mut parser = serialization.parser();
            while let Some(Ok(frame)) = source.next().await {
                let Some(text) = frame_text(frame) else {
                    continue;
                };
                match parser.decode(&text) {
                    Ok(messages) => messages
                        .into_iter()
                        .for_each(|message| reader.dispatch(message)),
                    Err(error) => reader.fail_all_client(RpcClientError::Protocol {
                        message: format!("Error decoding message: {}", error.0),
                    }),
                }
            }
            reader.fail_all_client(RpcClientError::Closed);
        });
        let transport = SocketTransport {
            frames,
            parser: Mutex::new(serialization.parser()),
        };
        Ok(Self::from_transport(Arc::new(transport), dispatcher))
    }
}
