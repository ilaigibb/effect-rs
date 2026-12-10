//! RPC clients over `wss://` and `https://` against the real Effect RpcServer, which serves TLS
//! with a certificate only a private root trusts.

extern crate rsfx_core as rsfx;

#[path = "../examples/rpc_conformance/contract.rs"]
mod contract;

use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;

use contract::*;
use futures_util::StreamExt;
use rsfx::http::{HttpClient, rustls};
use rsfx::rpc::{Headers, RpcClient, RpcSerialization};
use rsfx::socket::Socket;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;

#[tokio::test]
async fn clients_reach_effect_over_tls() {
    let certified = rcgen::generate_simple_self_signed(vec!["127.0.0.1".into()]).unwrap();
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("tls-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let (cert, key) = (dir.join("cert.pem"), dir.join("key.pem"));
    std::fs::write(&cert, certified.cert.pem()).unwrap();
    std::fs::write(&key, certified.signing_key.serialize_pem()).unwrap();

    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let mut effect = Command::new("node")
        .arg(root.join("conformance/rpc/server.ts"))
        .arg("ndjson")
        .env("RSFX_TLS_CERT", &cert)
        .env("RSFX_TLS_KEY", &key)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .expect("node runs the Effect conformance server; install Node and `pnpm install`");
    let mut lines = BufReader::new(effect.stdout.take().unwrap()).lines();
    let line = lines
        .next_line()
        .await
        .unwrap()
        .expect("the Effect server prints its port");
    let ports: serde_json::Value = serde_json::from_str(&line).unwrap();
    let port = ports["port"].as_u64().unwrap();
    std::fs::remove_dir_all(&dir).unwrap();

    let mut roots = rustls::RootCertStore::empty();
    roots.add(certified.cert.der().clone()).unwrap();
    let config = rustls::ClientConfig::builder()
        .with_root_certificates(roots)
        .with_no_client_auth();
    let config = Arc::new(config);
    let wss = format!("wss://127.0.0.1:{port}/rpc");
    let https = format!("https://127.0.0.1:{port}/http");

    let socket = Socket::connect_websocket_tls(&wss, [], config.clone())
        .await
        .unwrap();
    let client = RpcClient::<Conformance>::socket(socket, RpcSerialization::Ndjson);
    let reply = client.call(Echo {
        message: "over wss".into(),
    });
    let expected = EchoReply {
        message: "over wss".into(),
    };
    assert_eq!(reply.await, Ok(expected));
    let counted: Vec<_> = client
        .stream(StreamCount { count: 3 })
        .map(Result::unwrap)
        .collect()
        .await;
    assert_eq!(counted, [0, 1, 2]);

    let http = HttpClient::with_tls(config);
    let client = RpcClient::<Conformance>::http_with_client(
        http,
        &https,
        RpcSerialization::Ndjson,
        Headers::default(),
    )
    .unwrap();
    assert_eq!(client.call(Add { a: 2.0, b: 3.0 }).await, Ok(5.0));

    // The default clients trust only the public roots, so they refuse this certificate.
    let refused = Socket::connect_websocket(&wss, []).await.err().unwrap();
    assert!(refused.to_string().contains("UnknownIssuer"), "{refused}");
    let client = RpcClient::<Conformance>::http(&https, RpcSerialization::Ndjson).unwrap();
    let refused = client.call(Add { a: 2.0, b: 3.0 }).await.unwrap_err();
    assert!(
        format!("{refused:?}").contains("UnknownIssuer"),
        "{refused:?}"
    );
}
