//! rsfx counterpart of `effect/rpc`: a server and client that real Effect cannot tell from its own.
//!
//! Modules mirror Effect's: [`Rpc`]/[`RpcGroup`] contracts, [`RpcServer`], [`RpcClient`],
//! [`RpcMiddleware`] and [`Serialization`] (`RpcSerialization`). Transports are the memory one
//! (always), websockets (`websocket` feature) and HTTP (`http` feature).

pub mod json;
mod protocol;
mod rpc;
mod rpc_client;
mod rpc_client_error;
mod rpc_message;
mod rpc_middleware;
mod rpc_serialization;
mod rpc_server;

pub use rsfx::{Cause, Defect, Exit, Never, Reason, Redacted};
pub use rsfx_macros::rpc;
pub use rsfx_socket as socket;

/// The `http` crate, for the request parts and status codes of [`Routes`] callbacks.
#[cfg(feature = "http")]
pub use hyper::http;
#[cfg(feature = "http")]
pub use protocol::router::{Routes, serve, serve_connection};
pub use protocol::socket::serve_socket;
pub use rpc::{Member, Rpc, RpcGroup, RpcInfo, RpcKind, Streaming, Unary};
pub use rpc_client::{CallOptions, RpcClient, RpcError, RpcStream};
pub use rpc_client_error::RpcClientError;
pub use rpc_message::{Headers, RequestId, TraceContext};
pub use rpc_middleware::RpcMiddleware;
pub use rpc_serialization::{DecodeError, Parser, Serialization};
pub use rpc_server::{
    Connection, ConnectionOptions, MissingHandlers, Outgoing, RpcContext, RpcServer,
    RpcServerBuilder, RpcServerOptions, RpcSpan,
};
