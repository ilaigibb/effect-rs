//! @title Calling an Effect RPC server from Rust
//!
//! `RpcClient` calls any Effect RPC server, written in TypeScript or Rust. Wrap it in a struct
//! that speaks your domain, the way an Effect service wraps its `RpcClient`.
use futures_util::StreamExt;
use rsfx::import;
use rsfx::rpc::{CallOptions, RpcClient, RpcError, RpcSerialization};

import!({ Todo, TodoNotFound, TodoRpcs } from "@acme/contracts/todos");

use todo_rpcs::*;

/// The TypeScript todo service, as Rust code sees it. Cheap to clone: clones share one connection.
#[derive(Clone)]
struct TodoService {
    client: RpcClient<TodoRpcs>,
}

impl TodoService {
    async fn connect(url: &str) -> Result<Self, rsfx::rpc::RpcClientError> {
        // Reconnects with Effect's default retry policy if the socket drops.
        let client = RpcClient::websocket(url, RpcSerialization::Json).await?;
        Ok(Self { client })
    }

    /// `None` when there is no such todo. The other errors are not the caller's to handle.
    async fn find(&self, id: &str) -> Result<Option<Todo>, RpcError<TodoNotFound>> {
        match self.client.call(GetTodo { id: id.into() }).await {
            Ok(todo) => Ok(Some(todo)),
            // The RPC's typed error, decoded into the imported type.
            Err(RpcError::Failure(TodoNotFound { .. })) => Ok(None),
            // `Defect`, `Interrupted` or `Client`: the server died, the call was interrupted,
            // or the transport failed.
            Err(other) => Err(other),
        }
    }

    async fn add(&self, title: &str, request_id: &str) -> Result<Todo, Box<dyn std::error::Error>> {
        // Headers reach the server's middleware, as `RpcClient`'s `withHeaders` sends them.
        let options = CallOptions::default().header("x-request-id", request_id);
        let title = title.into();
        Ok(self.client.call_with(AddTodo { title }, options).await?)
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let todos = TodoService::connect("ws://127.0.0.1:3000/rpc").await?;
    let added = todos.add("Ship it", "first").await?;
    println!("found again: {:?}", todos.find(&added.id).await?);

    // A stream RPC returns a `Stream`. Dropping it interrupts the stream on the server.
    let mut lists = todos.client.stream(WatchTodos).take(3);
    while let Some(list) = lists.next().await {
        println!("{} todos", list?.len());
    }
    Ok(())
}
