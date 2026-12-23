use std::pin::Pin;
use std::task::{Context, Poll};

use bytes::Bytes;
use futures_util::{Sink, SinkExt, Stream, StreamExt, sink};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt};
use tokio_util::io::ReaderStream;

/// One frame read from or written to a socket. A byte stream reads as `Binary` chunks with no
/// message boundaries; a websocket reads one frame per message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Frame {
    Text(String),
    Binary(Bytes),
}

/// Closes a socket, as Effect's `Socket.CloseEvent`. A byte stream has no close codes and
/// just shuts down its write side.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloseEvent {
    pub code: u16,
    pub reason: String,
}

impl CloseEvent {
    pub fn new(code: u16, reason: impl Into<String>) -> Self {
        Self {
            code,
            reason: reason.into(),
        }
    }
}

impl Default for CloseEvent {
    fn default() -> Self {
        Self::new(1000, "")
    }
}

/// Why a socket failed, as the reasons of Effect's `SocketError`.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SocketError {
    #[error("could not open the socket: {0}")]
    Open(String),
    #[error("could not read from the socket: {0}")]
    Read(String),
    #[error("could not write to the socket: {0}")]
    Write(String),
}

enum Write {
    Frame(Frame),
    // Only websockets send the code and reason.
    Close(#[cfg_attr(not(feature = "websocket"), allow(dead_code))] CloseEvent),
}

/// The frames a socket receives. It ends when the peer closes.
pub struct SocketReader(Pin<Box<dyn Stream<Item = Result<Frame, SocketError>> + Send>>);

impl Stream for SocketReader {
    type Item = Result<Frame, SocketError>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.0.as_mut().poll_next(cx)
    }
}

impl SocketReader {
    /// The frames as text, as Effect's `Socket.readerString`.
    pub fn text(self) -> TextReader {
        TextReader {
            frames: self,
            pending: Vec::new(),
        }
    }
}

/// Frames as text. Binary frames decode as one stream of UTF-8, so a character split across
/// them waits for its rest, as with a streaming `TextDecoder`.
pub struct TextReader {
    frames: SocketReader,
    pending: Vec<u8>,
}

impl TextReader {
    /// Reads and drops what the peer still sends after this side closed. Dropping the socket with
    /// frames unread resets the connection, and the peer would miss the close code.
    #[cfg(feature = "rpc")]
    pub(crate) async fn drain(mut self) {
        let closed = async { while let Some(Ok(_)) = self.frames.next().await {} };
        // As long as `ws`, under Effect's server, waits for the peer to close too.
        let _ = tokio::time::timeout(std::time::Duration::from_secs(30), closed).await;
    }

    fn decode(&mut self, frame: Frame) -> String {
        let bytes = match frame {
            Frame::Text(text) => return text,
            Frame::Binary(bytes) => bytes,
        };
        self.pending.extend_from_slice(&bytes);
        let complete = match std::str::from_utf8(&self.pending) {
            Err(error) if error.error_len().is_none() => error.valid_up_to(),
            _ => self.pending.len(),
        };
        let rest = self.pending.split_off(complete);
        let text = String::from_utf8_lossy(&self.pending).into_owned();
        self.pending = rest;
        text
    }
}

impl Stream for TextReader {
    type Item = Result<String, SocketError>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = &mut *self;
        Pin::new(&mut this.frames)
            .poll_next(cx)
            .map(|frame| frame.map(|frame| frame.map(|frame| this.decode(frame))))
    }
}

/// Sends frames, then optionally a close.
pub struct SocketWriter(Pin<Box<dyn Sink<Write, Error = SocketError> + Send>>);

impl SocketWriter {
    pub async fn write(&mut self, frame: Frame) -> Result<(), SocketError> {
        self.0.send(Write::Frame(frame)).await
    }

    pub async fn close(&mut self, event: CloseEvent) -> Result<(), SocketError> {
        self.0.send(Write::Close(event)).await
    }
}

/// A duplex connection that carries frames, as Effect's `Socket`.
pub struct Socket {
    reader: SocketReader,
    writer: SocketWriter,
}

impl Socket {
    /// A socket over a byte stream that is already open: a TCP or QUIC stream, a pipe, or a
    /// connection a proxy hands over. As in Effect, its frames are whatever chunks arrive, so
    /// the protocol on top must frame its own messages.
    pub fn from_stream<S>(io: S) -> Self
    where
        S: AsyncRead + AsyncWrite + Send + 'static,
    {
        let (read, write) = tokio::io::split(io);
        let reader = ReaderStream::new(read).map(|chunk| {
            chunk
                .map(Frame::Binary)
                .map_err(|error| SocketError::Read(error.to_string()))
        });
        let writer = sink::unfold(write, |mut write, item: Write| async move {
            let written = match item {
                Write::Frame(Frame::Text(text)) => write.write_all(text.as_bytes()).await,
                Write::Frame(Frame::Binary(bytes)) => write.write_all(&bytes).await,
                Write::Close(_) => write.shutdown().await,
            };
            written.map_err(|error| SocketError::Write(error.to_string()))?;
            Ok(write)
        });
        Self {
            reader: SocketReader(Box::pin(reader)),
            writer: SocketWriter(Box::pin(writer)),
        }
    }

    /// Connects a websocket client to `url`, sending `headers` with the upgrade request. With
    /// the `tls` feature, `wss://` trusts the Mozilla roots.
    #[cfg(feature = "websocket")]
    pub async fn connect_websocket<'a>(
        url: &str,
        headers: impl IntoIterator<Item = (&'a str, &'a str)>,
    ) -> Result<Self, SocketError> {
        #[cfg(feature = "tls")]
        return Self::connect_websocket_tls(url, headers, crate::socket::tls::web_roots()).await;
        #[cfg(not(feature = "tls"))]
        connect_websocket(websocket_request(url, headers)?, ()).await
    }

    /// [`connect_websocket`](Self::connect_websocket), trusting what `config` trusts, such as a
    /// private certificate authority.
    #[cfg(all(feature = "tls", feature = "websocket"))]
    pub async fn connect_websocket_tls<'a>(
        url: &str,
        headers: impl IntoIterator<Item = (&'a str, &'a str)>,
        config: std::sync::Arc<rustls::ClientConfig>,
    ) -> Result<Self, SocketError> {
        let connector = tokio_tungstenite::Connector::Rustls(config);
        connect_websocket(websocket_request(url, headers)?, connector).await
    }

    /// The server side of a websocket over a connection an HTTP server just upgraded. The
    /// handshake is done: answer the upgrade request with [`websocket_accept_key`] first.
    #[cfg(feature = "websocket")]
    pub async fn accept_websocket<S>(upgraded: S) -> Self
    where
        S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        use tokio_tungstenite::tungstenite::protocol::Role;

        let socket = tokio_tungstenite::WebSocketStream::from_raw_socket(
            upgraded,
            Role::Server,
            Some(websocket_config(Role::Server)),
        )
        .await;
        Self::from_websocket(socket)
    }

    /// A socket over an open websocket, such as one a server just upgraded.
    #[cfg(feature = "websocket")]
    pub fn from_websocket<S>(socket: tokio_tungstenite::WebSocketStream<S>) -> Self
    where
        S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        use tokio_tungstenite::tungstenite::Message;
        use tokio_tungstenite::tungstenite::protocol::CloseFrame;

        let (sink, source) = socket.split();
        let reader = source
            .take_while(|message| std::future::ready(!matches!(message, Ok(Message::Close(_)))))
            .filter_map(|message| {
                std::future::ready(match message {
                    Ok(Message::Text(text)) => Some(Ok(Frame::Text(text.as_str().to_owned()))),
                    Ok(Message::Binary(bytes)) => Some(Ok(Frame::Binary(bytes))),
                    Ok(_) => None,
                    Err(error) => Some(Err(SocketError::Read(error.to_string()))),
                })
            });
        let writer = sink
            .with(|item: Write| {
                std::future::ready(Ok::<_, tokio_tungstenite::tungstenite::Error>(match item {
                    Write::Frame(Frame::Text(text)) => Message::text(text),
                    Write::Frame(Frame::Binary(bytes)) => Message::binary(bytes),
                    Write::Close(event) => Message::Close(Some(CloseFrame {
                        code: event.code.into(),
                        reason: event.reason.into(),
                    })),
                }))
            })
            .sink_map_err(|error| SocketError::Write(error.to_string()));
        Self {
            reader: SocketReader(Box::pin(reader)),
            writer: SocketWriter(Box::pin(writer)),
        }
    }

    /// The reader and writer, to read and write from separate tasks.
    pub fn split(self) -> (SocketReader, SocketWriter) {
        (self.reader, self.writer)
    }
}

/// Size limits as Effect's Node websockets have them: its server's `ws` takes messages and frames
/// up to 100 MiB, its client, Node's global `WebSocket`, any size.
#[cfg(feature = "websocket")]
fn websocket_config(
    role: tokio_tungstenite::tungstenite::protocol::Role,
) -> tokio_tungstenite::tungstenite::protocol::WebSocketConfig {
    use tokio_tungstenite::tungstenite::protocol::{Role, WebSocketConfig};

    let max = match role {
        Role::Server => Some(100 << 20),
        Role::Client => None,
    };
    WebSocketConfig::default()
        .max_message_size(max)
        .max_frame_size(max)
}

#[cfg(all(feature = "websocket", feature = "tls"))]
type Tls = tokio_tungstenite::Connector;
#[cfg(all(feature = "websocket", not(feature = "tls")))]
type Tls = ();

/// Connects as `tokio_tungstenite::connect_async` does, but opens the TCP connection itself.
#[cfg(feature = "websocket")]
async fn connect_websocket(
    request: tokio_tungstenite::tungstenite::handshake::client::Request,
    tls: Tls,
) -> Result<Socket, SocketError> {
    let open = |error: &dyn std::fmt::Display| SocketError::Open(error.to_string());
    let uri = request.uri();
    let port = match uri.scheme_str() {
        Some("ws") => 80,
        Some("wss") if cfg!(feature = "tls") => 443,
        Some("wss") => return Err(open(&"wss:// needs rsfx's tls feature")),
        _ => return Err(open(&"the URL scheme is not ws or wss")),
    };
    let port = uri.port_u16().unwrap_or(port);
    let host = uri.host().ok_or_else(|| open(&"the URL has no host"))?;
    let host = host
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_owned();
    let mut refused = None;
    for address in tokio::net::lookup_host((host, port))
        .await
        .map_err(|e| open(&e))?
    {
        let socket = match address {
            std::net::SocketAddr::V4(_) => tokio::net::TcpSocket::new_v4(),
            std::net::SocketAddr::V6(_) => tokio::net::TcpSocket::new_v6(),
        };
        let socket = socket.map_err(|e| open(&e))?;
        #[cfg(windows)]
        if address.ip().is_loopback() {
            refuse_loopback_at_once(&socket);
        }
        match socket.connect(address).await {
            Ok(stream) => {
                let config =
                    websocket_config(tokio_tungstenite::tungstenite::protocol::Role::Client);
                #[cfg(feature = "tls")]
                let handshake = tokio_tungstenite::client_async_tls_with_config(
                    request,
                    stream,
                    Some(config),
                    Some(tls),
                );
                #[cfg(not(feature = "tls"))]
                let handshake = {
                    let () = tls;
                    tokio_tungstenite::client_async_with_config(request, stream, Some(config))
                };
                let (socket, _) = handshake.await.map_err(|e| open(&e))?;
                return Ok(Socket::from_websocket(socket));
            }
            Err(error) => refused = Some(error),
        }
    }
    Err(refused.map_or_else(|| open(&"the host has no address"), |e| open(&e)))
}

/// Windows retries a refused connection for 2 s, even to a closed loopback port. Node's libuv
/// turns that off for loopback, so a local server that is down fails at once; so do we.
#[cfg(all(feature = "websocket", windows))]
fn refuse_loopback_at_once(socket: &tokio::net::TcpSocket) {
    use std::os::windows::io::AsRawSocket;
    use windows_sys::Win32::Networking::WinSock::{
        SIO_TCP_INITIAL_RTO, TCP_INITIAL_RTO_NO_SYN_RETRANSMISSIONS, TCP_INITIAL_RTO_PARAMETERS,
        WSAIoctl,
    };
    // libuv sets both fields to this value; the second keeps its low byte.
    let parameters = TCP_INITIAL_RTO_PARAMETERS {
        Rtt: TCP_INITIAL_RTO_NO_SYN_RETRANSMISSIONS,
        MaxSynRetransmissions: TCP_INITIAL_RTO_NO_SYN_RETRANSMISSIONS as u8,
    };
    let mut returned = 0;
    // SAFETY: the socket is open, and the ioctl only reads `parameters` for the call. Like
    // libuv, ignore a failure: older Windows lacks the ioctl and keeps its 2 s retries.
    unsafe {
        WSAIoctl(
            socket.as_raw_socket() as usize,
            SIO_TCP_INITIAL_RTO,
            std::ptr::from_ref(&parameters).cast(),
            size_of::<TCP_INITIAL_RTO_PARAMETERS>() as u32,
            std::ptr::null_mut(),
            0,
            &mut returned,
            std::ptr::null_mut(),
            None,
        );
    }
}

#[cfg(feature = "websocket")]
fn websocket_request<'a>(
    url: &str,
    headers: impl IntoIterator<Item = (&'a str, &'a str)>,
) -> Result<tokio_tungstenite::tungstenite::handshake::client::Request, SocketError> {
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;
    use tokio_tungstenite::tungstenite::http::{HeaderName, HeaderValue};

    let open = |error: &dyn std::fmt::Display| SocketError::Open(error.to_string());
    let mut request = url.into_client_request().map_err(|e| open(&e))?;
    for (name, value) in headers {
        let name = HeaderName::from_bytes(name.as_bytes()).map_err(|e| open(&e))?;
        let value = HeaderValue::from_str(value).map_err(|e| open(&e))?;
        request.headers_mut().append(name, value);
    }
    Ok(request)
}

/// The `sec-websocket-accept` header that answers an upgrade request's `sec-websocket-key`.
#[cfg(feature = "websocket")]
pub fn websocket_accept_key(key: &[u8]) -> String {
    tokio_tungstenite::tungstenite::handshake::derive_accept_key(key)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_character_split_across_frames_waits_for_its_rest() {
        let bytes = "é\n".as_bytes();
        let frames = [&bytes[..1], &bytes[1..]]
            .map(|chunk| Ok(Frame::Binary(Bytes::copy_from_slice(chunk))));
        let reader = SocketReader(Box::pin(futures_util::stream::iter(frames)));
        let text: Vec<_> = reader.text().map(Result::unwrap).collect().await;
        assert_eq!(text, ["", "é\n"]);
    }

    /// Effect's Node client, the global `WebSocket`, reads a message of any size.
    #[cfg(feature = "websocket")]
    #[tokio::test]
    async fn the_websocket_client_reads_a_message_past_tungstenites_limits() {
        const SIZE: usize = 65 << 20;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
            let message = tokio_tungstenite::tungstenite::Message::binary(vec![1; SIZE]);
            socket.send(message).await.unwrap();
        });
        let socket = Socket::connect_websocket(&format!("ws://127.0.0.1:{port}"), [])
            .await
            .unwrap();
        let (mut reader, _writer) = socket.split();
        match reader.next().await {
            Some(Ok(Frame::Binary(bytes))) => assert_eq!(bytes.len(), SIZE),
            other => panic!("expected the message, got {other:?}"),
        }
    }
}
