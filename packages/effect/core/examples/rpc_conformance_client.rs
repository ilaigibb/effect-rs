//! The Rust client that conformance/rpc/reconnect.test.ts drives beside Effect's.
//!
//!   cargo run -p rsfx-core --features rpc,websocket --example rpc_conformance_client -- <serialization> <url>
//!
//! Prints `{"ready":true}` once connected, then reads one command per stdin line,
//! `{"id":N,"op":"echo"|"wait"|"stream",...}`. A stream prints `{"id":N,"chunk":V}` for its first
//! value; every command prints `{"id":N,"result":R}` when it ends, where `R` is `{"ok":V}` or
//! `{"error":"closed"|"open"|...}`.

extern crate rsfx_core as rsfx;

#[path = "rpc_conformance/contract.rs"]
mod contract;

use contract::*;
use futures_util::StreamExt;
use rsfx::rpc::{RpcClient, RpcClientError, RpcError, RpcSerialization};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, BufReader};

fn outcome<A: serde::Serialize, E: std::fmt::Debug>(result: Result<A, RpcError<E>>) -> Value {
    match result {
        Ok(value) => json!({ "ok": value }),
        Err(RpcError::Client(RpcClientError::Closed)) => json!({ "error": "closed" }),
        Err(RpcError::Client(RpcClientError::Connect { .. })) => json!({ "error": "open" }),
        Err(error) => json!({ "error": error.to_string() }),
    }
}

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let serialization = RpcSerialization::from_name(&args[0]).expect("a serialization name");
    let client = RpcClient::<Conformance>::websocket(&args[1], serialization)
        .await
        .expect("the first connection opens");
    println!("{}", json!({ "ready": true }));
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        let command: Value = serde_json::from_str(&line).expect("a JSON command");
        let id = command["id"].clone();
        let text = |field: &str| command[field].as_str().unwrap_or_default().to_owned();
        let client = client.clone();
        let done = move |result: Value| println!("{}", json!({ "id": id, "result": result }));
        match command["op"].as_str() {
            Some("echo") => {
                let message = text("message");
                tokio::spawn(async move { done(outcome(client.call(Echo { message }).await)) });
            }
            Some("wait") => {
                let key = text("key");
                tokio::spawn(async move { done(outcome(client.call(Wait { key }).await)) });
            }
            Some("stream") => {
                let (key, id) = (text("key"), command["id"].clone());
                tokio::spawn(async move {
                    let mut stream = client.stream(StreamNever { key });
                    if let Some(Ok(first)) = stream.next().await {
                        println!("{}", json!({ "id": id, "chunk": first }));
                    }
                    let end = stream.next().await.map_or(Ok(()), |next| next.map(drop));
                    done(outcome(end));
                });
            }
            op => panic!("unknown op {op:?}"),
        }
    }
}
