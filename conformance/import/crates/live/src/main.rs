//! Serves the TypeScript `LiveRpcs` from a `SubscriptionRef`, for live.test.ts. Its Effect twin is
//! there too.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use futures_util::StreamExt;
use rsfx::rpc::http::http::Method;
use rsfx::rpc::http::{HttpRouter, HttpServer};
use rsfx::rpc::{RpcSerialization, RpcServer};
use rsfx::{SubscriptionRef, import};

import!({ LiveRpcs } from "@acme/contracts");

use live_rpcs::*;

/// Counts a `live.todos` stream from when it starts until the server drops it.
struct Watching(Arc<AtomicUsize>);

impl Watching {
    fn start(count: &Arc<AtomicUsize>) -> Self {
        count.fetch_add(1, Ordering::SeqCst);
        Self(Arc::clone(count))
    }
}

impl Drop for Watching {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

fn server() -> RpcServer {
    let todos = SubscriptionRef::new(Vec::<String>::new());
    let watching = Arc::new(AtomicUsize::new(0));
    RpcServer::builder::<LiveRpcs>()
        .handle_stream({
            let (todos, watching) = (todos.clone(), watching.clone());
            move |_: LiveTodos, _| {
                let watched = Watching::start(&watching);
                todos.changes().map(move |list| {
                    let _ = &watched;
                    Ok(list)
                })
            }
        })
        .handle(move |LiveAdd { text }, _| {
            todos.update(|list| list.push(text));
            async { Ok(()) }
        })
        .handle(move |_: LiveWatching, _| {
            let count = watching.load(Ordering::SeqCst) as i64;
            async move { Ok(LiveWatchingSuccess(count)) }
        })
        .build()
        .expect("every RPC has a handler")
}

#[tokio::main]
async fn main() -> std::io::Result<()> {
    let server = server();
    let router = HttpRouter::new()
        .add(
            Method::GET,
            "/rpc",
            server.websocket_handler(RpcSerialization::Json),
        )
        .expect("a valid route");
    tokio::select! {
        served = HttpServer::bind("127.0.0.1:0").await?.serve(router) => served?,
        () = rsfx::shutdown_signal() => {}
    }
    server.shutdown().await;
    Ok(())
}
