//! Transports, as the `layerProtocol*` constructors of Effect's `RpcServer` and `RpcClient`.

#[cfg(feature = "http")]
pub(crate) mod http;
pub(crate) mod memory;
pub(crate) mod relay;
pub(crate) mod socket;
