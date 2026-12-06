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
