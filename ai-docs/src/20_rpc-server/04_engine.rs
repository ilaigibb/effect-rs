//! @title Serving a shared RPC once, from every host
//!
//! A merged group holds the RPCs of the group it merges as the same Rust types, so the engine
//! writes each handler once, for `EngineRpcs`, and each host includes them in its own server.
use std::future::ready;

use rsfx::rpc::{RpcClient, RpcContext, RpcError, RpcMiddleware, RpcServer};
use rsfx::{SubscriptionRef, import};

import!({ DesktopRpcs, DesktopSession, ServerAuth, ServerRpcs, SessionExpired } from "@acme/contracts/hosts");
import!({ Unauthorized } from "@acme/contracts/admin");
import!({ Todo } from "@acme/contracts/todos");

/// The engine knows nothing of the hosts or their middleware.
mod engine {
    use std::future::ready;

    use rsfx::rpc::RpcServerBuilder;
    use rsfx::{SubscriptionRef, import};

    import!({ EngineRpcs } from "@acme/contracts/hosts");
    import!({ Todo, TodoNotFound } from "@acme/contracts/todos");

    use engine_rpcs::ArchiveTodo;

    /// Every handler of `EngineRpcs`. A host passes it to `include`.
    pub fn serve(
        builder: RpcServerBuilder<EngineRpcs>,
        todos: SubscriptionRef<Vec<Todo>>,
    ) -> RpcServerBuilder<EngineRpcs> {
        builder.handle(move |ArchiveTodo { id }, _| {
            let archived = todos.update(|list| {
                let at = list.iter().position(|todo| todo.id == id)?;
                Some(list.remove(at))
            });
            // The handler fails with the RPC's own error, whichever host serves it.
            ready(archived.ok_or(TodoNotFound { id }.into()))
        })
    }
}

struct RequireSignIn;

impl RpcMiddleware for RequireSignIn {
    type Error = Unauthorized;

    async fn call(&self, context: &mut RpcContext) -> Result<(), Unauthorized> {
        match context.headers().get("authorization") {
            Some(_) => Ok(()),
            None => Err(Unauthorized {
                reason: "sign in".into(),
            }),
        }
    }
}

struct AcceptSession;

impl RpcMiddleware for AcceptSession {
    type Error = SessionExpired;

    async fn call(&self, _: &mut RpcContext) -> Result<(), SessionExpired> {
        Ok(())
    }
}

fn server(todos: SubscriptionRef<Vec<Todo>>) -> RpcServer {
    RpcServer::builder::<ServerRpcs>()
        .provide::<ServerAuth>(RequireSignIn)
        // `ServerRpcs` includes `EngineRpcs`, so the engine's handlers serve it.
        .include(|builder| engine::serve(builder, todos))
        .handle(|_: server_rpcs::ServerStatus, _| ready(Ok("up".to_string())))
        .build()
        .expect("every RPC has a handler")
}

fn desktop(todos: SubscriptionRef<Vec<Todo>>) -> RpcServer {
    RpcServer::builder::<DesktopRpcs>()
        .provide::<DesktopSession>(AcceptSession)
        .include(|builder| engine::serve(builder, todos))
        .handle(|_: desktop_rpcs::OpenWindow, _| ready(Ok(())))
        .build()
        .expect("every RPC has a handler")
}

use server_rpcs::{ArchiveTodo, ArchiveTodoFailure};

/// `None` when there is no such todo. A caller gets the middleware errors of the group it calls
/// through: `server_rpcs::ArchiveTodoFailure` holds `Unauthorized`, and the one in
/// `desktop_rpcs` holds `SessionExpired`.
async fn archive(
    client: &RpcClient<ServerRpcs>,
    id: &str,
) -> Result<Option<Todo>, RpcError<ArchiveTodoFailure>> {
    match client.call(ArchiveTodo { id: id.into() }).await {
        Ok(todo) => Ok(Some(todo)),
        Err(RpcError::Failure(ArchiveTodoFailure::TodoNotFound(_))) => Ok(None),
        Err(other) => Err(other),
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let todos = SubscriptionRef::new(Vec::new());
    let (server, _desktop) = (server(todos.clone()), desktop(todos));
    // No `authorization` header, so `RequireSignIn` answers with `Unauthorized`.
    let client = RpcClient::<ServerRpcs>::memory(&server);
    println!("{:?}", archive(&client, "1").await);
    Ok(())
}
