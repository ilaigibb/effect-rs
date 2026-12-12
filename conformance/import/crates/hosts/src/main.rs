//! Two hosts of one engine, as Amberite's Core and App: each serves its own group, which merges
//! `EngineRpcs` and provides its own middleware, and includes the engine's handlers. Its Effect twin
//! is conformance/import/rpc/hosts.ts.
//!
//!   hosts serve          prints `{"port":N}`; CoreRpcs at /core, DesktopRpcs at /desktop
//!   hosts call <port>    makes rpc/hosts.ts's calls through both groups, one line each

use std::fmt::Debug;

use futures_util::StreamExt;
use rsfx::http::http::Method;
use rsfx::http::{HttpRouter, HttpServer};
use rsfx::rpc::{
    CallOptions, RpcClient, RpcContext, RpcError, RpcMiddleware, RpcSerialization, RpcServer,
    RpcStream,
};
use serde::Serialize;
use serde_json::{Value, json};

rsfx::import!({ AuditDenied, Audited, CoreAuth, CoreRpcs, DesktopRpcs, DesktopSession, SessionExpired } from "@acme/contracts/hosts");
rsfx::import!({ TodoId, Unauthorized } from "@acme/contracts");

struct RequireUser;

impl RpcMiddleware for RequireUser {
    type Error = Unauthorized;

    async fn call(&self, context: &mut RpcContext) -> Result<(), Unauthorized> {
        match context.headers().get("x-user") {
            Some(_) => Ok(()),
            None => Err(Unauthorized {
                reason: "no user".into(),
            }),
        }
    }
}

struct RequireSession;

impl RpcMiddleware for RequireSession {
    type Error = SessionExpired;

    async fn call(&self, context: &mut RpcContext) -> Result<(), SessionExpired> {
        match context.headers().get("x-session") {
            Some(_) => Ok(()),
            None => Err(SessionExpired {
                since: "login".into(),
            }),
        }
    }
}

struct RequireAudit;

impl RpcMiddleware for RequireAudit {
    type Error = AuditDenied;

    async fn call(&self, context: &mut RpcContext) -> Result<(), AuditDenied> {
        match context.headers().get("x-audit") {
            Some(_) => Ok(()),
            None => Err(AuditDenied {
                reason: "no audit".into(),
            }),
        }
    }
}

fn core() -> RpcServer {
    RpcServer::builder::<CoreRpcs>()
        .provide::<CoreAuth>(RequireUser)
        .provide::<Audited>(RequireAudit)
        .include(engine::serve)
        .handle(|_: core_rpcs::CoreStatus, _| async { Ok("serving".to_string()) })
        .handle(|_: core_rpcs::CoreAudit, context| async move { Ok(engine::view(&context)) })
        .build()
        .expect("every RPC has a handler")
}

fn desktop() -> RpcServer {
    RpcServer::builder::<DesktopRpcs>()
        .provide::<DesktopSession>(RequireSession)
        .include(engine::serve)
        .handle(|_: desktop_rpcs::DesktopFocus, _| async { Ok(()) })
        .build()
        .expect("every RPC has a handler")
}

async fn serve() -> std::io::Result<()> {
    let (core, desktop) = (core(), desktop());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    println!("{{\"port\":{}}}", listener.local_addr()?.port());
    let json = RpcSerialization::Json;
    let router = HttpRouter::new()
        .add(Method::GET, "/core", core.websocket_handler(json))
        .and_then(|router| router.add(Method::GET, "/desktop", desktop.websocket_handler(json)))
        .expect("valid routes");
    tokio::select! {
        served = HttpServer::from_listener(listener).serve(router) => served?,
        () = rsfx::shutdown_signal() => {}
    }
    Ok(())
}

fn line<A: Serialize, E: Serialize + Debug>(call: &str, result: Result<A, RpcError<E>>) -> Value {
    let mut line = json!({ "call": call });
    match result {
        Ok(value) => line["ok"] = json!(value),
        Err(RpcError::Failure(error)) => line["failure"] = json!(error),
        Err(other) => line["defect"] = json!(other.to_string()),
    }
    line
}

async fn streamed<A, E>(call: &str, values: RpcStream<A, E>) -> Value
where
    A: Serialize + serde::de::DeserializeOwned,
    E: Serialize + serde::de::DeserializeOwned + Debug,
{
    let mut values = std::pin::pin!(values);
    let mut line = json!({ "call": call });
    let mut items = Vec::new();
    while let Some(value) = values.next().await {
        match value {
            Ok(value) => items.push(json!(value)),
            Err(error) => {
                line = self::line::<(), E>(call, Err(error));
                break;
            }
        }
    }
    line["items"] = items.into();
    line
}

const UNKNOWN: &str = "33333333-3333-4333-8333-333333333333";

async fn call(port: u16) {
    let signed_in = || {
        CallOptions::default()
            .header("x-user", "ann")
            .header("x-session", "s1")
    };
    let id = |value: &str| TodoId(value.parse().expect("a UUID"));
    let url = |path: &str| format!("ws://127.0.0.1:{port}/{path}");
    let json = RpcSerialization::Json;
    // The engine's RPCs are the same types in both groups; only each call's failure differs.
    let core: RpcClient<CoreRpcs> = RpcClient::websocket(&url("core"), json)
        .await
        .expect("connects");
    let desktop: RpcClient<DesktopRpcs> = RpcClient::websocket(&url("desktop"), json)
        .await
        .expect("connects");
    let install = |value: &str| core_rpcs::EngineInstall { id: id(value) };
    let presence = || desktop_rpcs::EnginePresence {
        user: presence::UserId("a1B2c3D4".into()),
    };
    let progress = |value: &str| desktop_rpcs::EngineProgress { id: id(value) };
    let lines = [
        line(
            "core-install",
            core.call_with(install(engine::SEEDED), signed_in()).await,
        ),
        line(
            "core-install-locked",
            core.call_with(install(engine::LOCKED), signed_in()).await,
        ),
        line(
            "core-install-unknown",
            core.call_with(install(UNKNOWN), signed_in()).await,
        ),
        line(
            "core-install-anonymous",
            core.call(install(engine::SEEDED)).await,
        ),
        line(
            "core-status",
            core.call_with(core_rpcs::CoreStatus, signed_in()).await,
        ),
        line(
            "core-audit-anonymous",
            core.call(core_rpcs::CoreAudit).await,
        ),
        line(
            "core-audit-unaudited",
            core.call_with(core_rpcs::CoreAudit, signed_in()).await,
        ),
        line(
            "core-audit",
            core.call_with(core_rpcs::CoreAudit, signed_in().header("x-audit", "1"))
                .await,
        ),
        line(
            "desktop-install",
            desktop
                .call_with(install(engine::SEEDED), signed_in())
                .await,
        ),
        line(
            "desktop-install-locked",
            desktop
                .call_with(install(engine::LOCKED), signed_in())
                .await,
        ),
        line(
            "desktop-install-anonymous",
            desktop.call(install(engine::SEEDED)).await,
        ),
        line(
            "core-presence",
            core.call_with(presence(), signed_in()).await,
        ),
        line("desktop-presence-anonymous", desktop.call(presence()).await),
        line(
            "desktop-focus",
            desktop
                .call_with(desktop_rpcs::DesktopFocus, signed_in())
                .await,
        ),
        streamed(
            "core-progress",
            core.stream_with(progress(engine::SEEDED), signed_in()),
        )
        .await,
        streamed(
            "core-progress-anonymous",
            core.stream(progress(engine::SEEDED)),
        )
        .await,
        streamed(
            "desktop-progress-unknown",
            desktop.stream_with(progress(UNKNOWN), signed_in()),
        )
        .await,
        streamed(
            "desktop-progress-anonymous",
            desktop.stream(progress(engine::SEEDED)),
        )
        .await,
    ];
    for line in lines {
        println!("{line}");
    }
}

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["serve"] => serve().await.expect("serves"),
        ["call", port] => call(port.parse().expect("a port")).await,
        _ => panic!("usage: hosts serve | call <port>"),
    }
}
