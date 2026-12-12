//! @title One RPC server on every transport
//!
//! An `RpcServer` serves any number of transports at once: a websocket and RPC over HTTP on one
//! `HttpRouter`, next to plain HTTP routes, and raw TCP (or QUIC) streams with `serve_socket`.
use std::future::ready;

use futures_util::StreamExt;
use rsfx::http::http::{Method, Request, Response};
use rsfx::http::{Body, HttpRouter, HttpServer};
use rsfx::rpc::{Failure, RpcClient, RpcSerialization, RpcServer, serve_socket};
use rsfx::socket::Socket;
use rsfx::{SubscriptionRef, import};
use tokio::net::{TcpListener, TcpStream};

import!({ Todo, TodoNotFound, TodoRpcs } from "@acme/contracts/todos");

use todo_rpcs::*;

fn server(todos: SubscriptionRef<Vec<Todo>>) -> RpcServer {
    let find = |todos: &SubscriptionRef<Vec<Todo>>, id: String| {
        let found = todos.get().into_iter().find(|todo| todo.id == id);
        found.ok_or(TodoNotFound { id })
    };
    RpcServer::builder::<TodoRpcs>()
        .handle({
            let todos = todos.clone();
            move |GetTodo { id }, _| ready(find(&todos, id).map_err(Failure::Fail))
        })
        .handle({
            let todos = todos.clone();
            move |AddTodo { title }, _| {
                let todo = Todo {
                    id: title.clone(),
                    title,
                    done: false,
                };
                todos.update(|list| list.push(todo.clone()));
                ready(Ok(todo))
            }
        })
        .handle({
            let todos = todos.clone();
            move |CompleteTodo { id }, _| {
                ready(find(&todos, id).map_err(|error| Failure::Fail(error.into())))
            }
        })
        .handle_stream(move |_: WatchTodos, _| todos.changes().map(Ok))
        .build()
        .expect("every RPC has a handler")
}

/// A plain route: any `Fn(Request<Body>) -> impl Future<Output = Response<Body>>` is a handler.
async fn health(_: Request<Body>) -> Response<Body> {
    Response::new(Body::full("ok"))
}

/// Accepts TCP connections and serves RPC on each, as Effect's `layerProtocolSocketServer`.
/// A byte stream has no message boundaries, so it needs a framed serialization such as NDJSON.
async fn serve_tcp(server: RpcServer, listener: TcpListener) -> std::io::Result<()> {
    loop {
        let (stream, _) = listener.accept().await?;
        let socket = Socket::from_stream(stream);
        tokio::spawn(serve_socket(
            server.clone(),
            socket,
            RpcSerialization::Ndjson,
        ));
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let server = server(SubscriptionRef::new(Vec::new()));
    // Paths use Effect's router syntax, such as `/todos/:id`.
    let router = HttpRouter::new()
        .add(Method::GET, "/health", health)?
        .add(
            Method::GET,
            "/rpc",
            server.websocket_handler(RpcSerialization::Json),
        )?
        // Effect's `RpcClient.layerProtocolHttp` posts here.
        .add(
            Method::POST,
            "/rpc",
            server.http_handler(RpcSerialization::Json),
        )?;
    let http = HttpServer::bind("127.0.0.1:0").await?;
    let http_address = http.local_addr()?;
    let tcp = TcpListener::bind("127.0.0.1:0").await?;
    let tcp_address = tcp.local_addr()?;
    tokio::spawn(http.serve(router));
    tokio::spawn(serve_tcp(server.clone(), tcp));

    // The same calls from Rust, over each transport.
    let over_http: RpcClient<TodoRpcs> = RpcClient::http(
        &format!("http://{http_address}/rpc"),
        RpcSerialization::Json,
    )?;
    let over_tcp: RpcClient<TodoRpcs> = RpcClient::socket(
        Socket::from_stream(TcpStream::connect(tcp_address).await?),
        RpcSerialization::Ndjson,
    );
    let added = over_http
        .call(AddTodo {
            title: "Ship it".into(),
        })
        .await?;
    let found = over_tcp.call(GetTodo { id: added.id }).await?;
    println!("{} over TCP", found.title);
    server.shutdown().await;
    Ok(())
}
