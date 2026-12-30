// Effect's `Persistence` in the Tauri window, with its stores in the app's Rust rather than the
// page: a cache outlives the webview, and the app's Rust reads and writes the same entries through
// the `rsfx::persistence::BackingPersistence` it gives `Builder::persistence`, in memory unless
// that is a `BackingPersistence::sql`.
import { Array as Arr, type Duration, Effect, Layer } from "effect";
import { Persistence } from "effect/persistence";
import type { RpcClientError } from "effect/rpc";
import * as PlatformClient from "./internal/platformClient.ts";

/** Maps the store's failures to Effect's error; losing the app's Rust is a defect. */
const call = <A>(
  effect: Effect.Effect<A, { readonly message: string } | RpcClientError.RpcClientError>,
) =>
  Effect.mapError(
    PlatformClient.dieOnTransport(effect),
    ({ message }) => new Persistence.PersistenceError({ message }),
  );

/** A stored value: any JSON object or array. A missing entry arrives as null. */
const asStored = (value: unknown) =>
  typeof value === "object" && value !== null ? value : undefined;

/** `BackingPersistence` over the plugin, as `Persistence.layerBackingMemory` is in the page. */
export const make = Effect.gen(function* () {
  const client = yield* PlatformClient.PlatformClient;
  return Persistence.BackingPersistence.of({
    make: (storeId) =>
      Effect.clockWith((clock) => {
        // The clock is read when each call runs, not when it is built, as Effect's stores do.
        const getMany = (keys: Arr.NonEmptyReadonlyArray<string>) =>
          Effect.suspend(() =>
            client["Persistence.getMany"]({ storeId, keys, now: clock.currentTimeMillisUnsafe() }),
          ).pipe(
            call,
            Effect.map((values) => Arr.map(keys, (_, i) => asStored(values[i]))),
          );
        const setMany = (
          entries: ReadonlyArray<readonly [string, object, Duration.Duration | undefined]>,
        ) =>
          call(
            Effect.suspend(() =>
              client["Persistence.setMany"]({
                storeId,
                entries: entries.map(([key, value, ttl]) => ({
                  key,
                  value,
                  expires: Persistence.unsafeTtlToExpires(clock, ttl),
                })),
              }),
            ),
          );
        return Effect.succeed<Persistence.BackingPersistenceStore>({
          get: (key) => Effect.map(getMany([key]), Arr.headNonEmpty),
          getMany,
          set: (key, value, ttl) => setMany([[key, value, ttl]]),
          setMany,
          remove: (key) => call(client["Persistence.remove"]({ storeId, key })),
          clear: call(client["Persistence.clear"]({ storeId })),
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
