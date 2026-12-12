use std::future::Future;
use std::pin::Pin;

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::rpc::RpcContext;

/// Server middleware, as `RpcMiddleware` in Effect: runs before the handler, can read the
/// request's headers, reject it with a typed error, or [`provide`](RpcContext::provide) a value
/// the handler reads with [`RpcContext::get`].
///
/// Its error crosses as the request's failure, so the RPC's `Error` type must include it.
pub trait RpcMiddleware: Send + Sync + 'static {
    type Error: Serialize + Send;

    fn call(
        &self,
        context: &mut RpcContext,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send;
}

/// A middleware's key, as Effect's `RpcMiddleware.Service`: the contract's RPCs list it, and a
/// server [`provide`](crate::rpc::RpcServerBuilder::provide)s one implementation for it, which
/// runs on those RPCs only. `import!` generates one for each imported `RpcMiddleware.Service`.
pub trait MiddlewareKey: 'static {
    const KEY: &'static str;
    type Error: Serialize + DeserializeOwned + Send + 'static;
}

pub(crate) type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

pub(crate) trait ErasedMiddleware: Send + Sync {
    fn call<'a>(&'a self, context: &'a mut RpcContext) -> BoxFuture<'a, Result<(), Value>>;
}

impl<M: RpcMiddleware> ErasedMiddleware for M {
    fn call<'a>(&'a self, context: &'a mut RpcContext) -> BoxFuture<'a, Result<(), Value>> {
        Box::pin(async move {
            RpcMiddleware::call(self, context).await.map_err(|error| {
                serde_json::to_value(error).unwrap_or_else(|error| {
                    Value::String(format!("Failed to encode middleware error: {error}"))
                })
            })
        })
    }
}
