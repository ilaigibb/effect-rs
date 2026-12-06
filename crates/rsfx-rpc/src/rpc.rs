//! Contracts: Effect's `Rpc` and `RpcGroup`, as plain Rust items a generator can print.
//!
//! An RPC is its payload type. The type names the tag, the success and the error:
//!
//! ```
//! use rsfx_rpc::{Rpc, Unary, rpc_group};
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
//! `#[rsfx_rpc::rpc(success = String)]` on the payload type writes the same `impl`.

use serde::Serialize;
use serde::de::DeserializeOwned;

/// One RPC, implemented by its payload type, as `Rpc.make` in Effect.
///
/// A payload-less RPC is a unit struct: it crosses as `null`, like Effect's `Schema.Void`.
/// Typed errors are serde types tagged with `_tag`, usually an enum with
/// `#[serde(tag = "_tag")]`. Errors that middleware can produce belong in `Error` too.
pub trait Rpc: Serialize + DeserializeOwned + Send + 'static {
    /// The tag that names this RPC on the wire.
    const TAG: &'static str;
    /// [`Unary`] for one response, [`Streaming`] for a stream of `Success` values.
    type Kind: RpcKind;
    /// The success value, or each streamed element for a [`Streaming`] RPC.
    type Success: Serialize + DeserializeOwned + Send + 'static;
    type Error: Serialize + DeserializeOwned + Send + 'static;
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

/// What a group knows about each of its RPCs without their types.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RpcInfo {
    pub tag: &'static str,
    pub stream: bool,
}

/// A set of RPCs served and called together, as `RpcGroup.make` in Effect. Write one with
/// [`rpc_group!`](crate::rpc_group).
pub trait RpcGroup: Send + Sync + 'static {
    const NAME: &'static str;
    const RPCS: &'static [RpcInfo];
}

/// Marks `Self` as part of group `G`, so `G`'s servers and clients accept it.
pub trait Member<G: RpcGroup>: Rpc {}

/// Declares an [`RpcGroup`]: a unit struct listing its RPCs.
///
/// ```ignore
/// rsfx_rpc::rpc_group!(pub struct Users { GetUser, StreamUsers });
/// ```
#[macro_export]
macro_rules! rpc_group {
    ($(#[$meta:meta])* $vis:vis struct $name:ident { $($rpc:ty),* $(,)? }) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, Default)]
        $vis struct $name;

        impl $crate::RpcGroup for $name {
            const NAME: &'static str = stringify!($name);
            const RPCS: &'static [$crate::RpcInfo] = &[$(
                $crate::RpcInfo {
                    tag: <$rpc as $crate::Rpc>::TAG,
                    stream: <<$rpc as $crate::Rpc>::Kind as $crate::RpcKind>::STREAM,
                }
            ),*];
        }

        $(impl $crate::Member<$name> for $rpc {})*
    };
}
