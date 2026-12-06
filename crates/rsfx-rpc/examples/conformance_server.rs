//! The Rust twin of conformance/rpc/server.ts.
//!
//!   cargo run -p rsfx-rpc --features websocket --example conformance_server -- <serialization> [--no-fatal-defects]
//!
//! Serves websockets at /rpc and HTTP at /http on an ephemeral port, then prints `{"port":N}`.

#[path = "conformance/contract.rs"]
mod contract;
#[path = "conformance/handlers.rs"]
mod handlers;

use rsfx_rpc::{Routes, RpcServerOptions, Serialization};

#[tokio::main]
async fn main() -> std::io::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let name = args.first().map_or("ndjson", String::as_str);
    let Some(serialization) = Serialization::from_name(name) else {
        eprintln!("unknown serialization {name}; expected json, ndjson, jsonRpc or ndJsonRpc");
        std::process::exit(2);
    };
    let options = RpcServerOptions {
        disable_fatal_defects: args.iter().any(|arg| arg == "--no-fatal-defects"),
        ..RpcServerOptions::default()
    };
    let server = handlers::server(options);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    println!("{{\"port\":{}}}", listener.local_addr()?.port());
    let routes = Routes::new()
        .websocket("/rpc", server.clone(), serialization)
        .http("/http", server, serialization);
    rsfx_rpc::serve(listener, routes).await
}
