//! RPC over real QUIC streams, as Amberite's `connect` carries it: each bidirectional stream is
//! a byte stream that the socket protocol serves.

extern crate rsfx_core as rsfx;

#[path = "../examples/rpc_conformance/contract.rs"]
mod contract;
#[path = "../examples/rpc_conformance/handlers.rs"]
mod handlers;

use std::sync::Arc;

use contract::*;
use futures_util::StreamExt;
use quinn::rustls::RootCertStore;
use quinn::rustls::pki_types::PrivatePkcs8KeyDer;
use quinn::{ClientConfig, ConnectionError, Endpoint, ServerConfig, VarInt};
use rsfx::rpc::{RpcClient, RpcSerialization, RpcServerOptions, serve_socket};
use rsfx::socket::Socket;

fn endpoints() -> (Endpoint, Endpoint) {
    let certified = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
    let cert = certified.cert.der().clone();
    let key = PrivatePkcs8KeyDer::from(certified.signing_key.serialize_der());
    let config = ServerConfig::with_single_cert(vec![cert.clone()], key.into()).unwrap();
    let server = Endpoint::server(config, "127.0.0.1:0".parse().unwrap()).unwrap();
    let mut roots = RootCertStore::empty();
    roots.add(cert).unwrap();
    let mut client = Endpoint::client("127.0.0.1:0".parse().unwrap()).unwrap();
    client
        .set_default_client_config(ClientConfig::with_root_certificates(Arc::new(roots)).unwrap());
    (server, client)
}

/// Calls and streams cross a QUIC stream; a client that goes away finishes its stream, the server
/// ends what it left running and finishes its side, and nothing is reset.
#[tokio::test]
async fn rpc_over_quic_streams_shuts_down_cleanly() {
    let (server_endpoint, client_endpoint) = endpoints();
    let address = server_endpoint.local_addr().unwrap();
    let server = handlers::server(RpcServerOptions::default());
    let (served_tx, mut served) = tokio::sync::mpsc::unbounded_channel();
    let accepted = tokio::spawn(async move {
        let connection = server_endpoint.accept().await.unwrap().await.unwrap();
        while let Ok((send, receive)) = connection.accept_bi().await {
            let socket = Socket::from_stream(tokio::io::join(receive, send));
            let serving = serve_socket(server.clone(), socket, RpcSerialization::Ndjson);
            served_tx.send(tokio::spawn(serving)).unwrap();
        }
        connection
    });

    let connection = client_endpoint
        .connect(address, "localhost")
        .unwrap()
        .await
        .unwrap();
    let open = || async {
        let (send, receive) = connection.open_bi().await.unwrap();
        let socket = Socket::from_stream(tokio::io::join(receive, send));
        RpcClient::<Conformance>::socket(socket, RpcSerialization::Ndjson)
    };

    let client = open().await;
    let echo = client.call(Echo {
        message: "over quic".into(),
    });
    let reply = EchoReply {
        message: "over quic".into(),
    };
    assert_eq!(echo.await, Ok(reply));
    let counted: Vec<_> = client
        .stream(StreamCount { count: 3 })
        .map(Result::unwrap)
        .collect()
        .await;
    assert_eq!(counted, [0, 1, 2]);
    let key = "quic-left-running".to_owned();
    let mut left = client.stream(StreamNever { key: key.clone() });
    assert_eq!(left.next().await, Some(Ok(0)));
    let started = format!("{key}:started");
    client.call(Wait { key: started }).await.unwrap();
    drop(left);
    drop(client);
    served.recv().await.unwrap().await.unwrap();

    let client = open().await;
    let mut log = Vec::new();
    for _ in 0..1000 {
        log = client.call(GetLog { key: key.clone() }).await.unwrap();
        if log.iter().any(|entry| entry == "finalized") {
            break;
        }
    }
    assert_eq!(log, ["started", "finalized"]);
    drop(client);
    served.recv().await.unwrap().await.unwrap();

    connection.close(VarInt::from_u32(0), b"done");
    let server_connection = accepted.await.unwrap();
    assert!(matches!(
        server_connection.close_reason(),
        Some(ConnectionError::ApplicationClosed(close)) if close.error_code == VarInt::from_u32(0)
    ));
    let frames = server_connection.stats().frame_rx;
    assert_eq!((frames.reset_stream, frames.stop_sending), (0, 0));
    client_endpoint.wait_idle().await;
}
