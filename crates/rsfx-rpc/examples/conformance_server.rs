//! The Rust twin of conformance/rpc/server.ts.
//!
//!   cargo run -p rsfx-rpc --features websocket --example conformance_server -- <serialization> [--no-fatal-defects]
//!
//! Serves websockets at /rpc and HTTP at /http on one ephemeral port and the raw socket protocol
//! on another, then prints `{"port":N,"socketPort":M}`.
//!
//! `/relay` relays a websocket client to the same server over an in-process byte stream, as a
//! proxy would: it drops `x-secret` and sets `x-user` on every request.

#[path = "conformance/contract.rs"]
mod contract;
#[path = "conformance/handlers.rs"]
mod handlers;

use rsfx_rpc::http::http::{Method, Request, StatusCode};
use rsfx_rpc::http::{Body, HttpRouter, HttpServer, WebSocketUpgrade, empty_response};
use rsfx_rpc::socket::{Socket, SocketServer};
use rsfx_rpc::{RpcSerialization, RpcServer, RpcServerOptions};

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
        .and_then(|router| router.add(Method::GET, "/relay", relayed(server, serialization)))
        .expect("valid routes");
    HttpServer::from_listener(listener).serve(router).await
}

fn relayed(
    server: RpcServer,
    serialization: RpcSerialization,
) -> impl Fn(Request<Body>) -> std::future::Ready<rsfx_rpc::http::http::Response<Body>> + Clone {
    move |mut request: Request<Body>| {
        let Some(upgrade) = WebSocketUpgrade::from_request(&mut request) else {
            return std::future::ready(empty_response(StatusCode::BAD_REQUEST));
        };
        let server = server.clone();
        std::future::ready(upgrade.accept(move |client| async move {
            let (near, far) = tokio::io::duplex(64 * 1024);
            tokio::spawn(rsfx_rpc::serve_socket(
                server,
                Socket::from_stream(far),
                RpcSerialization::Ndjson,
            ));
            rsfx_rpc::relay(
                client,
                serialization,
                Socket::from_stream(near),
                RpcSerialization::Ndjson,
                |headers| {
                    headers.remove("x-secret");
                    headers.set("x-user", "relayed");
                },
            )
            .await;
        }))
    }
}
