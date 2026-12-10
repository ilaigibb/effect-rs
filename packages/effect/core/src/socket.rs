//! `effect/socket`: a [`Socket`] that reads and writes frames over a
//! websocket or any duplex byte stream, and a [`SocketServer`] that accepts them.

mod socket;
mod socket_server;
#[cfg(all(feature = "websocket", feature = "tls"))]
mod tls;

#[cfg(feature = "websocket")]
pub use socket::websocket_accept_key;
pub use socket::{CloseEvent, Frame, Socket, SocketError, SocketReader, SocketWriter, TextReader};
pub use socket_server::SocketServer;

/// The TLS library `wss://` runs on, to build a [`rustls::ClientConfig`] that trusts a private
/// authority.
#[cfg(feature = "tls")]
pub use rustls;
