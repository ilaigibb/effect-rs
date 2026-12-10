# Build a Tauri app

`rsfx-platform-tauri` makes the Tauri window an Effect platform, as `@effect/platform-node` makes Node one. The page provides `TauriServices.layer` once and then uses Effect's own `FileSystem` and `HttpClient`, a few small services, and your app's RPC group, all served by your Rust. You write no Tauri command and no `invoke`.

The sample app in [`packages/platform-tauri/sample`](../../packages/platform-tauri/sample) is all of this, working.

## Rust

```rust
use rsfx::import;
use rsfx::rpc::RpcServer;

import!({ AppRpcs } from "@acme/contracts");

fn main() {
    let server = RpcServer::builder::<AppRpcs>()
        // .handle(...) for each RPC
        .build()
        .expect("a handler for each RPC");
    tauri::Builder::default()
        .plugin(rsfx_platform_tauri::init(server))
        .run(tauri::generate_context!())
        .expect("the app runs");
}
```

Grant the plugin to your windows in a capability:

```json
{ "identifier": "default", "windows": ["main"], "permissions": ["rsfx:default"] }
```

A handler learns which window called it from `rsfx_platform_tauri::CallerWindow` in `context.client()`. A dev browser tab has none.

## TypeScript

```ts
import { TauriServices } from "@rsfx/platform-tauri";
import { RpcClient } from "effect/rpc";

const program = Effect.gen(function* () {
  const fs = yield* FileSystem.FileSystem;
  const rust = yield* RpcClient.make(AppRpcs);
  // ...
});

program.pipe(Effect.scoped, Effect.provide(TauriServices.layer), Effect.runFork);
```

`TauriServices.layer` gives:

| Service                    | What it is                                                                 |
| -------------------------- | -------------------------------------------------------------------------- |
| `FileSystem`, `HttpClient` | Effect's own, done in Rust. HTTP has no CORS. `FileSystem.watch` fails.    |
| `Dialog`, `Opener`         | File and message dialogs, and opening web links and files with the system. |
| `AppWindow`                | The calling window: its state, events, and controls.                       |
| `AppEvents`                | Deep links and second launches, as streams.                                |
| `FileUrls`                 | A URL for a local file, for `<img src>` and the like. Ranges work.         |
| `RpcClient.Protocol`       | For `RpcClient.make` of your app's group.                                  |

## Dev in a browser tab

Add the Vite plugin, and the page also works in a browser tab of the dev URL, at the same time as the window:

```ts
import { rsfxTauri } from "@rsfx/platform-tauri/vite";

export default defineConfig({ plugins: [rsfxTauri()] });
```

In debug builds the plugin serves the same RPC on `127.0.0.1:1430` (`Builder::dev_port` moves it). Only pages from your dev server can connect: each run makes a new secret, which the Vite plugin puts in the page. Release builds have none of this.

## Not yet

Mobile, file watching, and bytes as binary: files and HTTP bodies cross as base64 inside JSON.
