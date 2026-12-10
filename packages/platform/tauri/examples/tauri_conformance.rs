//! The rsfx plugin in a mock Tauri app, serving the Rust conformance server
//! (packages/effect/core/examples/rpc_conformance) as the app's, so the TypeScript tests here can
//! drive it with the real Effect client. Node stands in for the webviews:
//!
//! - stdin: one invoke per line, `{"id":N,"webview":"main","cmd":"plugin:rsfx|send","args":{..}}`.
//! - stdout: `{"id":N,"ok":..}` or `{"id":N,"err":..}` per invoke, and
//!   `{"callback":C,"index":I,"message":..}` per message the plugin sends on a channel, which is
//!   what Tauri evaluates in the webview.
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

use rsfx::rpc::RpcServerOptions;
use serde_json::{Value, json};
use tauri::ipc::{CallbackFn, InvokeBody, InvokeResponse, InvokeResponseBody};
use tauri::test::{INVOKE_KEY, mock_builder, mock_context, noop_assets};
use tauri::utils::acl::capability::Capability;
use tauri::utils::acl::manifest::{Manifest, PermissionFile};
use tauri::utils::acl::resolved::Resolved;
use tauri::utils::platform::Target;
use tauri::webview::InvokeRequest;
use tauri::{WebviewUrl, WebviewWindowBuilder};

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
    let plugin = rsfx_platform_tauri::Builder::new(handlers::server(RpcServerOptions::default()))
        .dev_port(0)
        .single_instance(false)
        .deep_links(false)
        .build();
    let app = mock_builder()
        .plugin(plugin)
        .channel_interceptor(|_, callback, index, body| {
            print(json!({ "callback": callback.0, "index": index, "message": body_json(body) }));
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
        let id = request["id"].clone();
        let webview = &webviews[request["webview"].as_str().unwrap_or("main")];
        let invoke = InvokeRequest {
            cmd: request["cmd"].as_str().unwrap_or_default().to_owned(),
            callback: CallbackFn(0),
            error: CallbackFn(1),
            url: webview.url().expect("the mock window has a URL"),
            body: InvokeBody::Json(request["args"].clone()),
            headers: Default::default(),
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
