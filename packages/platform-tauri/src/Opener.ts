// Opens links and files with the system's default app, from the app's Rust.
import { Context, Data, Effect, Layer } from "effect";
import type { RpcClientError } from "effect/rpc";
import { dieOnTransport, PlatformClient } from "./internal/platformClient.ts";

export class OpenerError extends Data.TaggedError("OpenerError")<{
  readonly message: string;
}> {}

export class Opener extends Context.Service<
  Opener,
  {
    /** Opens a URL in the default browser, or the app registered for its scheme. */
    readonly openUrl: (url: string | URL) => Effect.Effect<void, OpenerError>;
    /** Opens a file or folder with its default app. */
    readonly openPath: (path: string) => Effect.Effect<void, OpenerError>;
    /** Shows a file or folder in the system's file manager. */
    readonly revealItemInDir: (path: string) => Effect.Effect<void, OpenerError>;
  }
>()("@rsfx/platform-tauri/Opener") {}

export const make = Effect.gen(function* () {
  const client = yield* PlatformClient;
  const run = <E extends { readonly description: string }>(
    effect: Effect.Effect<void, E | RpcClientError.RpcClientError>,
  ) =>
    effect.pipe(
      dieOnTransport,
      Effect.mapError((failure) => new OpenerError({ message: failure.description })),
    );
  return Opener.of({
    openUrl: (url) => run(client["Opener.openUrl"]({ url: String(url) })),
    openPath: (path) => run(client["Opener.openPath"]({ path })),
    revealItemInDir: (path) => run(client["Opener.revealItemInDir"]({ path })),
  });
});

export const layer: Layer.Layer<Opener, never, PlatformClient> = Layer.effect(Opener)(make);
