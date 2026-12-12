// Effect's `Persistence` in the Tauri window, with its stores in the app's Rust memory rather than
// the page's: a cache outlives the webview, and the app's Rust reads and writes the same entries
// through `rsfx::persistence::BackingPersistence`. Memory only; nothing reaches the disk.
import { Array as Arr, type Duration, Effect, Layer, Predicate } from "effect";
import { Persistence } from "effect/persistence";
import type { RpcClientError } from "effect/rpc";
import * as PlatformClient from "./internal/platformClient.ts";

/** `BackingPersistence` over the plugin, as `Persistence.layerBackingMemory` is in the page. */
export const make = Effect.gen(function* () {
  const client = yield* PlatformClient.PlatformClient;
  return Persistence.BackingPersistence.of({
    make: (storeId) =>
      Effect.clockWith((clock) => {
        const getMany = (keys: Arr.NonEmptyReadonlyArray<string>) =>
          PlatformClient.dieOnTransport(
            client["Persistence.getMany"]({
              storeId,
              keys,
              now: clock.currentTimeMillisUnsafe(),
            }),
          ).pipe(
            Effect.map((values) =>
              Arr.map(keys, (_, i) => (Predicate.isObject(values[i]) ? values[i] : undefined)),
            ),
          );
        const setMany = (
          entries: ReadonlyArray<readonly [string, object, Duration.Duration | undefined]>,
        ) =>
          PlatformClient.dieOnTransport(
            client["Persistence.setMany"]({
              storeId,
              entries: entries.map(([key, value, ttl]) => ({
                key,
                value,
                expires: Persistence.unsafeTtlToExpires(clock, ttl),
              })),
            }),
          );
        return Effect.succeed<Persistence.BackingPersistenceStore>({
          get: (key) => Effect.map(getMany([key]), Arr.headNonEmpty),
          getMany,
          set: (key, value, ttl) => setMany([[key, value, ttl]]),
          setMany,
          remove: (key) =>
            PlatformClient.dieOnTransport(client["Persistence.remove"]({ storeId, key })),
          clear: PlatformClient.dieOnTransport(client["Persistence.clear"]({ storeId })),
        });
      }),
  });
});

/** `BackingPersistence` with its stores in the app's Rust memory. */
export const layerBackingMemory: Layer.Layer<
  Persistence.BackingPersistence,
  RpcClientError.RpcClientError
> = Layer.effect(Persistence.BackingPersistence)(make).pipe(
  Layer.provide(PlatformClient.layerLive),
);

/**
 * `Persistence` with its stores in the app's Rust memory, for `RequestResolver.persisted`. Entries
 * survive the webview being destroyed, and expire on the page's `Clock`.
 */
export const layerMemory: Layer.Layer<Persistence.Persistence, RpcClientError.RpcClientError> =
  Persistence.layer.pipe(Layer.provide(layerBackingMemory));
