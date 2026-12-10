use std::future::Future;
use std::net::SocketAddr;

use tokio::net::{TcpListener, ToSocketAddrs};

use crate::socket::Socket;

/// Accepts sockets, as Effect's `SocketServer`. Each connection is a [`Socket`] over its byte
/// stream.
pub struct SocketServer {
    listener: TcpListener,
}

impl SocketServer {
    /// Listens on `address`. Port 0 picks a free port; [`address`](Self::address) tells which.
    pub async fn bind(address: impl ToSocketAddrs) -> std::io::Result<Self> {
        Ok(Self::from_listener(TcpListener::bind(address).await?))
    }

    pub fn from_listener(listener: TcpListener) -> Self {
        Self { listener }
    }

    pub fn address(&self) -> std::io::Result<SocketAddr> {
        self.listener.local_addr()
    }

    /// Runs `handler` on its own task for every socket, until accepting fails.
    pub async fn run<F, Fut>(self, handler: F) -> std::io::Result<()>
    where
        F: Fn(Socket) -> Fut,
        Fut: Future<Output = ()> + Send + 'static,
    {
        loop {
            let (stream, _) = self.listener.accept().await?;
            tokio::spawn(handler(Socket::from_stream(stream)));
        }
    }
}
