//! @title Serving a group with middleware
//!
//! Implement each middleware of the group with `RpcMiddleware`. It runs before the handler, can
//! reject the call with its typed error, and can `provide` a value the handler reads.
use std::future::ready;

use rsfx::http::http::Method;
use rsfx::http::{HttpRouter, HttpServer};
use rsfx::rpc::{RpcContext, RpcMiddleware, RpcSerialization, RpcServer};

use rsfx::{SubscriptionRef, import};

import!({ AdminRpcs, Unauthorized } from "@acme/contracts/admin");
import!({ Todo, TodoNotFound } from "@acme/contracts/todos");

use admin_rpcs::*;

/// Who `AdminAuth` let in, for handlers to read.
#[derive(Clone)]
struct Admin(String);

/// The Rust side of the contract's `AdminAuth`.
struct AdminAuth {
    token: String,
}

impl RpcMiddleware for AdminAuth {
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
        .middleware(AdminAuth { token })
        .handle({
            let todos = todos.clone();
            move |DeleteTodo { id }, context: RpcContext| {
                // The middleware ran first, so a handler can count on what it provides.
                let Some(Admin(admin)) = context.get::<Admin>() else {
                    unreachable!("AdminAuth provides Admin");
                };
                let removed = todos.update(|list| {
                    let before = list.len();
                    list.retain(|todo| todo.id != id);
                    list.len() < before
                });
                println!("{admin} deleted {id}: {removed}");
                // `DeleteTodoError` holds the RPC's error and the middleware's. Each member has
                // a `From`, so `.into()` and `?` work on the shared types.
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
