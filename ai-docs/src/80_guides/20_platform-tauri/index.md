---
title: "Tauri apps with @rsfx/platform-tauri"
description: "The window as an Effect platform: setup and capabilities, TauriServices, the dev browser tab, windows and app events, and what is native or done in Rust."
---

`rsfx-platform-tauri` makes a Tauri window an Effect platform, as
`@effect/platform-node` makes Node one. The app's Rust serves its RPC group over
Tauri's IPC, and the page provides `TauriServices.layer` and uses Effect's own
services. You write no Tauri command and no `invoke`. The
[sample app](../../../../packages/platform/tauri/sample) is all of this, working.

Add the crate and `@rsfx/platform-tauri` at rsfx's version, and the
`tauri-plugin-dialog` and `tauri-plugin-opener` crates, whose plugins the app
adds next to `rsfx` for `Dialog` and `Opener`. Then grant the plugin to your
windows in a capability:

```json
{ "identifier": "default", "windows": ["main"], "permissions": ["rsfx:default"] }
```

`TauriServices.layer` gives the page these services. Each is done in Rust,
through Tauri's plugins where one exists, so the page needs no other capability.

| Service                    | What it is                                                                 |
| -------------------------- | -------------------------------------------------------------------------- |
| `FileSystem`, `HttpClient` | Effect's own, done in Rust. HTTP has no CORS. `FileSystem.watch` fails.    |
| `Dialog`, `Opener`         | File and message dialogs, and opening web links and files with the system. |
| `AppWindow`                | The calling window: its state, events, and controls.                       |
| `AppEvents`                | Deep links and second launches, as streams.                                |
| `FileUrls`                 | A URL for a local file, for `<img src>` and the like. Ranges work.         |
| `RpcClient.Protocol`       | For `RpcClient.make` of your app's group.                                  |

What runs where: the page talks to Rust over Tauri's native IPC in the window,
and over a localhost websocket only in a dev browser tab. Everything behind the
services runs in the app's Rust process: HTTP on reqwest, files on tokio, and
dialogs, opening, deep links and second launches through the Rust APIs of
Tauri's official plugins. The page never calls a Tauri plugin's JavaScript.

`TauriSocket` is not in the layer: like `NodeSocket.layerNet`, a socket is per
target. It reaches byte streams the app's Rust opens, so the page can talk to a
server only Rust can reach with a plain `RpcClient`.

`TauriPersistence` is not in the layer either: as with Effect's `Persistence`,
the app picks where its stores live. `TauriPersistence.layerMemory` keeps them
in the app's Rust, so a cache outlives the webview and the app's Rust shares it
through the `BackingPersistence` it passes to `Builder::persistence`: memory by
default, or `BackingPersistence::sql` to keep it across restarts.

`TauriKeyValueStore.layer` is Effect's `KeyValueStore`, answered by the store
the app passes to `Builder::key_value_store`: memory by default, or
`KeyValueStore::sql` on the app's SQLite database to keep it across restarts.

Not yet: mobile, and file watching. Files and HTTP bodies cross as base64 inside
JSON; only sockets carry raw bytes.
