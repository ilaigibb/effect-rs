//! A client wired straight to a server in the same process, for tests.

use std::sync::{Arc, Mutex};

use serde_json::Value;

use crate::rpc::rpc_client::{Dispatcher, Transport};
use crate::rpc::rpc_middleware::BoxFuture;
use crate::rpc::rpc_server::{Connection, ConnectionOptions, Outgoing};
use crate::rpc::{RpcClient, RpcClientError, RpcGroup, RpcServer};

struct MemoryTransport {
    connection: Mutex<Connection>,
}

impl Transport for MemoryTransport {
    fn send(&self, message: Value) -> BoxFuture<'static, Result<(), RpcClientError>> {
        // The client never sends after `Eof`, so the connection never asks to stop.
        let _ = self.connection.lock().unwrap().receive(message);
        Box::pin(std::future::ready(Ok(())))
    }

    fn supports_ack(&self) -> bool {
        true
    }
}

impl<G: RpcGroup> RpcClient<G> {
    /// A client for `server` in this process, as Effect's `RpcTest.makeClient`. Messages skip
    /// serialization but otherwise follow the socket protocol, acks included.
    pub fn memory(server: &RpcServer) -> Self {
        let options = ConnectionOptions {
            supports_ack: true,
            supports_span_propagation: true,
            ..ConnectionOptions::default()
        };
        let (connection, mut outbox) = server.connect(options);
        let dispatcher = Dispatcher::default();
        let reader = dispatcher.clone();
        tokio::spawn(async move {
            while let Some(outgoing) = outbox.recv().await {
                if let Outgoing::Message(message) = outgoing {
                    reader.dispatch(message);
                }
            }
            reader.fail_all_client(RpcClientError::Closed);
        });
        Self::from_transport(
            Arc::new(MemoryTransport {
                connection: Mutex::new(connection),
            }),
            dispatcher,
        )
    }
}
