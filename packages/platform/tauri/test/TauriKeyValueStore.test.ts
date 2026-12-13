// `TauriKeyValueStore.layer` under real Effect, against the plugin in a mock Tauri app: Effect's own
// `KeyValueStore` suite, and entries that outlive the page that wrote them.
import { Effect } from "effect";
import { KeyValueStore } from "effect/persistence";
import { afterAll, afterEach, beforeAll, describe, expect, it } from "vite-plus/test";
import { TauriKeyValueStore } from "../src/index.ts";
import { type MockApp, startTauri } from "./mockApp.ts";

let tauri: MockApp | undefined;

beforeAll(async () => {
	tauri = await startTauri({ ipc: true });
}, 300_000);

afterAll(() => tauri?.stop());

/** Runs `program` on a connection of its own, closed when it ends, as a page's would be. */
const page = <A, E>(program: Effect.Effect<A, E, KeyValueStore.KeyValueStore>) =>
	Effect.runPromise(Effect.provide(program, TauriKeyValueStore.layer));

const store = Effect.gen(function* () {
	return yield* KeyValueStore.KeyValueStore;
});

describe("TauriKeyValueStore", () => {
	afterEach(() => page(Effect.flatMap(store, (kv) => kv.clear)));

	it("sets and gets", async () => {
		const [value, size] = await page(
			Effect.gen(function* () {
				const kv = yield* store;
				yield* kv.set("/foo/bar", "bar");
				return [yield* kv.get("/foo/bar"), yield* kv.size] as const;
			}),
		);
		expect([value, size]).toEqual(["bar", 1]);
	});

	it("gets nothing for a missing key", async () => {
		expect(await page(Effect.flatMap(store, (kv) => kv.get("foo")))).toBeUndefined();
	});

	it("removes and clears", async () => {
		const [removed, cleared] = await page(
			Effect.gen(function* () {
				const kv = yield* store;
				yield* kv.set("foo", "bar");
				yield* kv.remove("foo");
				const removed = [yield* kv.get("foo"), yield* kv.size] as const;
				yield* kv.set("foo", "bar");
				yield* kv.clear;
				return [removed, [yield* kv.get("foo"), yield* kv.size] as const] as const;
			}),
		);
		expect(removed).toEqual([undefined, 0]);
		expect(cleared).toEqual([undefined, 0]);
	});

	it("modifies only an entry that is there", async () => {
		const [modified, missing, size] = await page(
			Effect.gen(function* () {
				const kv = yield* store;
				yield* kv.set("foo", "bar");
				return [
					yield* kv.modify("foo", (v) => v + "bar"),
					yield* kv.modify("none", (v) => v + "bar"),
					yield* kv.size,
				] as const;
			}),
		);
		expect([modified, missing, size]).toEqual(["barbar", undefined, 1]);
	});

	it("keeps bytes, read as base64 text as layerMemory does", async () => {
		const [bytes, text] = await page(
			Effect.gen(function* () {
				const kv = yield* store;
				yield* kv.set("bytes", new Uint8Array([1, 2, 255]));
				return [yield* kv.getUint8Array("bytes"), yield* kv.get("bytes")] as const;
			}),
		);
		expect(bytes).toEqual(new Uint8Array([1, 2, 255]));
		expect(text).toBe("AQL/");
	});

	it("clears only the keys under a prefix", async () => {
		const keys = await page(
			Effect.gen(function* () {
				const kv = yield* store;
				const prefixed = KeyValueStore.prefix(kv, "core/");
				yield* prefixed.set("a", "1");
				yield* kv.set("core", "2");
				yield* kv.set("other/a", "3");
				yield* prefixed.clear;
				return yield* kv.keys;
			}),
		);
		expect([...keys].sort()).toEqual(["core", "other/a"]);
	});

	it("keeps entries for the next page, as after the webview is destroyed", async () => {
		await page(Effect.flatMap(store, (kv) => kv.set("kept", "yes")));
		expect(await page(Effect.flatMap(store, (kv) => kv.get("kept")))).toBe("yes");
	});
});
