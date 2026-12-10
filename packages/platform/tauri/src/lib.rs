//! rsfx for Tauri apps, as `@effect/platform-node` is Effect for Node: the Tauri window as an
//! Effect platform. Its TypeScript half is `@rsfx/platform-tauri`, whose `TauriServices.layer`
//! gives the window Effect's own `FileSystem` and `HttpClient`, and small services for dialogs,
//! opening links, the window and app events, all done here in Rust.
//!
//! ```ignore
//! tauri::Builder::default()
//!     .plugin(rsfx_platform_tauri::init(app_server))
//!     .run(tauri::generate_context!())
//! ```
//!
//! The window's capability lists `"rsfx:default"`. Everything between the UI and the app's Rust
//! is Effect RPC over one Tauri command and one channel ([`tauri_rpc_server`]). In debug builds
//! the same RPC is also served on a localhost websocket, so the dev URL works in a browser tab at
//! the same time as the window. Files and images are served by the `rsfx` URI scheme.
//!
//! It is its own Cargo workspace, so building rsfx never builds Tauri.

#[cfg(debug_assertions)]
mod dev_server;
pub mod services;
mod tauri_rpc_server;
mod tauri_rpcs;
mod tauri_services;

use rsfx::rpc::RpcServer;
use tauri::Runtime;
use tauri::plugin::Plugin;

pub use tauri_rpc_server::CallerWindow;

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
}

impl Builder {
    pub fn new(app_server: RpcServer) -> Self {
        Self {
            app_server,
            dev_port: DEV_PORT,
            single_instance: true,
            deep_links: true,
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

    pub fn build<R: Runtime>(self) -> impl Plugin<R> {
        tauri_rpc_server::plugin(self)
    }
}
