# Tauri

`rsfx-platform-tauri` (Rust) and `@rsfx/platform-tauri` (TypeScript) make the Tauri window an Effect platform. These are the decisions that span both halves.

## One command, two servers

Everything between the page and Rust is Effect RPC: the `connect`, `send` and `disconnect` commands of the plugin, with replies on one Tauri `Channel` per connection. The plugin hosts two `RpcServer`s, because a server serves one group: `app` (the user's) and `platform` (the services behind `FileSystem`, `HttpClient` and the rest). A connection names its server.

A connection belongs to the webview that opened it, and only the app's own pages connect. Without these, a page could drive another window's connection, and a window showing an outside site, such as a sign-in page, would reach the app's Rust.

## Sockets carry raw bytes

`TauriSocket` is an Effect `Socket` to a byte stream the app's Rust opens, so a page can reach what only Rust can, such as Amberite's tunnel to a Core, with a plain `RpcClient`. The page names a stream and Rust picks the opener by the name's first segment; it cannot name anything Rust did not register, and `net` reaches only the hosts the app lists.

Bytes never cross as JSON. Rust sends them down a Tauri `Channel` as raw bodies, which reach the page as ArrayBuffers, and ends the stream with one JSON message. The page writes raw `invoke` bodies with the socket's id in a header, and keeps one write in flight, because separate invokes can finish out of order. A socket follows a connection's ownership rules: its webview's alone, opened only by app pages, and closed on page load or window destroy. Its slot is taken before the opener runs, so these also cancel an open still under way, and removing the slot stops a write the stream holds rather than waiting for it.

A `Channel` has no backpressure, so without flow control a fast remote fills the page's memory. Rust takes credit per byte read from a 1 MiB window before sending, and the page gives it back with `socket_ack` once its reader has taken everything that arrived and at least 256 KiB is unacked. That moment is the `pull` of a `ReadableStream` with no high-water mark, which runs only when the reader waits on an empty queue. The dev tab's websocket has no flow control: a browser reads all it gets.

## Persistence lives in the app, on the caller's clock

`TauriPersistence` is Effect's `BackingPersistence` over the platform server, with the stores in [`rsfx::persistence`](../../packages/effect/core/src/persistence.rs) inside the plugin, not the page, in memory or in SQLite. A store belongs to the app, never a connection, so it outlives every webview, and the app's Rust holds the same `BackingPersistence` through `Builder::persistence`. The page sends absolute expiry times and its own `now`, as Effect's SQL and key-value stores compute both from the caller's `Clock`. Rust reads with `rsfx::clock`. Both are wall-clock milliseconds, and a page on a `TestClock` sees expiry follow it.

## The platform RPCs are a wire, written twice

The platform's RPC group is TypeScript in [`internal/tauriRpcs.ts`](../../packages/platform/tauri/src/internal/tauriRpcs.ts) and Rust by hand in [`tauri_rpcs.rs`](../../packages/platform/tauri/src/tauri_rpcs.rs). `import!` can't generate it: rsfx generates only the imports of the app's own workspace, and the plugin is a dependency. So it is treated like `rsfx::rpc`'s messages: internal on both sides, never seen by users, and held together by tests that run Effect's `NodeFileSystem` and `FetchHttpClient` and the window's on the same programs. Once rsfx can ship a library's imports, it should be imported instead.

## The dev carrier

In debug builds, a localhost websocket serves the same two servers to a browser tab of the dev URL. Browsers don't apply CORS to websockets, so any site the user visits, or another user of the machine, could otherwise drive the app's Rust. The carrier listens on `127.0.0.1` only, and takes a socket only with this run's random secret and the `Origin` of a dev page: the dev URL's, or another `*.localhost` on its port, which browsers resolve to this machine and so to the same dev server. The secret reaches the tab through a file in a folder only the user can read, named by the dev URL's port and host. `rsfxTauri()` gives each page the file for the host it was asked on, so apps with their own dev hosts (`alice.localhost`, `bob.localhost`) share one dev server, each tab reaching its own app. File URLs for tabs carry the secret in their path. The `Origin` check keeps out browsers only; the user's own programs can read the secret, as they can already do anything the user can. The module is `#[cfg(debug_assertions)]`.

Files, through the `rsfx` scheme or the dev route, are served with a sandboxing CSP: an SVG or HTML file opened as a page runs no script that could read other files from the same origin.

`TauriServices` picks the carrier once at startup: Tauri's IPC when the page runs in a Tauri webview, else the dev socket, else it fails with a message naming the Vite plugin.

## Tauri's plugins

The services use the official dialog, opener, deep-link and single-instance plugins through their Rust APIs only; no capability grants their commands. Tauri holds its plugin store while a plugin sets up, so the `rsfx` plugin can't register others then without deadlocking. It wraps deep-link and single-instance instead and runs their setup and events itself. Dialog and opener are the app's to add: apps often use them directly too, and a second copy set up inside `rsfx` would run twice. The plugin checks for them once the app is ready, so a missing one fails at startup.
