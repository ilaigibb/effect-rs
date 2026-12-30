//! The rsfx plugin in a mock Tauri app, serving the Rust conformance server
//! (packages/effect/core/examples/rpc_conformance) as the app's, so the TypeScript tests here can
//! drive it with the real Effect client. Node stands in for the webviews:
//!
//! - stdin: one invoke per line, `{"id":N,"webview":"main","cmd":"plugin:rsfx|send","args":{..}}`,
//!   with `"raw":[..]` for a raw body and `"headers":{..}`. `{"cut":true}` ends every socket the
//!   `conformance` opener opened, as a dropped connection would.
//! - stdout: `{"id":N,"ok":..}` or `{"id":N,"err":..}` per invoke, and
//!   `{"callback":C,"index":I,"message":..}` per message the plugin sends on a channel, which is
//!   what Tauri evaluates in the webview, or `"raw":[..]` for raw bytes.
//!
//! `{"id":N,"persistence":{"op":"getExit"|"setExit","store":..,"key":id,"value"|"error":..,"ttl":ms}}`
//! reads or writes the `Exit` of `GetProject` `id` through `rsfx::persistence::Persistence`, over
//! the plugin's `BackingPersistence`, as the app's own code would.
//!
//! `TauriSocket.make("conformance/rpc")` reaches the same server over ndjson, and `makeNet`
//! reaches the one `host:port` in `RSFX_NET`.
//!
//! Windows `main` and `other` show the app's pages; `outside` shows https://example.com, with a
//! capability that lets it invoke, so only the plugin can turn it away. With `RSFX_DEV_URL` set,
//! the app runs as in `tauri dev` against that URL, and the plugin starts its dev server.

#[path = "../../../effect/core/examples/rpc_conformance/contract.rs"]
mod contract;
#[path = "../../../effect/core/examples/rpc_conformance/handlers.rs"]
mod handlers;

use std::collections::BTreeMap;
use std::io::{BufRead, Write};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rsfx::persistence::{BackingPersistence, Persistable, Persistence, PrimaryKey};
use rsfx::rpc::{RpcSerialization, RpcServerOptions, serve_socket};
use rsfx::socket::Socket;
use rsfx::{Exit, Reason};
use rsfx_platform_tauri::{CallerWindow, SocketRequest};
use serde_json::{Value, json};
use tauri::ipc::{CallbackFn, InvokeBody, InvokeResponse, InvokeResponseBody};
use tauri::test::{INVOKE_KEY, mock_builder, mock_context, noop_assets};
use tauri::utils::acl::capability::Capability;
use tauri::utils::acl::manifest::{Manifest, PermissionFile};
use tauri::utils::acl::resolved::Resolved;
use tauri::utils::platform::Target;
use tauri::webview::InvokeRequest;
use tauri::{WebviewUrl, WebviewWindowBuilder};

/// The test's request, keyed as its `Persistable.Class` is: `GetProject:<id>`.
struct GetProject(String);

impl PrimaryKey for GetProject {
    fn primary_key(&self) -> String {
        format!("GetProject:{}", self.0)
    }
}

impl Persistable for GetProject {
    type Success = Value;
    type Error = Value;
}

fn print(line: Value) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{line}");
    let _ = out.flush();
}

fn body_json(body: &InvokeResponseBody) -> Value {
    match body {
        InvokeResponseBody::Json(json) => serde_json::from_str(json).unwrap_or(Value::Null),
        InvokeResponseBody::Raw(bytes) => json!(bytes),
    }
}

/// A channel message as stdout carries it: `message` for JSON, `raw` for bytes.
fn channel_message(body: &InvokeResponseBody) -> (&'static str, Value) {
    match body {
        InvokeResponseBody::Raw(_) => ("raw", body_json(body)),
        InvokeResponseBody::Json(_) => ("message", body_json(body)),
    }
}

const OUTSIDE: &str = "https://example.com/";

fn main() {
    // Each window's capability grants `rsfx:default`, resolved from the plugin's permission file
    // as `tauri-build` and `generate_context!` resolve a real app's.
    let permissions: PermissionFile =
        toml::from_str(include_str!("../permissions/default.toml")).expect("valid permissions");
    let acl = BTreeMap::from([("rsfx".to_owned(), Manifest::new(vec![permissions], None))]);
    let capability = |value: Value| -> Capability { serde_json::from_value(value).unwrap() };
    let capabilities = BTreeMap::from([
        (
            "app".to_owned(),
            capability(json!({
                "identifier": "app",
                "windows": ["main", "other"],
                "permissions": ["rsfx:default"],
            })),
        ),
        (
            "outside".to_owned(),
            capability(json!({
                "identifier": "outside",
                "windows": ["outside"],
                "remote": { "urls": [OUTSIDE] },
                "permissions": ["rsfx:default"],
            })),
        ),
    ]);
    let resolved =
        Resolved::resolve(&acl, capabilities, Target::current()).expect("rsfx:default resolves");
    let mut context = mock_context(noop_assets());
    *context.runtime_authority_mut() = tauri::runtime_authority!(acl, resolved);
    if let Ok(dev_url) = std::env::var("RSFX_DEV_URL") {
        context.config_mut().build.dev_url = Some(dev_url.parse().expect("a dev URL"));
    }
    let server = handlers::server(RpcServerOptions::default());
    let serving = Arc::new(Mutex::new(Vec::new()));
    let opener = {
        let (server, serving) = (server.clone(), Arc::clone(&serving));
        move |request: SocketRequest| {
            let (server, serving) = (server.clone(), Arc::clone(&serving));
            async move {
                // The `main` window, or a dev browser tab, which is no window.
                let window = request.window.as_ref();
                if request.path != "rpc" || window.is_some_and(|CallerWindow(w)| w != "main") {
                    return Err(format!("unexpected {request:?}"));
                }
                let (page, ours) = tokio::io::duplex(64 << 10);
                let socket = Socket::from_stream(ours);
                let serve = serve_socket(server, socket, RpcSerialization::Ndjson);
                serving
                    .lock()
                    .unwrap()
                    .push(tauri::async_runtime::spawn(serve));
                Ok(page)
            }
        }
    };
    let persistence = BackingPersistence::memory();
    let plugin = rsfx_platform_tauri::Builder::new(server)
        .persistence(persistence.clone())
        .socket("conformance", opener)
        .net(std::env::var("RSFX_NET").ok())
        .dev_port(0)
        .single_instance(false)
        .deep_links(false)
        .build();
    let app = mock_builder()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(plugin)
        .channel_interceptor(|_, callback, index, body| {
            let (key, message) = channel_message(body);
            print(json!({ "callback": callback.0, "index": index, key: message }));
            true
        })
        .build(context)
        .expect("the mock app builds");
    let window = |label: &str, url: WebviewUrl| {
        WebviewWindowBuilder::new(&app, label, url)
            .build()
            .expect("the mock window builds")
    };
    let webviews = BTreeMap::from([
        ("main", window("main", WebviewUrl::default())),
        ("other", window("other", WebviewUrl::default())),
        (
            "outside",
            window("outside", WebviewUrl::External(OUTSIDE.parse().unwrap())),
        ),
    ]);
    print(json!({ "ready": true }));

    for line in std::io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        let request: Value = serde_json::from_str(&line).expect("one JSON invoke per line");
        if request.get("cut").is_some() {
            for serving in serving.lock().unwrap().drain(..) {
                serving.abort();
            }
            continue;
        }
        let id = request["id"].clone();
        if let Some(command) = request.get("persistence") {
            let ttl = command["ttl"].as_u64().map(Duration::from_millis);
            let store = Persistence::new(persistence.clone()).make(
                command["store"].as_str().unwrap_or_default(),
                move |_, _| ttl,
            );
            let key = GetProject(command["key"].as_str().unwrap_or_default().to_owned());
            // Through Rust's own `Persistence`, so the test sees the keys and `Exit`s Rust writes
            // and reads.
            let ok = match command["op"].as_str() {
                Some("setExit") => {
                    let exit = match command.get("error") {
                        Some(error) => Exit::fail(error.clone()),
                        None => Exit::succeed(command["value"].clone()),
                    };
                    tauri::async_runtime::block_on(store.set(&key, &exit)).expect("JSON encodes");
                    Value::Null
                }
                _ => match tauri::async_runtime::block_on(store.get(&key)).expect("memory") {
                    Some(exit) => match exit.into_result() {
                        Ok(value) => json!({ "value": value }),
                        Err(cause) => match cause.squash() {
                            Reason::Fail { error } => json!({ "error": error }),
                            other => json!({ "other": format!("{other:?}") }),
                        },
                    },
                    None => Value::Null,
                },
            };
            print(json!({ "id": id, "ok": ok }));
            continue;
        }
        let body = match request.get("raw") {
            Some(raw) => InvokeBody::Raw(serde_json::from_value(raw.clone()).expect("bytes")),
            None => InvokeBody::Json(request["args"].clone()),
        };
        let mut headers = tauri::http::HeaderMap::new();
        for (name, value) in request["headers"].as_object().into_iter().flatten() {
            let name: tauri::http::HeaderName = name.parse().expect("a header name");
            let value = value.as_str().unwrap_or_default().parse();
            headers.insert(name, value.expect("a header value"));
        }
        let webview = &webviews[request["webview"].as_str().unwrap_or("main")];
        let invoke = InvokeRequest {
            cmd: request["cmd"].as_str().unwrap_or_default().to_owned(),
            callback: CallbackFn(0),
            error: CallbackFn(1),
            url: webview.url().expect("the mock window has a URL"),
            body,
            headers,
            invoke_key: INVOKE_KEY.to_owned(),
        };
        webview.as_ref().clone().on_message(
            invoke,
            Box::new(move |_, _, response, _, _| match response {
                InvokeResponse::Ok(body) => print(json!({ "id": id, "ok": body_json(&body) })),
                InvokeResponse::Err(error) => print(json!({ "id": id, "err": error.0 })),
            }),
        );
    }
}
