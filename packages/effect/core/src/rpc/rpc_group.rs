//! Effect's `RpcGroup`: the RPCs a server serves and a client calls together.

use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::rpc::Rpc;
use crate::schema::SchemaError;

/// What a group knows about each of its RPCs without their types.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RpcInfo {
    pub tag: &'static str,
    pub stream: bool,
    /// The keys of the RPC's middleware in this group, in the order Effect's `rpc.middlewares`
    /// lists them.
    pub middleware: &'static [&'static str],
    /// The RPC's annotations in this group whose values are JSON: each key with its value as
    /// JSON text. Effect's `Rpc.annotate` and `RpcGroup.annotateRpcs` set them.
    pub annotations: &'static [(&'static str, &'static str)],
}

impl RpcInfo {
    /// The annotation under `key`, as Effect's `Context.getOption(rpc.annotations, key)`.
    pub fn annotation(&self, key: &str) -> Option<serde_json::Value> {
        let (_, json) = self.annotations.iter().find(|(name, _)| *name == key)?;
        serde_json::from_str(json).ok()
    }

    /// [`annotation`](Self::annotation) as a `T`: `None` when absent or not a `T`.
    pub fn annotation_as<T: DeserializeOwned>(&self, key: &str) -> Option<T> {
        serde_json::from_value(self.annotation(key)?).ok()
    }
}

/// A set of RPCs served and called together, as `RpcGroup.make` in Effect. Write one with
/// [`rpc_group!`](crate::rpc::rpc_group).
pub trait RpcGroup: Send + Sync + 'static {
    const NAME: &'static str;
    const RPCS: &'static [RpcInfo];
    /// RPCs of the TypeScript group that Rust cannot make, by tag, with why. Clients call the
    /// rest; a server for the group never builds, so Effect's callers never meet a missing RPC.
    const UNUSABLE: &'static [(&'static str, &'static str)] = &[];
}

/// Marks `Self` as part of group `G`, so `G`'s servers and clients accept it. One RPC can be a
/// member of several groups, as Effect's `RpcGroup.merge` shares it.
pub trait Member<G: RpcGroup>: Rpc {
    /// Every failure a call through `G` can return, as Effect's `Rpc.exitSchema` builds it: the
    /// RPC's [`Error`](Rpc::Error) and the errors of `G`'s middleware for it.
    type Failure: Serialize + DeserializeOwned + Send + 'static;

    /// A failure as a client reads it. A member whose failure is its RPC's error reads it as the
    /// RPC does, through its schema when generated.
    #[doc(hidden)]
    fn decode_failure(json: serde_json::Value) -> Result<Self::Failure, SchemaError> {
        serde_json::from_value(json).map_err(|error| SchemaError::Serde(error.to_string()))
    }
}

/// `Self` holds every RPC of `H` as the same Rust type, as a group built with Effect's
/// `H.merge(...)` does. A server for `Self` registers `H`'s handlers through
/// [`include`](crate::rpc::RpcServerBuilder::include).
#[diagnostic::on_unimplemented(
    message = "`{Self}` does not hold every RPC of `{H}`",
    note = "a group holds another's RPCs when TypeScript builds it with `{H}.merge(...)` or `X.merge({H})`"
)]
pub trait Includes<H: RpcGroup>: RpcGroup {}

impl<G: RpcGroup> Includes<G> for G {}

/// Declares an [`RpcGroup`]: a unit struct listing its RPCs.
///
/// ```ignore
/// rsfx::rpc::rpc_group!(pub struct Users { GetUser, StreamUsers => UsersFailure });
/// ```
///
/// A member's [`Failure`](Member::Failure) is its `Error` unless given after `=>`. Generated
/// members follow with their [`RpcInfo`] middleware and annotations,
/// `["key", ...] { "key": "json", ... }`, and generated groups end with
/// `unusable { "tag" => "why", ... }` for RPCs Rust cannot make.
#[macro_export]
macro_rules! rpc_group {
    (@member $name:ident $rpc:ty) => {
        impl $crate::rpc::Member<$name> for $rpc {
            type Failure = <$rpc as $crate::rpc::Rpc>::Error;

            fn decode_failure(
                json: $crate::schema::codec::Value,
            ) -> ::std::result::Result<Self::Failure, $crate::schema::SchemaError> {
                <$rpc as $crate::rpc::Rpc>::decode_error(json)
            }
        }
    };
    (@member $name:ident $rpc:ty => $failure:ty) => {
        impl $crate::rpc::Member<$name> for $rpc {
            type Failure = $failure;
        }
    };
    (
        $(#[$meta:meta])* $vis:vis struct $name:ident { $(
            $rpc:ty $(=> $failure:ty)?
            $([$($middleware:literal),* $(,)?] { $($key:literal: $value:literal),* $(,)? })?
        ),* $(,)? }
        $(unusable { $($tag:literal => $why:literal),* $(,)? })?
    ) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, Default)]
        $vis struct $name;

        impl $crate::rpc::RpcGroup for $name {
            const NAME: &'static str = stringify!($name);
            const RPCS: &'static [$crate::rpc::RpcInfo] = &[$(
                $crate::rpc::RpcInfo {
                    tag: <$rpc as $crate::rpc::Rpc>::TAG,
                    stream: <<$rpc as $crate::rpc::Rpc>::Kind as $crate::rpc::RpcKind>::STREAM,
                    middleware: &[$($($middleware),*)?],
                    annotations: &[$($(($key, $value)),*)?],
                }
            ),*];
            const UNUSABLE: &'static [(&'static str, &'static str)] = &[$($(($tag, $why)),*)?];
        }

        $($crate::rpc_group!(@member $name $rpc $(=> $failure)?);)*
    };
}
