use std::future::Future;
use std::pin::Pin;

use serde::Serialize;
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
