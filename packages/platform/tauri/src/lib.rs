//! rsfx for Tauri apps, as `@effect/platform-node` is Effect for Node: the Tauri window as an
//! Effect platform. Its TypeScript half is `@rsfx/platform-tauri`, whose `TauriServices.layer`
//! gives the window Effect's own `FileSystem` and `HttpClient`, and small services for dialogs,
//! opening links, the window and app events, all done here in Rust.
//!
//! ```ignore
//! tauri::Builder::default()
//!     .plugin(tauri_plugin_dialog::init())
//!     .plugin(tauri_plugin_opener::init())
//!     .plugin(rsfx_platform_tauri::init(app_server))
//!     .run(tauri::generate_context!())
//! ```
//!
//! The window's capability lists `"rsfx:default"`. Everything between the UI and the app's Rust
//! is Effect RPC over one Tauri command and one channel ([`tauri_rpc_server`]). In debug builds
//! the same RPC is also served on a localhost websocket, so the dev URL works in a browser tab at
//! the same time as the window. Files and images are served by the `rsfx` URI scheme.
//!
//! The page's `TauriSocket` is an Effect `Socket` to a byte stream the app opens here, with
//! [`Builder::socket`], such as a tunnel to a server only Rust can reach ([`tauri_socket`]).
//!
//! The page's `TauriPersistence` keeps Effect's `Persistence` stores here, in the app, so a cache
//! outlives the webview and the app's Rust reads and writes the same entries. They are in memory
//! unless the app gives it a `BackingPersistence::sql` ([`Builder::persistence`]).
//!
//! The page's `TauriKeyValueStore` is Effect's `KeyValueStore` on the app's
//! [`KeyValueStore`](rsfx::persistence::KeyValueStore), which the app can keep on disk
//! ([`Builder::key_value_store`]).
//!
//! It is its own Cargo workspace, so building rsfx never builds Tauri.

#[cfg(debug_assertions)]
mod dev_server;
pub mod services;
mod tauri_rpc_server;
mod tauri_rpcs;
mod tauri_services;
mod tauri_socket;

use std::future::Future;

use rsfx::persistence::{BackingPersistence, KeyValueStore};
use rsfx::rpc::RpcServer;
use tauri::Runtime;
use tauri::plugin::Plugin;
use tokio::io::{AsyncRead, AsyncWrite};

pub use tauri_rpc_server::CallerWindow;
pub use tauri_socket::SocketRequest;

/// The dev server's port, unless [`Builder::dev_port`] moves it.
pub const DEV_PORT: u16 = 1430;

/// The plugin `rsfx`, serving `app_server` to the app's windows next to this crate's services.
pub fn init<R: Runtime>(app_server: RpcServer) -> impl Plugin<R> {
    Builder::new(app_server).build()
}

/// Configures the plugin before [`build`](Builder::build).
pub struct Builder {
    app_server: RpcServer,
    dev_port: u16,
    single_instance: bool,
    deep_links: bool,
    openers: tauri_socket::Openers,
    persistence: BackingPersistence,
    key_value_store: KeyValueStore,
}

impl Builder {
    pub fn new(app_server: RpcServer) -> Self {
        Self {
            app_server,
            dev_port: DEV_PORT,
            single_instance: true,
            deep_links: true,
            openers: Default::default(),
            persistence: BackingPersistence::memory(),
            key_value_store: KeyValueStore::memory(),
        }
    }

    /// Moves the dev server. The dev page learns the port by itself; 0 picks a free one.
    pub fn dev_port(mut self, port: u16) -> Self {
        self.dev_port = port;
        self
    }

    /// Whether a second launch hands its arguments to the running app and exits, as
    /// `AppEvents.openedAgain`. On by default.
    pub fn single_instance(mut self, enabled: bool) -> Self {
        self.single_instance = enabled;
        self
    }

    /// Whether the app receives the deep links its `plugins.deep-link` config registers, as
    /// `AppEvents.deepLinks`. On by default.
    pub fn deep_links(mut self, enabled: bool) -> Self {
        self.deep_links = enabled;
        self
    }

    /// Lets the page open `TauriSocket.make(name)` for any name whose first segment is `name`:
    /// `open` gets the rest, and the window, and returns the stream the socket reads and writes.
    /// Its error is the page's `SocketOpenError`.
    ///
    /// ```ignore
    /// .socket("core", |request| async move { tunnel::connect(&request.path).await })
    /// ```
    pub fn socket<F, Fut, S, E>(mut self, name: &str, open: F) -> Self
    where
        F: Fn(SocketRequest) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<S, E>> + Send + 'static,
        S: AsyncRead + AsyncWrite + Send + 'static,
        E: std::fmt::Display,
    {
        self.openers.add(name, open);
        self
    }

    /// The `host:port`s the page may reach over TCP with `TauriSocket.makeNet`. None by default.
    pub fn net(mut self, hosts: impl IntoIterator<Item = impl Into<String>>) -> Self {
        for host in hosts {
            self.openers.allow_net(host.into());
        }
        self
    }

    /// The stores behind the page's `TauriPersistence`, so the app's Rust shares them: pass a
    /// clone of `persistence` and keep one. Without this the plugin makes its own, which
    /// `app.state::<BackingPersistence>()` also reaches.
    pub fn persistence(mut self, persistence: BackingPersistence) -> Self {
        self.persistence = persistence;
        self
    }

    /// The store behind the page's `TauriKeyValueStore`, such as `KeyValueStore::sql` on the
    /// app's database so it outlives the app. Without this it is in memory, lost on exit.
    pub fn key_value_store(mut self, store: KeyValueStore) -> Self {
        self.key_value_store = store;
        self
    }

    pub fn build<R: Runtime>(self) -> impl Plugin<R> {
        tauri_rpc_server::plugin(self)
    }
}
