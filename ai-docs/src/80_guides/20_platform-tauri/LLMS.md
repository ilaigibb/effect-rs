# Tauri apps with @rsfx/platform-tauri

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

## The app's Rust

The app's own RPC group, imported from TypeScript and served to its windows by the `rsfx`
plugin, next to the services behind `TauriServices.layer`. No Tauri command, no `invoke`.
These guide examples use the sample app's contract, `SampleRpcs`.

```rust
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
```

## The page

Provide `TauriServices.layer` once. The page then uses Effect's own `FileSystem` and
`HttpClient`, done in Rust, and calls the app's RPC group with a plain `RpcClient`.

```ts
import { Dialog, TauriServices } from "@rsfx/platform-tauri";
import { SampleRpcs } from "@rsfx/platform-tauri-sample/contract";
import { Context, Effect, FileSystem, Layer, Stream } from "effect";
import { HttpClient } from "effect/http";
import { RpcClient } from "effect/rpc";

// The app's Rust, as a service: `TauriServices.layer` provides the `RpcClient.Protocol`.
export class AppRust extends Context.Service<AppRust>()("app/AppRust", {
  make: RpcClient.make(SampleRpcs),
}) {
  static readonly layer = Layer.effect(this, this.make);
}

const program = Effect.gen(function* () {
  const rust = yield* AppRust;
  const fs = yield* FileSystem.FileSystem;
  const dialog = yield* Dialog.Dialog;

  const greeting = yield* rust.Greet({ name: "Effect" });
  yield* Effect.log(greeting);

  // A stream from Rust. Interrupting this fiber drops the Rust stream.
  yield* rust.Ticks().pipe(
    Stream.runForEach((tick) => Effect.log(`tick ${tick}`)),
    Effect.forkScoped,
  );

  // Effect's `FileSystem`, done by Rust with the app's file access.
  const folder = yield* dialog.openDirectory({ title: "List a folder" });
  if (folder !== undefined) {
    const names = yield* fs.readDirectory(folder);
    yield* Effect.log(`${names.length} entries in ${folder}`);
  }

  // Effect's `HttpClient`, done by Rust: no CORS.
  const response = yield* HttpClient.get("https://example.com/");
  yield* Effect.log(`example.com answered ${response.status}`);
  return yield* Effect.never;
});

program.pipe(
  Effect.scoped,
  Effect.provide(AppRust.layer.pipe(Layer.provideMerge(TauriServices.layer))),
  Effect.runFork,
);
```

## Sockets to what only Rust reaches

`TauriSocket` is an Effect `Socket` to a byte stream the app's Rust opens with
`Builder::socket`, such as a tunnel to a server the page can't reach itself. An `RpcClient`
over it is an ordinary Effect client, so a web build swaps the transport by changing only the
layer. Bytes cross as binary. In the window, Rust stops reading once 1 MiB waits unacked by
the page; a dev browser tab has no such limit.

```ts
import { TauriSocket } from "@rsfx/platform-tauri";
import { SampleRpcs } from "@rsfx/platform-tauri-sample/contract";
import { Effect, Layer } from "effect";
import { RpcClient, RpcSerialization } from "effect/rpc";

// The opener Rust registered as "core" gets "3", and the calling window.
const coreProtocol = (core: number) =>
  RpcClient.layerProtocolSocket({ retryTransientErrors: true }).pipe(
    // Each read opens a new stream, so the client reconnects when one drops.
    Layer.provide(TauriSocket.layer(`core/${core}`)),
    // A byte stream has no messages of its own, so the serialization frames them.
    Layer.provide(RpcSerialization.layerNdjson),
  );

export const greetCore = Effect.gen(function* () {
  const core = yield* RpcClient.make(SampleRpcs);
  return yield* core.Greet({ name: "page" });
}).pipe(Effect.scoped, Effect.provide(coreProtocol(3)));

// TCP from Rust, as `NodeSocket.layerNet`, to a `host:port` the app lists with `Builder::net`.
export const exampleCom = TauriSocket.layerNet({ host: "example.com", port: 443 });
```

## A cache in the app's Rust

`TauriPersistence.layerMemory` is Effect's `Persistence` with its stores in the app's Rust,
not the page. `RequestResolver.persisted` works on it unchanged, the cache outlives
the webview (an app that destroys it on minimize finds its answers when it opens again), and
the app's Rust reads and writes the same entries by store id and primary key, through
`rsfx::persistence::Persistence` and `rsfx::request_resolver::persisted`. Entries expire on
the page's `Clock`. They are in memory unless the app passes a `BackingPersistence::sql` to
`Builder::persistence`.

```ts
import { TauriPersistence } from "@rsfx/platform-tauri";
import { Effect, RequestResolver, Schema } from "effect";
import { Persistable } from "effect/persistence";

class GetProject extends Persistable.Class<{ payload: { id: string } }>()("GetProject", {
  // The key Rust's `PrimaryKey` for its `GetProject` gives too.
  primaryKey: ({ id }) => `GetProject:${id}`,
  // The project's title.
  success: Schema.String,
}) {}

export const getProject = (id: string) =>
  Effect.gen(function* () {
    // Asks Modrinth, in a real app. A fresh entry in the store answers without asking.
    const resolver = yield* RequestResolver.fromFunction<GetProject>(
      ({ request }) => `Project ${request.id}`,
    ).pipe(RequestResolver.persisted({ storeId: "projects", timeToLive: () => "5 minutes" }));
    return yield* Effect.request(new GetProject({ id }), resolver);
  }).pipe(Effect.scoped, Effect.provide(TauriPersistence.layerMemory));
```

## More examples

- **[Windows, app events, links and local files](./10_windows-and-events.ts)**:
  `AppWindow` is the calling window, `AppEvents` the app's deep links and second launches, and
  `Opener` and `FileUrls` hand links and files to the system and the page.
- **[Running the page in a dev browser tab](./20_vite-config.ts)**:
  In debug builds the plugin also serves the same RPC on `127.0.0.1:1430`, so the dev URL
  works in a browser tab next to the window. The Vite plugin puts each run's secret in the page,
  so only pages from your dev server can connect. Several apps can share one dev server: give
  each its own `devUrl` host, such as `http://alice.localhost:1420`, and its own carrier port
  with `.dev_port(0)` on its `Builder`, then open its tab there.
  Release builds have none of this.
