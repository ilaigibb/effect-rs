# Tauri apps with @rsfx/platform-tauri

`rsfx-platform-tauri` makes a Tauri window an Effect platform, as
`@effect/platform-node` makes Node one. The app's Rust serves its RPC group over
Tauri's IPC, and the page provides `TauriServices.layer` and uses Effect's own
services. You write no Tauri command and no `invoke`. The
[sample app](../../../../packages/platform/tauri/sample) is all of this, working.

Add the crate and `@rsfx/platform-tauri` at rsfx's version, then grant the
plugin to your windows in a capability:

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

Not yet: mobile, file watching, and bytes as binary. Files and HTTP bodies cross
as base64 inside JSON.

## The app's Rust

The app's own RPC group, imported from TypeScript and served to its windows by the `rsfx`
plugin, next to the services behind `TauriServices.layer`. No Tauri command, no `invoke`.
These guide examples use the sample app's contract, `SampleRpcs`.

```rust
use std::time::Duration;

use futures_util::stream;
use rsfx::import;
use rsfx::rpc::{RpcContext, RpcServer};
use rsfx_platform_tauri::CallerWindow;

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

fn main() {
    // `rsfx_platform_tauri::init(server())` with the defaults, or the `Builder` to change them.
    let rsfx = rsfx_platform_tauri::Builder::new(server())
        // The localhost port that serves a dev browser tab, in debug builds only.
        .dev_port(1430)
        // A second launch hands its arguments to this one, as `AppEvents.openedAgain`.
        .single_instance(true)
        .build();
    tauri::Builder::default()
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

## More examples

- **[Windows, app events, links and local files](./10_windows-and-events.ts)**:
  `AppWindow` is the calling window, `AppEvents` the app's deep links and second launches, and
  `Opener` and `FileUrls` hand links and files to the system and the page.
- **[Running the page in a dev browser tab](./20_vite-config.ts)**:
  In debug builds the plugin also serves the same RPC on `127.0.0.1:1430`, so the dev URL
  works in a browser tab next to the window. The Vite plugin puts each run's secret in the page,
  so only pages from your dev server can connect. Release builds have none of this.
