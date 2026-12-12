//! @title Serving an RPC group over a websocket
//!
//! Keep the logic in a plain struct, as an Effect app keeps it in a service, and route each RPC
//! to it with `RpcServer::builder`. `build` fails if an RPC has no handler.
use std::future::ready;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use futures_util::{Stream, StreamExt};
use rsfx::http::http::Method;
use rsfx::http::{HttpRouter, HttpServer};
use rsfx::rpc::{Failure, RpcSerialization, RpcServer};
use rsfx::{SubscriptionRef, import};

import!({ Todo, TodoNotFound, TodoRpcs } from "@acme/contracts/todos");

use todo_rpcs::*;

/// The todo list. Cheap to clone, so each handler holds its own handle.
#[derive(Clone)]
struct Todos {
    list: SubscriptionRef<Vec<Todo>>,
    next_id: Arc<AtomicU64>,
}

impl Todos {
    fn new() -> Self {
        Self {
            list: SubscriptionRef::new(Vec::new()),
            next_id: Arc::new(AtomicU64::new(1)),
        }
    }

    fn get(&self, id: String) -> Result<Todo, TodoNotFound> {
        let found = self.list.get().into_iter().find(|todo| todo.id == id);
        found.ok_or(TodoNotFound { id })
    }

    fn add(&self, title: String) -> Todo {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed).to_string();
        let todo = Todo {
            id,
            title,
            done: false,
        };
        self.list.update(|list| list.push(todo.clone()));
        todo
    }

    // The RPC's error is a union, so its type is the generated enum. `?` converts each member.
    fn complete(&self, id: String) -> Result<Todo, CompleteTodoError> {
        self.list.update(|list| {
            let todo = list.iter_mut().find(|todo| todo.id == id);
            let todo = todo.ok_or(TodoNotFound { id: id.clone() })?;
            todo.done = true;
            Ok(todo.clone())
        })
    }

    /// The list now, then the list after every change.
    fn watch(&self) -> impl Stream<Item = Vec<Todo>> + use<> {
        self.list.changes()
    }
}

/// One handler per RPC. A handler takes the payload and an `RpcContext`, and returns a future of
/// the success or a `Failure`: the RPC's typed error, which `?` converts, or a defect
/// (`Failure::die`). A typed error reaches the Effect caller as its own class.
fn server(todos: Todos) -> RpcServer {
    RpcServer::builder::<TodoRpcs>()
        .handle({
            let todos = todos.clone();
            move |GetTodo { id }, _| ready(todos.get(id).map_err(Failure::Fail))
        })
        .handle({
            let todos = todos.clone();
            move |AddTodo { title }, _| ready(Ok(todos.add(title)))
        })
        .handle({
            let todos = todos.clone();
            move |CompleteTodo { id }, _| ready(todos.complete(id).map_err(Failure::Fail))
        })
        .handle_stream(move |_: WatchTodos, _| todos.watch().map(Ok))
        .build()
        .expect("every RPC has a handler")
}

#[tokio::main]
async fn main() -> std::io::Result<()> {
    let server = server(Todos::new());
    // Effect's `RpcClient.layerProtocolSocket` with `Socket.layerWebSocket` connects here.
    let router = HttpRouter::new()
        .add(
            Method::GET,
            "/rpc",
            server.websocket_handler(RpcSerialization::Json),
        )
        .expect("a valid route");
    tokio::select! {
        served = HttpServer::bind("127.0.0.1:3000").await?.serve(router) => served?,
        () = rsfx::shutdown_signal() => {}
    }
    // Waits for running handlers to finish, as Effect's server does when its scope closes.
    server.shutdown().await;
    Ok(())
}
