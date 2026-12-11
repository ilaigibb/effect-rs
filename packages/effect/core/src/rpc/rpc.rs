//! Contracts: Effect's `Rpc`, as plain Rust items a generator can print. Groups of them are in
//! [`rpc_group`](crate::rpc::rpc_group).
//!
//! An RPC is its payload type. The type names the tag, the success and the error:
//!
//! ```
//! # extern crate rsfx_core as rsfx;
//! use rsfx::rpc::{Rpc, Unary, rpc_group};
//! use serde::{Deserialize, Serialize};
//!
//! #[derive(Serialize, Deserialize)]
//! pub struct GetUser { pub id: String }
//!
//! impl Rpc for GetUser {
//!     const TAG: &'static str = "GetUser";
//!     type Kind = Unary;
//!     type Success = String;
//!     type Error = rsfx::Never;
//! }
//!
//! rpc_group!(pub struct Users { GetUser });
//! ```
//!
//! `#[rsfx::rpc::rpc(success = String)]` on the payload type writes the same `impl`.

use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::schema::SchemaError;

/// One RPC, implemented by its payload type, as `Rpc.make` in Effect.
///
/// A payload-less RPC is a unit struct: it crosses as `null`, like Effect's `Schema.Void`.
/// Typed errors are serde types tagged with `_tag`, usually an enum with
/// `#[serde(tag = "_tag")]`. `Error` is what the handler returns; what a group's middleware can
/// add belongs in that group's [`Member::Failure`](crate::rpc::Member::Failure).
pub trait Rpc: Serialize + DeserializeOwned + Send + 'static {
    /// The tag that names this RPC on the wire.
    const TAG: &'static str;
    /// [`Unary`] for one response, [`Streaming`] for a stream of `Success` values.
    type Kind: RpcKind;
    /// The success value, or each streamed element for a [`Streaming`] RPC.
    type Success: Serialize + DeserializeOwned + Send + 'static;
    type Error: Serialize + DeserializeOwned + Send + 'static;

    /// A success as it crosses. Generated RPCs check it against its schema, since the serde of a
    /// Rust type a schema names does not run the schema's checks.
    #[doc(hidden)]
    fn encode_success(value: &Self::Success) -> Result<serde_json::Value, SchemaError> {
        serde_json::to_value(value).map_err(|error| SchemaError::Serde(error.to_string()))
    }

    #[doc(hidden)]
    fn decode_success(json: serde_json::Value) -> Result<Self::Success, SchemaError> {
        serde_json::from_value(json).map_err(|error| SchemaError::Serde(error.to_string()))
    }

    #[doc(hidden)]
    fn decode_error(json: serde_json::Value) -> Result<Self::Error, SchemaError> {
        serde_json::from_value(json).map_err(|error| SchemaError::Serde(error.to_string()))
    }

    #[doc(hidden)]
    fn encode_error(error: &Self::Error) -> Result<serde_json::Value, SchemaError> {
        serde_json::to_value(error).map_err(|error| SchemaError::Serde(error.to_string()))
    }
}

/// An RPC that answers once.
pub enum Unary {}

/// An RPC that answers with a stream, as `stream: true` in Effect.
pub enum Streaming {}

pub trait RpcKind: sealed::Sealed + Send + 'static {
    const STREAM: bool;
}

impl RpcKind for Unary {
    const STREAM: bool = false;
}

impl RpcKind for Streaming {
    const STREAM: bool = true;
}

mod sealed {
    pub trait Sealed {}
    impl Sealed for super::Unary {}
    impl Sealed for super::Streaming {}
}
