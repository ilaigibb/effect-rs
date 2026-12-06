use serde::{Deserialize, Serialize};

/// The transport failed, as Effect's `RpcClientError`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[serde(tag = "_tag")]
pub enum RpcClientError {
    #[error("could not connect to the RPC server: {message}")]
    Connect { message: String },
    #[error("the connection to the RPC server closed")]
    Closed,
    #[error("RPC protocol error: {message}")]
    Protocol { message: String },
}
