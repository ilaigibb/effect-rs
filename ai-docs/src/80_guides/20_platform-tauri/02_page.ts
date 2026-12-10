/**
 * @title The page
 *
 * Provide `TauriServices.layer` once. The page then uses Effect's own `FileSystem` and
 * `HttpClient`, done in Rust, and calls the app's RPC group with a plain `RpcClient`.
 */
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
