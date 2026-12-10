//! Effect's `RpcGroup`: the RPCs a server serves and a client calls together.

use crate::rpc::Rpc;

/// What a group knows about each of its RPCs without their types.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RpcInfo {
    pub tag: &'static str,
    pub stream: bool,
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

/// Marks `Self` as part of group `G`, so `G`'s servers and clients accept it.
pub trait Member<G: RpcGroup>: Rpc {}

/// Declares an [`RpcGroup`]: a unit struct listing its RPCs.
///
/// ```ignore
/// rsfx::rpc::rpc_group!(pub struct Users { GetUser, StreamUsers });
/// ```
///
/// Generated groups end with `unusable { "tag" => "why", ... }` for RPCs Rust cannot make.
#[macro_export]
macro_rules! rpc_group {
    (
        $(#[$meta:meta])* $vis:vis struct $name:ident { $($rpc:ty),* $(,)? }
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
                }
            ),*];
            const UNUSABLE: &'static [(&'static str, &'static str)] = &[$($(($tag, $why)),*)?];
        }

        $(impl $crate::rpc::Member<$name> for $rpc {})*
    };
}
