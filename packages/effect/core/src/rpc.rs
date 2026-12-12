//! `effect/rpc`: a server and client that real Effect cannot tell from its own.
//!
//! Modules mirror Effect's: [`Rpc`]/[`RpcGroup`] contracts, [`RpcServer`], [`RpcClient`],
//! [`RpcMiddleware`] and [`RpcSerialization`]. Transports are the memory one
//! (always), websockets (`websocket` feature) and HTTP (`http` feature).

mod json;
mod protocol;
mod rpc;
mod rpc_client;
mod rpc_client_error;
mod rpc_failure;
mod rpc_group;
mod rpc_message;
mod rpc_middleware;
pub mod rpc_serialization;
mod rpc_server;

pub use crate::http::Headers;
pub use crate::rpc_group;
pub use crate::{Cause, Defect, Exit, Never, Reason, Redacted};
pub use rsfx_macros::rpc;

pub use protocol::relay::relay;
pub use protocol::socket::{PingOptions, serve_socket, serve_socket_annotated};
pub use rpc::{Rpc, RpcKind, Streaming, Unary};
pub use rpc_client::{CallOptions, RpcClient, RpcError, RpcStream};
pub use rpc_client_error::RpcClientError;
pub use rpc_failure::Failure;
pub use rpc_group::{Includes, Member, RpcGroup, RpcInfo};
pub use rpc_message::RequestId;
pub use rpc_middleware::{MiddlewareKey, RpcMiddleware};
pub use rpc_serialization::RpcSerialization;
pub use rpc_server::{
    Connection, ConnectionOptions, MissingHandlers, Outgoing, RpcContext, RpcServer,
    RpcServerBuilder, RpcServerOptions, ServerClient,
};
