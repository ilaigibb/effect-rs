//! @title Streams, cancel and cleanup
//!
//! A stream handler returns any `Stream` of results. When the Effect caller interrupts, rsfx
//! drops the handler's future or stream, so `Drop` runs where Effect would run a finalizer.
use std::future::ready;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use futures_util::StreamExt;
use rsfx::http::http::Method;
use rsfx::http::{HttpRouter, HttpServer};
use rsfx::rpc::{RpcSerialization, RpcServer};
use rsfx::{SubscriptionRef, clock, ensuring, import};

import!({ Todo, TodoNotFound, TodoRpcs } from "@acme/contracts/todos");

use todo_rpcs::*;

/// How many callers watch the list. A watcher counts until its stream is dropped.
#[derive(Clone, Default)]
struct Watchers(Arc<AtomicUsize>);

struct Watching(Arc<AtomicUsize>);

impl Watchers {
    fn enter(&self) -> Watching {
        self.0.fetch_add(1, Ordering::Relaxed);
        Watching(Arc::clone(&self.0))
    }
}

// Runs when the caller interrupts the stream, or the connection closes.
impl Drop for Watching {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

async fn save(todos: &SubscriptionRef<Vec<Todo>>, todo: Todo) -> Todo {
    // `rsfx::clock`, not `tokio::time`, so a test's `TestClock` drives it.
    clock::sleep(Duration::from_millis(50)).await;
    todos.update(|list| list.push(todo.clone()));
    todo
}

fn server(todos: SubscriptionRef<Vec<Todo>>, watchers: Watchers) -> RpcServer {
    RpcServer::builder::<TodoRpcs>()
        .handle_stream({
            let todos = todos.clone();
            move |_: WatchTodos, _| {
                let watching = watchers.enter();
                // The stream owns `watching`, so dropping the stream drops it.
                todos.changes().map(move |list| {
                    let _ = &watching;
                    Ok(list)
                })
            }
        })
        .handle({
            let todos = todos.clone();
            move |AddTodo { title }, _| {
                let todos = todos.clone();
                let todo = Todo {
                    id: title.clone(),
                    title,
                    done: false,
                };
                // Async cleanup that the interrupt waits for, as `Effect.ensuring`. `Drop`
                // cannot await, so use this when the cleanup does I/O.
                let saved = async move { Ok(save(&todos, todo).await) };
                ensuring(saved, async {
                    println!("AddTodo finished or was interrupted")
                })
            }
        })
        .handle({
            let todos = todos.clone();
            move |GetTodo { id }, _| {
                let found = todos.get().into_iter().find(|todo| todo.id == id);
                ready(found.ok_or(TodoNotFound { id }.into()))
            }
        })
        .handle(move |CompleteTodo { id }, _| {
            let found = todos.get().into_iter().find(|todo| todo.id == id);
            ready(found.ok_or(CompleteTodoError::from(TodoNotFound { id }).into()))
        })
        .build()
        .expect("every RPC has a handler")
}

#[tokio::main]
async fn main() -> std::io::Result<()> {
    let server = server(SubscriptionRef::new(Vec::new()), Watchers::default());
    let router = HttpRouter::new()
        .add(
            Method::GET,
            "/rpc",
            server.websocket_handler(RpcSerialization::Json),
        )
        .expect("a valid route");
    // A test passes `PORT=0` for a free port, and `RustProgram` reads which one it got.
    let port = std::env::var("PORT").unwrap_or_else(|_| "3000".into());
    tokio::select! {
        served = HttpServer::bind(("127.0.0.1", port.parse().unwrap_or(3000))).await?.serve(router) => served?,
        () = rsfx::shutdown_signal() => {}
    }
    // Drops every open stream, so each `Watching` runs its `Drop`.
    server.shutdown().await;
    Ok(())
}
