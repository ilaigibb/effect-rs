//! Transports, as the `layerProtocol*` constructors of Effect's `RpcServer` and `RpcClient`.

#[cfg(feature = "http")]
pub(crate) mod http;
pub(crate) mod memory;
#[cfg(feature = "http")]
pub mod router;
#[cfg(feature = "websocket")]
pub(crate) mod socket;
