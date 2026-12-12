//! @title The app's Rust
//!
//! The app's own RPC group, imported from TypeScript and served to its windows by the `rsfx`
//! plugin, next to the services behind `TauriServices.layer`. No Tauri command, no `invoke`.
//! These guide examples use the sample app's contract, `SampleRpcs`.
use std::time::Duration;

use futures_util::stream;
use rsfx::import;
use rsfx::persistence::BackingPersistence;
use rsfx::rpc::{RpcContext, RpcServer};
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

/// The app's own Rust filling the page's cache: the entry `TauriPersistence` reads for
/// `new GetProject({ id })`, the `Exit` as Effect stores it.
fn remember_title(cache: &BackingPersistence, id: &str, title: &str) {
    let found = rsfx::Exit::<String, String>::succeed(title.to_owned());
    let projects = cache.make("projects");
    let ttl = Some(Duration::from_secs(300));
    projects
        .set_exit(format!("GetProject:{id}"), &found, ttl)
        .expect("a String encodes");
}

fn main() {
    // The stores behind the page's `TauriPersistence`. Keep a clone for the app's own Rust.
    let cache = BackingPersistence::memory();
    remember_title(&cache, "AANobbMI", "Sodium");
    // `rsfx_platform_tauri::init(server())` with the defaults, or the `Builder` to change them.
    let rsfx = rsfx_platform_tauri::Builder::new(server())
        .persistence(cache)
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
