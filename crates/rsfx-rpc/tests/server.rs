//! Server features Effect has that the conformance contract does not exercise.

use rsfx_rpc::{
    RpcClient, RpcContext, RpcError, RpcMiddleware, RpcServer, RpcServerOptions, rpc, rpc_group,
};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "_tag")]
struct Denied {
    id: String,
}

#[rpc(tag = "notes.get", success = String, error = Denied)]
#[derive(Debug, Serialize, Deserialize)]
struct GetNote {
    id: String,
}

#[rpc(tag = "notes.traced", success = bool)]
#[derive(Debug, Serialize, Deserialize)]
struct Traced {}

rpc_group!(struct Notes { GetNote, Traced });

/// Authorizes by the decoded payload, as t3code's scope middleware does.
struct PublicOnly;

impl RpcMiddleware for PublicOnly {
    type Error = Denied;

    async fn call(&self, context: &mut RpcContext) -> Result<(), Denied> {
        assert_eq!(context.tag(), "notes.get");
        match context.payload()["id"].as_str() {
            Some(id) if id.starts_with("secret") => Err(Denied { id: id.to_owned() }),
            _ => Ok(()),
        }
    }
}

fn server(options: RpcServerOptions) -> RpcServer {
    RpcServer::builder::<Notes>()
        .handle(|GetNote { id }, _| async move { Ok(format!("note {id}")) })
        .handle(|Traced {}, context| async move { Ok(context.span().is_some()) })
        .middleware_for::<GetNote>(PublicOnly)
        .options(options)
        .build()
        .unwrap()
}

#[tokio::test]
async fn middleware_reads_the_payload_and_fails_with_a_declared_error() {
    let client = RpcClient::<Notes>::memory(&server(RpcServerOptions::default()));
    let public = GetNote { id: "a".into() };
    assert_eq!(client.call(public).await, Ok("note a".to_owned()));
    let secret = GetNote {
        id: "secret".into(),
    };
    let denied = Denied {
        id: "secret".into(),
    };
    assert_eq!(client.call(secret).await, Err(RpcError::Failure(denied)));
}

#[tokio::test]
async fn disable_tracing_leaves_requests_without_a_span() {
    let traced = RpcClient::<Notes>::memory(&server(RpcServerOptions::default()));
    assert_eq!(traced.call(Traced {}).await, Ok(true));
    let options = RpcServerOptions {
        disable_tracing: true,
        ..RpcServerOptions::default()
    };
    let untraced = RpcClient::<Notes>::memory(&server(options));
    assert_eq!(untraced.call(Traced {}).await, Ok(false));
}

/// A server per websocket, built for the caller its `authorization` names, served over sockets
/// a byte-copying proxy hands over.
#[tokio::test]
async fn per_client_servers_behind_a_proxy() {
    use rsfx_rpc::http::http::{Method, StatusCode};
    use rsfx_rpc::http::{HttpRouter, HttpServer};
    use rsfx_rpc::{Headers, RpcSerialization};
    use tokio::net::{TcpListener, TcpStream};

    let handler = RpcServer::websocket_handler_per_client(RpcSerialization::Json, |request| {
        let user = request
            .headers
            .get("authorization")
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.strip_prefix("Bearer "))
            .map(str::to_owned);
        async move {
            let user = user.ok_or(StatusCode::UNAUTHORIZED)?;
            Ok(RpcServer::builder::<Notes>()
                .handle(move |GetNote { id }, _| {
                    let user = user.clone();
                    async move { Ok(format!("{user}'s note {id}")) }
                })
                .handle(|Traced {}, _| async { Ok(false) })
                .build()
                .unwrap())
        }
    });
    let router = HttpRouter::new().add(Method::GET, "/rpc", handler).unwrap();
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let server_address = server.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let (stream, _) = server.accept().await.unwrap();
            tokio::spawn(HttpServer::serve_connection(stream, router.clone()));
        }
    });
    let proxy = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}/rpc", proxy.local_addr().unwrap());
    tokio::spawn(async move {
        loop {
            let (mut inbound, _) = proxy.accept().await.unwrap();
            let mut outbound = TcpStream::connect(server_address).await.unwrap();
            tokio::spawn(async move {
                let _ = tokio::io::copy_bidirectional(&mut inbound, &mut outbound).await;
            });
        }
    });

    let refused = RpcClient::<Notes>::websocket(&url, RpcSerialization::Json).await;
    assert!(refused.is_err());
    let mut headers = Headers::default();
    headers.set("authorization", "Bearer ann");
    let client = RpcClient::<Notes>::websocket_with_headers(&url, RpcSerialization::Json, &headers)
        .await
        .unwrap();
    let note = client.call(GetNote { id: "a".into() }).await;
    assert_eq!(note, Ok("ann's note a".to_owned()));
}
