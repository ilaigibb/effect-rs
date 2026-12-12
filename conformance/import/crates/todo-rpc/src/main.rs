//! Serves and calls the TypeScript `TodoRpcGroup`, imported with `import!`. Its Effect twin is
//! conformance/import/rpc/server.ts.
//!
//!   todo-rpc serve <json|ndjson>                       prints `{"port":N}`; /rpc and /http
//!   todo-rpc call <port> <websocket|http> <json|ndjson>  makes rpc/calls.ts's calls, one line each
//!   todo-rpc mixed <port> <json|ndjson>                  calls `MixedRpcs`, then tries to serve it

#[macro_use]
extern crate rsfx;

use std::fmt::Debug;

use futures_util::{StreamExt, stream};
use rsfx::http::http::Method;
use rsfx::http::{HttpRouter, HttpServer};
use rsfx::rpc::{
    CallOptions, RpcClient, RpcContext, RpcError, RpcMiddleware, RpcSerialization, RpcServer,
    RpcStream,
};
use rsfx::schema::DateTimeUtc;
use serde::Serialize;
use serde_json::{Value, json};

import!({ Code, MixedRpcs, TodoRpcGroup, Todo, TodoEvent, TodoFilter, TodoId, TodoLocked, TodoNotFound, TodoAuth, TodoPriority, TodoRef, Unauthorized } from "@acme/contracts");

use todo_rpc_group::*;

// An aliased group brings its RPCs' module under the alias, so two groups of one name can meet.
import!({ TickerRpcs as Clock } from "@acme/contracts");

#[allow(dead_code)]
fn aliased(_: Clock, _: clock::TickerDelay) {}

const SEEDED: &str = "0f8fad5b-d9cb-469f-a165-70867728950e";
const LOCKED: &str = "11111111-1111-4111-8111-111111111111";
const UNKNOWN: &str = "33333333-3333-4333-8333-333333333333";
const CREATED: &str = "22222222-2222-4222-8222-222222222222";

fn id(value: &str) -> TodoId {
    TodoId(value.parse().expect("a UUID"))
}

fn seeded() -> Todo {
    Todo {
        id: id(SEEDED),
        title: "Ship rsfx".into(),
        completed: false,
        priority: TodoPriority::High,
        assignee: None,
        notes: None,
        due_at: None,
        tags: vec!["rust".into()],
    }
}

/// Prints `{"cleaned":name}` once the server drops what owns it, so a test that stops this program
/// sees its handlers' cleanup.
struct Cleanup(&'static str);

impl Drop for Cleanup {
    fn drop(&mut self) {
        println!("{{\"cleaned\":\"{}\"}}", self.0);
    }
}

/// The group's `TodoAuth` middleware: a request without `x-user` fails.
struct Auth;

impl RpcMiddleware for Auth {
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

fn server() -> RpcServer {
    RpcServer::builder::<TodoRpcGroup>()
        .provide::<TodoAuth>(Auth)
        .handle(|TodosGet(TodoRef { id }), _| async move {
            match id.0.to_string() == SEEDED {
                true => Ok(seeded()),
                false => Err(TodoNotFound { id }.into()),
            }
        })
        .handle(|TodosFind(TodoRef { id }), _| async move {
            Ok((id.0.to_string() == SEEDED).then(seeded))
        })
        .handle(|create: TodosCreate, _| async move {
            Ok(Todo {
                id: id(CREATED),
                title: create.title,
                completed: false,
                priority: TodoPriority::Normal,
                assignee: None,
                notes: create.notes,
                due_at: None,
                tags: create.tags,
            })
        })
        .handle(|TodosComplete(TodoRef { id }), _| async move {
            match id.0.to_string().as_str() {
                SEEDED => Ok(()),
                LOCKED => Err(TodosCompleteError::TodoLocked(TodoLocked {
                    id,
                    until: "tomorrow".into(),
                })
                .into()),
                _ => Err(TodosCompleteError::TodoNotFound(TodoNotFound { id }).into()),
            }
        })
        .handle(|TodosList(filter), _| async move {
            let todo = seeded();
            let matches = match &filter {
                TodoFilter::All {} => true,
                TodoFilter::Tagged { tag } => todo.tags.contains(tag),
            };
            Ok(match matches {
                true => vec![todo],
                false => Vec::new(),
            })
        })
        .handle(|_: TodosCount, _| async { Ok(TodosCountSuccess(1.0)) })
        .handle(|_: TodosPing, _| async { Ok(()) })
        .handle_stream(|TodosWatch(TodoRef { id }), _| {
            let events = match id.0.to_string().as_str() {
                SEEDED => vec![
                    Ok(TodoEvent::Created { todo: seeded() }),
                    Ok(TodoEvent::Completed {
                        id,
                        at: DateTimeUtc::from_timestamp_millis(1_767_225_600_000).unwrap(),
                    }),
                ],
                LOCKED => vec![
                    Ok(TodoEvent::Deleted { id: id.clone() }),
                    Err(TodoNotFound { id }.into()),
                ],
                _ => vec![Err(TodoNotFound { id }.into())],
            };
            stream::iter(events)
        })
        .handle_stream(|_: TodosFeed, _| {
            let cleanup = Cleanup("feed");
            stream::iter([Ok(TodoEvent::Deleted { id: id(SEEDED) })])
                .chain(stream::pending())
                .inspect(move |_| {
                    let _ = &cleanup;
                })
        })
        .handle(|_: ServerGetConfig, _| async {
            Ok(ServerGetConfigSuccess {
                version: "1.0.0".into(),
            })
        })
        .handle(|ThreadsOpen(stats), _| async move { Ok(stats) })
        .handle(|ThreadsSettings(settings), _| async move { Ok(settings) })
        .handle(|AccountsUnused(fields), _| async move { Ok(fields) })
        .handle(|AccountsNever(never), _| async move { match never {} })
        .handle(|ServersStatus(status), _| async move { Ok(status) })
        .handle(|TagsStored(stored), _| async move { Ok(stored) })
        .handle(|CodesClassify { code }, _| async move {
            Ok(match code {
                Code::String(_) => CodesClassifySuccess::Short,
                Code::String2(_) => CodesClassifySuccess::Any,
            })
        })
        .handle(|_: CodesTags, _| async { Ok(()) })
        .handle(|_: ServersRaw, _| async { Ok(()) })
        .handle(|MathParseNumber { text }, _| async move {
            Ok(MathParseNumberSuccess(text.parse().unwrap_or(f64::NAN)))
        })
        .build()
        .expect("every RPC has a handler")
}

async fn serve(serialization: RpcSerialization) -> std::io::Result<()> {
    let server = server();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    println!("{{\"port\":{}}}", listener.local_addr()?.port());
    let router = HttpRouter::new()
        .add(Method::GET, "/rpc", server.websocket_handler(serialization))
        .and_then(|router| router.add(Method::POST, "/http", server.http_handler(serialization)))
        .expect("valid routes");
    tokio::select! {
        served = HttpServer::from_listener(listener).serve(router) => served?,
        () = rsfx::shutdown_signal() => {}
    }
    server.shutdown().await;
    Ok(())
}

fn failure<E: Serialize + Debug>(line: &mut Value, error: RpcError<E>) {
    match error {
        RpcError::Failure(error) => line["failure"] = json!(error),
        other => line["defect"] = json!(other.to_string()),
    }
}

fn unary<A: Serialize, E: Serialize + Debug>(call: &str, result: Result<A, RpcError<E>>) -> Value {
    let mut line = json!({ "call": call });
    match result {
        Ok(value) => line["ok"] = json!(value),
        Err(error) => failure(&mut line, error),
    }
    line
}

/// At most `take` values of a stream; dropping the rest interrupts it.
async fn streamed<A, E>(call: &str, values: RpcStream<A, E>, take: usize) -> Value
where
    A: Serialize + serde::de::DeserializeOwned,
    E: Serialize + serde::de::DeserializeOwned + Debug,
{
    let mut values = std::pin::pin!(values);
    let mut line = json!({ "call": call });
    let mut items = Vec::new();
    while items.len() < take {
        match values.next().await {
            None => break,
            Some(Ok(value)) => items.push(json!(value)),
            Some(Err(error)) => {
                failure(&mut line, error);
                break;
            }
        }
    }
    line["items"] = items.into();
    line
}

async fn call(port: u16, transport: &str, serialization: RpcSerialization) {
    let client: RpcClient<TodoRpcGroup> = match transport {
        "websocket" => RpcClient::websocket(&format!("ws://127.0.0.1:{port}/rpc"), serialization)
            .await
            .expect("connects"),
        _ => RpcClient::http(&format!("http://127.0.0.1:{port}/http"), serialization)
            .expect("a valid URL"),
    };
    let user = || CallOptions::default().header("x-user", "ann");
    let todo = |value: &str| TodoRef { id: id(value) };
    let create = |notes: Option<&str>, tags: &[&str]| TodosCreate {
        title: "Write docs".into(),
        tags: tags.iter().map(|tag| tag.to_string()).collect(),
        notes: notes.map(str::to_string),
    };
    let tagged = |tag: &str| TodosList(TodoFilter::Tagged { tag: tag.into() });
    let parse = |text: &str| {
        let call = format!("parse-{text}");
        let request = MathParseNumber { text: text.into() };
        let result = client.call_with(request, user());
        async move { unary(&call, result.await) }
    };
    let lines = [
        unary(
            "get",
            client.call_with(TodosGet(todo(SEEDED)), user()).await,
        ),
        unary(
            "get-unknown",
            client.call_with(TodosGet(todo(UNKNOWN)), user()).await,
        ),
        unary("get-anonymous", client.call(TodosGet(todo(SEEDED))).await),
        unary(
            "find",
            client.call_with(TodosFind(todo(SEEDED)), user()).await,
        ),
        unary(
            "find-unknown",
            client.call_with(TodosFind(todo(UNKNOWN)), user()).await,
        ),
        unary(
            "create",
            client
                .call_with(create(Some("soon"), &["docs"]), user())
                .await,
        ),
        unary(
            "create-bare",
            client.call_with(create(None, &[]), user()).await,
        ),
        unary(
            "complete",
            client.call_with(TodosComplete(todo(SEEDED)), user()).await,
        ),
        unary(
            "complete-locked",
            client.call_with(TodosComplete(todo(LOCKED)), user()).await,
        ),
        unary(
            "complete-unknown",
            client.call_with(TodosComplete(todo(UNKNOWN)), user()).await,
        ),
        unary(
            "list-all",
            client
                .call_with(TodosList(TodoFilter::All {}), user())
                .await,
        ),
        unary("list-rust", client.call_with(tagged("rust"), user()).await),
        unary("list-go", client.call_with(tagged("go"), user()).await),
        unary("count", client.call_with(TodosCount, user()).await),
        unary("ping", client.call_with(TodosPing, user()).await),
        unary("config", client.call_with(ServerGetConfig {}, user()).await),
        parse("NaN").await,
        parse("Infinity").await,
        parse("-Infinity").await,
        streamed(
            "watch",
            client.stream_with(TodosWatch(todo(SEEDED)), user()),
            usize::MAX,
        )
        .await,
        streamed(
            "watch-locked",
            client.stream_with(TodosWatch(todo(LOCKED)), user()),
            usize::MAX,
        )
        .await,
        streamed(
            "watch-unknown",
            client.stream_with(TodosWatch(todo(UNKNOWN)), user()),
            usize::MAX,
        )
        .await,
        streamed(
            "watch-anonymous",
            client.stream(TodosWatch(todo(SEEDED))),
            usize::MAX,
        )
        .await,
    ];
    for line in lines {
        println!("{line}");
    }
    // As in rpc/calls.ts: without framing, HTTP answers only once every stream has ended.
    if transport == "websocket" || serialization.includes_framing() {
        println!(
            "{}",
            streamed("feed", client.stream_with(TodosFeed {}, user()), 1).await
        );
    }
}

/// `MixedRpcs`, of which Rust can make only `mixed.get`: calls it on Effect's server at /mixed,
/// then prints why a Rust server for the group does not build.
async fn mixed(port: u16, serialization: RpcSerialization) {
    use mixed_rpcs::MixedGet;
    let client: RpcClient<MixedRpcs> =
        RpcClient::websocket(&format!("ws://127.0.0.1:{port}/mixed"), serialization)
            .await
            .expect("connects");
    for (call, todo) in [("mixed-get", SEEDED), ("mixed-get-unknown", UNKNOWN)] {
        let result = client.call(MixedGet(TodoRef { id: id(todo) })).await;
        println!("{}", unary(call, result));
    }
    let built = RpcServer::builder::<MixedRpcs>()
        .handle(|MixedGet(TodoRef { id }), _| async move {
            match id.0.to_string() == SEEDED {
                true => Ok(seeded()),
                false => Err(TodoNotFound { id }.into()),
            }
        })
        .build();
    println!(
        "{}",
        json!({ "build": built.err().map(|error| error.to_string()) })
    );
}

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let serialization = |name: &str| {
        RpcSerialization::from_name(name).unwrap_or_else(|| panic!("unknown serialization {name}"))
    };
    match args[..] {
        ["serve", name] => serve(serialization(name)).await.expect("serves"),
        ["call", port, transport, name] => {
            call(
                port.parse().expect("a port"),
                transport,
                serialization(name),
            )
            .await
        }
        ["mixed", port, name] => mixed(port.parse().expect("a port"), serialization(name)).await,
        _ => panic!(
            "usage: todo-rpc serve <serialization> | call <port> <transport> <serialization> | mixed <port> <serialization>"
        ),
    }
}
