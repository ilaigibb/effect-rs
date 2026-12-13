//! @title The app's Rust
//!
//! The app's own RPC group, imported from TypeScript and served to its windows by the `rsfx`
//! plugin, next to the services behind `TauriServices.layer`. No Tauri command, no `invoke`.
//! These guide examples use the sample app's contract, `SampleRpcs`.
use std::time::Duration;

use futures_util::stream;
use rsfx::persistence::{BackingPersistence, KeyValueStore, Persistable, Persistence, PrimaryKey};
use rsfx::request_resolver::persisted;
use rsfx::rpc::{RpcContext, RpcServer};
use rsfx::{Exit, import};
use rsfx_platform_tauri::{CallerWindow, SocketRequest};

import!({ SampleRpcs } from "@rsfx/platform-tauri-sample/contract");

use sample_rpcs::*;

fn server() -> RpcServer {
    RpcServer::builder::<SampleRpcs>()
        .handle(|Greet { name }, context: RpcContext| async move {
            // Which window called. A dev browser tab is no window, so it has none.
            let from = match context.client().get::<CallerWindow>() {
                Some(CallerWindow(label)) => format!("the window {label}"),
                None => "a browser tab".to_owned(),
            };
            Ok(format!("Hello, {name}, from {from}"))
        })
        // Closing the page, or interrupting the stream in Effect, drops this stream.
        .handle_stream(|_: Ticks, _| {
            stream::unfold(0.0, |tick| async move {
                rsfx::clock::sleep(Duration::from_secs(1)).await;
                Some((Ok(TicksSuccess(tick + 1.0)), tick + 1.0))
            })
        })
        // A path the page shows through `FileUrls`, which serves local files to `<img src>`.
        .handle(|_: Logo, _| async {
            Ok(concat!(env!("CARGO_MANIFEST_DIR"), "/icons/icon.png").to_owned())
        })
        .build()
        .expect("a handler for each of SampleRpcs")
}

/// The page's `GetProject`, keyed as its `Persistable.Class` is, so both sides share entries.
#[derive(Clone)]
struct GetProject {
    id: String,
}

impl PrimaryKey for GetProject {
    fn primary_key(&self) -> String {
        format!("GetProject:{}", self.id)
    }
}

impl Persistable for GetProject {
    // The project's title. Any serde type whose JSON matches the page's schema works.
    type Success = String;
    type Error = String;
}

/// The app's own Rust looking up projects through the page's cache: what either side fetched in
/// the last 5 minutes answers without asking again.
async fn project_titles(cache: &BackingPersistence, ids: Vec<String>) -> Vec<Exit<String, String>> {
    let projects = persisted(
        // Asks Modrinth, in a real app: one call for every request the store can't answer.
        |batch: Vec<GetProject>| async move {
            let titles = batch
                .into_iter()
                .map(|GetProject { id }| format!("Project {id}"));
            titles.map(Exit::succeed).collect()
        },
        &Persistence::new(cache.clone()),
        "projects",
        // Per result: zero would keep it out of the store, such as a network error.
        |_, _| Some(Duration::from_secs(300)),
    );
    projects
        .run_all(ids.into_iter().map(|id| GetProject { id }).collect())
        .await
}

fn main() {
    // The stores behind the page's `TauriPersistence`. Keep a clone for the app's own Rust.
    let cache = BackingPersistence::memory();
    tauri::async_runtime::block_on(project_titles(&cache, vec!["AANobbMI".into()]));
    // `rsfx_platform_tauri::init(server())` with the defaults, or the `Builder` to change them.
    let rsfx = rsfx_platform_tauri::Builder::new(server())
        .persistence(cache)
        // The store behind the page's `TauriKeyValueStore`. `KeyValueStore::sql` keeps it on disk.
        .key_value_store(KeyValueStore::memory())
        // The localhost port that serves a dev browser tab, in debug builds only. 0 picks a free
        // one, which apps sharing one dev server each need.
        .dev_port(1430)
        // A second launch hands its arguments to this one, as `AppEvents.openedAgain`.
        .single_instance(true)
        // `TauriSocket.make("core/3")` in the page opens this, with the path "3". Any tokio byte
        // stream works, such as a TLS tunnel to a server only Rust can reach.
        .socket("core", |request: SocketRequest| async move {
            tokio::net::TcpStream::connect(format!("core-{}.internal:7000", request.path)).await
        })
        // The `host:port`s `TauriSocket.makeNet` may reach. None by default.
        .net(["example.com:443"])
        .build();
    tauri::Builder::default()
        // `Dialog` and `Opener` use the app's own dialog and opener plugins.
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(rsfx)
        .run(tauri::generate_context!())
        .expect("the app runs");
}
