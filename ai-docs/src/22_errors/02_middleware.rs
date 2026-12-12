//! @title Serving a group with middleware
//!
//! `import!` of an `RpcMiddleware.Service` gives its key. Implement the middleware with
//! `RpcMiddleware` and register it with `provide::<Key>`; its error must be the key's. It runs
//! before each handler of an RPC that lists the key, can reject the call with that error, and can
//! hand the handler a value through `context.provide`.
use std::future::ready;

use rsfx::http::http::Method;
use rsfx::http::{HttpRouter, HttpServer};
use rsfx::rpc::{RpcContext, RpcMiddleware, RpcSerialization, RpcServer};

use rsfx::{SubscriptionRef, import};

import!({ AdminAuth, AdminRpcs, Unauthorized } from "@acme/contracts/admin");
import!({ Todo, TodoNotFound } from "@acme/contracts/todos");

use admin_rpcs::*;

/// Who `RequireToken` let in, for handlers to read.
#[derive(Clone)]
struct Admin(String);

/// The Rust side of the contract's `AdminAuth`.
struct RequireToken {
    token: String,
}

impl RpcMiddleware for RequireToken {
    type Error = Unauthorized;

    async fn call(&self, context: &mut RpcContext) -> Result<(), Unauthorized> {
        let header = context.headers().get("authorization");
        if header.and_then(|value| value.strip_prefix("Bearer ")) != Some(self.token.as_str()) {
            // The caller's Effect sees its own `Unauthorized`, whichever RPC it called.
            return Err(Unauthorized {
                reason: "a valid admin token".into(),
            });
        }
        context.provide(Admin("root".into()));
        Ok(())
    }
}

fn server(token: String, todos: SubscriptionRef<Vec<Todo>>) -> RpcServer {
    RpcServer::builder::<AdminRpcs>()
        // `build` fails if an RPC lists a middleware nothing provides.
        .provide::<AdminAuth>(RequireToken { token })
        .handle({
            let todos = todos.clone();
            move |DeleteTodo { id }, context: RpcContext| {
                // The middleware ran first, so a handler can count on what it provides.
                let Some(Admin(admin)) = context.get::<Admin>() else {
                    unreachable!("RequireToken provides Admin");
                };
                let removed = todos.update(|list| {
                    let before = list.len();
                    list.retain(|todo| todo.id != id);
                    list.len() < before
                });
                println!("{admin} deleted {id}: {removed}");
                // A handler fails with the RPC's own error. The middleware's errors are its own.
                ready(match removed {
                    true => Ok(()),
                    false => Err(TodoNotFound { id }.into()),
                })
            }
        })
        .handle(move |_: ClearDone, _| {
            let cleared = todos.update(|list| {
                let before = list.len();
                list.retain(|todo| !todo.done);
                before - list.len()
            });
            // `Schema.Number` keeps a newtype, which reads and writes `NaN` as Effect does.
            ready(Ok(ClearDoneSuccess(cleared as f64)))
        })
        .build()
        .expect("every RPC has a handler")
}

#[tokio::main]
async fn main() -> std::io::Result<()> {
    let token = std::env::var("ADMIN_TOKEN").unwrap_or_default();
    let server = server(token, SubscriptionRef::new(Vec::new()));
    // RPC over HTTP, for Effect's `RpcClient.layerProtocolHttp`: one POST per batch of calls.
    let router = HttpRouter::new()
        .add(
            Method::POST,
            "/admin",
            server.http_handler(RpcSerialization::Json),
        )
        .expect("a valid route");
    HttpServer::bind("127.0.0.1:3001")
        .await?
        .serve(router)
        .await
}
