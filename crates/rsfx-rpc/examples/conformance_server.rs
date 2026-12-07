//! The Rust twin of conformance/rpc/server.ts.
//!
//!   cargo run -p rsfx-rpc --features websocket --example conformance_server -- <serialization> [--no-fatal-defects]
//!
//! Serves websockets at /rpc and HTTP at /http on one ephemeral port and the raw socket protocol
//! on another, then prints `{"port":N,"socketPort":M}`.

#[path = "conformance/contract.rs"]
mod contract;
#[path = "conformance/handlers.rs"]
mod handlers;

use rsfx_rpc::http::http::Method;
use rsfx_rpc::http::{HttpRouter, HttpServer};
use rsfx_rpc::socket::SocketServer;
use rsfx_rpc::{RpcSerialization, RpcServerOptions};

#[tokio::main]
async fn main() -> std::io::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let name = args.first().map_or("ndjson", String::as_str);
    let Some(serialization) = RpcSerialization::from_name(name) else {
        eprintln!("unknown serialization {name}; expected json, ndjson, jsonRpc or ndJsonRpc");
        std::process::exit(2);
    };
    let options = RpcServerOptions {
        disable_fatal_defects: args.iter().any(|arg| arg == "--no-fatal-defects"),
        ..RpcServerOptions::default()
    };
    let server = handlers::server(options);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let sockets = SocketServer::bind("127.0.0.1:0").await?;
    let (port, socket_port) = (listener.local_addr()?.port(), sockets.address()?.port());
    println!("{{\"port\":{port},\"socketPort\":{socket_port}}}");
    let socket_server = server.clone();
    tokio::spawn(
        sockets.run(move |socket| {
            rsfx_rpc::serve_socket(socket_server.clone(), socket, serialization)
        }),
    );
    let router = HttpRouter::new()
        .add(Method::GET, "/rpc", server.websocket_handler(serialization))
        .and_then(|router| router.add(Method::POST, "/http", server.http_handler(serialization)))
        .expect("valid routes");
    HttpServer::from_listener(listener).serve(router).await
}
