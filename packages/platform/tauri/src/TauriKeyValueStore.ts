// Effect's `KeyValueStore` in the Tauri window, answered by the store the app hands the plugin with
// `Builder::key_value_store`: memory unless the app gives it `KeyValueStore::sql`. Entries outlive
// the webview, and the app's Rust reads and writes the same ones.
import { Effect, Layer } from "effect";
import { KeyValueStore } from "effect/persistence";
import type { RpcClientError } from "effect/rpc";
import * as PlatformClient from "./internal/platformClient.ts";

type Failure = { readonly message: string; readonly method: string; readonly key: string | null };

const toError = ({ message, method, key }: Failure) =>
	new KeyValueStore.KeyValueStoreError({ message, method, ...(key === null ? {} : { key }) });

/** Maps the store's failures to Effect's error; losing the app's Rust is a defect. */
const call = <A>(effect: Effect.Effect<A, Failure | RpcClientError.RpcClientError>) =>
	Effect.mapError(PlatformClient.dieOnTransport(effect), toError);

const orUndefined = <A>(value: A | null) => (value === null ? undefined : value);

/** `KeyValueStore` over the plugin. */
export const make = Effect.gen(function* () {
	const client = yield* PlatformClient.PlatformClient;
	return KeyValueStore.make({
		get: (key) => Effect.map(call(client["KeyValueStore.get"]({ key })), orUndefined),
		getUint8Array: (key) =>
			Effect.map(call(client["KeyValueStore.getUint8Array"]({ key })), orUndefined),
		set: (key, value) =>
			call(
				typeof value === "string"
					? client["KeyValueStore.set"]({ key, value })
					: client["KeyValueStore.setUint8Array"]({ key, value }),
			),
		remove: (key) => call(client["KeyValueStore.remove"]({ key })),
		clear: call(client["KeyValueStore.clear"]()),
		clearPrefix: (prefix) => call(client["KeyValueStore.clearPrefix"]({ prefix })),
		size: call(client["KeyValueStore.size"]()),
		keys: call(client["KeyValueStore.keys"]()),
	});
});

/** `KeyValueStore` with its entries in the app's Rust store. */
export const layer: Layer.Layer<KeyValueStore.KeyValueStore, RpcClientError.RpcClientError> =
	Layer.effect(KeyValueStore.KeyValueStore)(make).pipe(Layer.provide(PlatformClient.layerLive));
