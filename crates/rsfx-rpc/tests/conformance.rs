//! The Rust RpcClient against the real Effect RpcServer (conformance/rpc/server.ts, run with node)
//! and against the Rust conformance server, with the same assertions for both.

#[path = "../examples/conformance/contract.rs"]
mod contract;
#[path = "../examples/conformance/handlers.rs"]
mod handlers;

use std::path::Path;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use contract::*;
use futures_util::StreamExt;
use rsfx_rpc::http::http::Method;
use rsfx_rpc::http::{HttpRouter, HttpServer};
use rsfx_rpc::socket::{Socket, SocketServer};
use rsfx_rpc::{
    CallOptions, Defect, PingOptions, RpcClient, RpcClientError, RpcError, RpcSerialization,
    RpcServerOptions,
};
use serde_json::json;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
use tokio::process::{Child, Command};

const SERIALIZATIONS: [RpcSerialization; 4] = [
    RpcSerialization::Json,
    RpcSerialization::Ndjson,
    RpcSerialization::JsonRpc,
    RpcSerialization::NdJsonRpc,
];

/// A conformance server on an ephemeral port, stopped on drop.
struct Server {
    port: u16,
    socket_port: u16,
    _child: Option<Child>,
}

async fn effect_server(serialization: RpcSerialization) -> Server {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut child = Command::new("node")
        .arg(root.join("conformance/rpc/server.ts"))
        .arg(serialization.name())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .expect("node runs the Effect conformance server; install Node and `pnpm install`");
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let line = lines
        .next_line()
        .await
        .unwrap()
        .expect("the Effect server prints its port");
    let ports: serde_json::Value = serde_json::from_str(&line).unwrap();
    Server {
        port: ports["port"].as_u64().unwrap() as u16,
        socket_port: ports["socketPort"].as_u64().unwrap() as u16,
        _child: Some(child),
    }
}

async fn rust_server(serialization: RpcSerialization) -> Server {
    let server = handlers::server(RpcServerOptions::default());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let sockets = SocketServer::bind("127.0.0.1:0").await.unwrap();
    let socket_port = sockets.address().unwrap().port();
    let socket_server = server.clone();
    tokio::spawn(
        sockets.run(move |socket| {
            rsfx_rpc::serve_socket(socket_server.clone(), socket, serialization)
        }),
    );
    let router = HttpRouter::new()
        .add(Method::GET, "/rpc", server.websocket_handler(serialization))
        .and_then(|router| router.add(Method::POST, "/http", server.http_handler(serialization)))
        .unwrap();
    tokio::spawn(HttpServer::from_listener(listener).serve(router));
    Server {
        port,
        socket_port,
        _child: None,
    }
}

async fn websocket(server: &Server, serialization: RpcSerialization) -> RpcClient<Conformance> {
    RpcClient::websocket(
        &format!("ws://127.0.0.1:{}/rpc", server.port),
        serialization,
    )
    .await
    .unwrap()
}

fn http(server: &Server, serialization: RpcSerialization) -> RpcClient<Conformance> {
    RpcClient::http(
        &format!("http://127.0.0.1:{}/http", server.port),
        serialization,
    )
    .unwrap()
}

/// A raw TCP socket, as Effect's `RpcClient.layerProtocolSocket` over `NodeSocket.layerNet`.
async fn socket(server: &Server, serialization: RpcSerialization) -> RpcClient<Conformance> {
    let stream = tokio::net::TcpStream::connect(("127.0.0.1", server.socket_port))
        .await
        .unwrap();
    RpcClient::socket(Socket::from_stream(stream), serialization)
}

/// TCP keeps no message boundaries, so the raw socket needs a framed serialization.
const FRAMED: [RpcSerialization; 2] = [RpcSerialization::Ndjson, RpcSerialization::NdJsonRpc];

fn as_ann() -> rsfx_rpc::Headers {
    let mut headers = rsfx_rpc::Headers::default();
    headers.set("x-user", "ann");
    headers
}

/// Headers sent with the upgrade or the POST reach every request, as Effect prepends them.
async fn check_connection_headers(server: &Server, serialization: RpcSerialization) {
    let url = format!("ws://127.0.0.1:{}/rpc", server.port);
    let client: RpcClient<Conformance> =
        RpcClient::websocket_with_headers(&url, serialization, &as_ann())
            .await
            .unwrap();
    assert_eq!(client.call(WhoAmI).await, Ok("ann".into()));
    let url = format!("http://127.0.0.1:{}/http", server.port);
    let client: RpcClient<Conformance> =
        RpcClient::http_with_headers(&url, serialization, as_ann()).unwrap();
    assert_eq!(client.call(WhoAmI).await, Ok("ann".into()));
}

static RUN: AtomicU64 = AtomicU64::new(0);

/// Gate and log keys unique to this call, so runs never share server state.
fn key(name: &str) -> String {
    format!("rust-client-{name}-{}", RUN.fetch_add(1, Ordering::Relaxed))
}

/// Everything a client sees, over any transport.
async fn check_calls(client: &RpcClient<Conformance>) {
    let reply = client
        .call(Echo {
            message: "hi".into(),
        })
        .await
        .unwrap();
    assert_eq!(reply.message, "hi");
    assert_eq!(
        client.call(Add { a: 0.1, b: 0.2 }).await,
        Ok(0.30000000000000004)
    );
    assert_eq!(client.call(Void).await, Ok(()));
    assert_eq!(
        client
            .call(Fail {
                message: "bad".into()
            })
            .await,
        Err(RpcError::Failure(TestError {
            message: "bad".into()
        }))
    );
    assert_eq!(
        client.call(Die).await,
        Err(RpcError::Defect(Defect(json!("boom"))))
    );
    assert_eq!(
        client.call(Crash).await,
        Err(RpcError::Defect(Defect::error(
            "Error",
            "secret crash detail"
        )))
    );

    let headers = client
        .call_with(Headers, CallOptions::default().header("X-A", "1"))
        .await
        .unwrap();
    assert!(headers.contains(&("x-a".into(), "1".into())), "{headers:?}");
    let as_ann = CallOptions::default().header("x-user", "ann");
    assert_eq!(client.call_with(WhoAmI, as_ann).await, Ok("ann".into()));
    assert_eq!(
        client.call(WhoAmI).await,
        Err(RpcError::Failure(Unauthorized {}))
    );
}

async fn check_streams(client: &RpcClient<Conformance>) {
    let count: Vec<_> = client.stream(StreamCount { count: 3 }).collect().await;
    assert_eq!(count, vec![Ok(0), Ok(1), Ok(2)]);
    let each: Vec<_> = client.stream(StreamEach { count: 40 }).collect().await;
    assert_eq!(each, (0..40).map(Ok).collect::<Vec<_>>());
    let empty: Vec<_> = client.stream(StreamEmpty).collect().await;
    assert_eq!(empty, vec![]);
    let failed: Vec<_> = client.stream(StreamFail { count: 2 }).collect().await;
    let failure = RpcError::Failure(TestError {
        message: "stream failed".into(),
    });
    assert_eq!(failed, vec![Ok(0), Ok(1), Err(failure)]);
}

async fn check_span(client: &RpcClient<Conformance>, propagates: bool) {
    let parent = rsfx::tracer::Span::root();
    let options = CallOptions::default().parent(parent.clone());
    let span = client.call_with(Span, options).await.unwrap();
    assert_eq!(span.trace_id == parent.trace_id, propagates, "{span:?}");
    assert_eq!(span.parent_span_id.is_some(), propagates, "{span:?}");
}

/// Dropping a call interrupts it on the server, whose finalizer still runs.
async fn check_interrupt(client: &RpcClient<Conformance>) {
    let key = key("interrupt");
    let call = tokio::spawn({
        let client = client.clone();
        let key = key.clone();
        async move { client.call(SlowEnsuring { key }).await }
    });
    let started = format!("{key}:started");
    client.call(Wait { key: started }).await.unwrap();
    call.abort();
    let release = format!("{key}:release");
    client.call(Release { key: release }).await.unwrap();
    // The interrupt is fire and forget, as in Effect, so wait for the finalizer's log entry.
    for _ in 0..1000 {
        let log = client.call(GetLog { key: key.clone() }).await.unwrap();
        if !log.is_empty() {
            assert_eq!(log, vec!["finalized".to_owned()]);
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("the finalizer never ran");
}

mod mistyped {
    use rsfx_rpc::{rpc, rpc_group};
    use serde::{Deserialize, Serialize};

    /// `StreamNever` expecting values its server never sends.
    #[rpc(tag = "StreamNever", stream, success = String)]
    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct StreamNever {
        pub key: String,
    }

    rpc_group!(pub struct Mistyped { StreamNever });
}

/// A chunk the client cannot decode ends its stream with a defect and interrupts the request,
/// as in Effect's client, so the server's finalizer runs while the stream is still held.
async fn check_undecodable_chunk(server: &Server, serialization: RpcSerialization) {
    let url = format!("ws://127.0.0.1:{}/rpc", server.port);
    let client = websocket(server, serialization).await;
    let mistyped = RpcClient::<mistyped::Mistyped>::websocket(&url, serialization)
        .await
        .unwrap();
    let key = key("undecodable");
    let mut stream = mistyped.stream(mistyped::StreamNever { key: key.clone() });
    let wait = Duration::from_secs(5);
    let first = tokio::time::timeout(wait, stream.next()).await.unwrap();
    assert!(matches!(first, Some(Err(RpcError::Defect(_)))), "{first:?}");
    let ended = tokio::time::timeout(wait, stream.next()).await;
    assert!(matches!(ended, Ok(None)), "{ended:?}");
    for _ in 0..1000 {
        let log = client.call(GetLog { key: key.clone() }).await.unwrap();
        if log.contains(&"finalized".to_owned()) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("the server never saw an interrupt");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_undecodable_chunk_ends_the_stream() {
    let serialization = RpcSerialization::Ndjson;
    check_undecodable_chunk(&effect_server(serialization).await, serialization).await;
    check_undecodable_chunk(&rust_server(serialization).await, serialization).await;
}

const FAST_PINGS: PingOptions = PingOptions {
    interval: Duration::from_millis(25),
    timeout: Some(Duration::from_millis(250)),
};

/// Only the server's Pongs cross a silent stream, and they keep the client open.
async fn check_pings(server: &Server, serialization: RpcSerialization) {
    let url = format!("ws://127.0.0.1:{}/rpc", server.port);
    let socket = Socket::connect_websocket(&url, []).await.unwrap();
    let client = RpcClient::<Conformance>::socket_with_ping(socket, serialization, FAST_PINGS);
    let mut silent = client.stream(StreamNever { key: key("pings") });
    assert_eq!(silent.next().await, Some(Ok(0)));
    let waited = tokio::time::timeout(Duration::from_secs(1), silent.next()).await;
    assert!(waited.is_err(), "{serialization:?}: {waited:?}");
    let reply = client.call(Echo {
        message: "still here".into(),
    });
    let expected = EchoReply {
        message: "still here".into(),
    };
    assert_eq!(reply.await, Ok(expected));
}

#[tokio::test(flavor = "multi_thread")]
async fn effect_server_answers_pings() {
    for serialization in SERIALIZATIONS {
        check_pings(&effect_server(serialization).await, serialization).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn rust_server_answers_pings() {
    for serialization in SERIALIZATIONS {
        check_pings(&rust_server(serialization).await, serialization).await;
    }
}

/// A server that never answers fails the calls on the ping after the timeout, and the client
/// closes the socket.
#[tokio::test(flavor = "multi_thread")]
async fn a_silent_server_closes_the_client() {
    let (near, mut far) = tokio::io::duplex(64 * 1024);
    let socket = Socket::from_stream(near);
    let ping = PingOptions {
        interval: Duration::from_millis(25),
        timeout: None,
    };
    let client = RpcClient::<Conformance>::socket_with_ping(socket, RpcSerialization::Ndjson, ping);
    let reply = client.call(Echo {
        message: "anyone?".into(),
    });
    assert_eq!(reply.await, Err(RpcError::Client(RpcClientError::Closed)));
    let mut sent = String::new();
    far.read_to_string(&mut sent).await.unwrap();
    let lines: Vec<_> = sent.lines().collect();
    assert!(lines[0].contains(r#""tag":"Echo""#), "{sent}");
    assert!(lines.len() > 1, "{sent}");
    assert!(
        lines[1..].iter().all(|line| *line == r#"{"_tag":"Ping"}"#),
        "{sent}"
    );
    let closed = client.call(Add { a: 1.0, b: 2.0 }).await;
    assert_eq!(closed, Err(RpcError::Client(RpcClientError::Closed)));
}

#[tokio::test(flavor = "multi_thread")]
async fn effect_server_over_websocket() {
    for serialization in SERIALIZATIONS {
        let server = effect_server(serialization).await;
        let client = websocket(&server, serialization).await;
        check_calls(&client).await;
        check_streams(&client).await;
        check_span(&client, true).await;
        check_interrupt(&client).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn effect_server_over_http() {
    for serialization in SERIALIZATIONS {
        let server = effect_server(serialization).await;
        let client = http(&server, serialization);
        check_calls(&client).await;
        check_streams(&client).await;
        check_span(&client, false).await;
        check_connection_headers(&server, serialization).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn rust_server_over_websocket() {
    for serialization in SERIALIZATIONS {
        let server = rust_server(serialization).await;
        let client = websocket(&server, serialization).await;
        check_calls(&client).await;
        check_streams(&client).await;
        check_span(&client, true).await;
        check_interrupt(&client).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn rust_server_over_http() {
    for serialization in SERIALIZATIONS {
        let server = rust_server(serialization).await;
        let client = http(&server, serialization);
        check_calls(&client).await;
        check_streams(&client).await;
        check_span(&client, false).await;
        check_connection_headers(&server, serialization).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn effect_server_over_socket() {
    for serialization in FRAMED {
        let server = effect_server(serialization).await;
        let client = socket(&server, serialization).await;
        check_calls(&client).await;
        check_streams(&client).await;
        check_span(&client, true).await;
        check_interrupt(&client).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn rust_server_over_socket() {
    for serialization in FRAMED {
        let server = rust_server(serialization).await;
        let client = socket(&server, serialization).await;
        check_calls(&client).await;
        check_streams(&client).await;
        check_span(&client, true).await;
        check_interrupt(&client).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn rust_server_in_memory() {
    let client = RpcClient::memory(&handlers::server(RpcServerOptions::default()));
    check_calls(&client).await;
    check_streams(&client).await;
    check_span(&client, true).await;
    check_interrupt(&client).await;
}
