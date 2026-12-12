// `TauriPersistence.layerMemory` under real Effect, against the plugin in a mock Tauri app: the
// stores live in the app's Rust, so a page that connects again finds its entries, the app's Rust
// shares them, and entries expire on the page's `Clock`.
import { Duration, Effect, Exit, Layer, Schema } from "effect";
import { Persistable, Persistence } from "effect/persistence";
import { TestClock } from "effect/testing";
import { afterAll, beforeAll, describe, expect, it } from "vite-plus/test";
import { TauriPersistence } from "../src/index.ts";
import { type MockApp, startTauri } from "./mockApp.ts";

let tauri: MockApp | undefined;

beforeAll(async () => {
  tauri = await startTauri({ ipc: true });
}, 300_000);

afterAll(() => tauri?.stop());

class GetProject extends Persistable.Class<{ payload: { id: string } }>()("GetProject", {
  primaryKey: ({ id }) => `GetProject:${id}`,
  success: Schema.Struct({ title: Schema.String }),
  error: Schema.String,
}) {}

/** Runs `program` on a connection of its own, closed when it ends, as a page's would be. */
const page = <A, E, R>(program: Effect.Effect<A, E, R>, layer: Layer.Layer<R, unknown>) =>
  Effect.runPromise(Effect.provide(program, layer));

const memory = TauriPersistence.layerMemory;

const store = (storeId: string) =>
  Effect.flatMap(Persistence.Persistence, (persistence) => persistence.make({ storeId }));

describe("TauriPersistence", () => {
  it("keeps entries for the next page, as after the webview is destroyed", async () => {
    const sodium = Exit.succeed({ title: "Sodium" });
    await page(
      Effect.scoped(
        Effect.flatMap(store("reconnect"), (s) => s.set(new GetProject({ id: "a" }), sodium)),
      ),
      memory,
    );
    const found = await page(
      Effect.scoped(Effect.flatMap(store("reconnect"), (s) => s.get(new GetProject({ id: "a" })))),
      memory,
    );
    expect(found).toEqual(sodium);
  });

  it("shares entries with the app's Rust, both ways, through Rust's Exit codecs", async () => {
    await tauri!.persistence({
      op: "setExit",
      store: "shared",
      key: "GetProject:rust",
      value: { title: "From Rust" },
    });
    const [fromRust, missing] = await page(
      Effect.scoped(
        Effect.flatMap(store("shared"), (s) =>
          Effect.all([s.get(new GetProject({ id: "rust" })), s.get(new GetProject({ id: "no" }))]),
        ),
      ),
      memory,
    );
    expect(fromRust).toEqual(Exit.succeed({ title: "From Rust" }));
    expect(missing).toBeUndefined();

    await page(
      Effect.scoped(
        Effect.flatMap(store("shared"), (s) =>
          Effect.all([
            s.set(new GetProject({ id: "found" }), Exit.succeed({ title: "From the page" })),
            s.set(new GetProject({ id: "failed" }), Exit.fail("NotFound")),
          ]),
        ),
      ),
      memory,
    );
    const read = (key: string) => tauri!.persistence({ op: "getExit", store: "shared", key });
    expect(await read("GetProject:found")).toEqual({ value: { title: "From the page" } });
    expect(await read("GetProject:failed")).toEqual({ error: "NotFound" });
  });

  it("starts a time to live when the write runs, and checks it when the read runs", async () => {
    const seen = await page(
      Effect.scoped(
        Effect.gen(function* () {
          const backing = yield* (yield* Persistence.BackingPersistence).make("deferred");
          const write = backing.set("k", { a: 1 }, Duration.minutes(1));
          const read = backing.get("k");
          yield* TestClock.adjust("1 minute");
          yield* write;
          const fresh = yield* read;
          yield* TestClock.adjust("1 minute");
          return { fresh, expired: yield* read };
        }),
      ),
      Layer.merge(TauriPersistence.layerBackingMemory, TestClock.layer()),
    );
    expect(seen).toEqual({ fresh: { a: 1 }, expired: undefined });
  });

  it("keeps arrays, times before the epoch, and times too far to represent", async () => {
    const seen = await page(
      Effect.scoped(
        Effect.gen(function* () {
          const backing = yield* (yield* Persistence.BackingPersistence).make("edges");
          yield* backing.set("array", [1, 2], undefined);
          yield* backing.set("far", { far: true }, Duration.millis(1e300));
          yield* TestClock.setTime(-10_000);
          yield* backing.set("early", { early: true }, Duration.seconds(5));
          const before = yield* backing.getMany(["array", "far", "early"]);
          yield* TestClock.setTime(-5_000);
          return { before, after: yield* backing.get("early") };
        }),
      ),
      Layer.merge(TauriPersistence.layerBackingMemory, TestClock.layer()),
    );
    expect(seen).toEqual({
      before: [[1, 2], { far: true }, { early: true }],
      after: undefined,
    });
  });

  it("expires an entry after its time to live, on the page's clock", async () => {
    const expiry = await page(
      Effect.scoped(
        Effect.gen(function* () {
          const persistence = yield* Persistence.Persistence;
          const s = yield* persistence.make({ storeId: "ttl", timeToLive: () => "1 minute" });
          const key = new GetProject({ id: "a" });
          yield* s.set(key, Exit.succeed({ title: "Sodium" }));
          yield* TestClock.adjust("59 seconds");
          const before = yield* s.get(key);
          yield* TestClock.adjust("1 second");
          return { before, after: yield* s.get(key) };
        }),
      ),
      Layer.merge(TauriPersistence.layerMemory, TestClock.layer()),
    );
    expect(expiry.before).toEqual(Exit.succeed({ title: "Sodium" }));
    expect(expiry.after).toBeUndefined();
  });

  it("clears and removes in one store only", async () => {
    const left = await page(
      Effect.scoped(
        Effect.gen(function* () {
          const [a, b] = [yield* store("a"), yield* store("b")];
          const one = new GetProject({ id: "1" });
          const two = new GetProject({ id: "2" });
          yield* a.setMany([
            [one, Exit.succeed({ title: "a1" })],
            [two, Exit.succeed({ title: "a2" })],
          ]);
          yield* b.set(one, Exit.succeed({ title: "b1" }));
          yield* a.remove(two);
          const afterRemove = yield* a.getMany([one, two]);
          yield* a.clear;
          return [afterRemove, yield* a.get(one), yield* b.get(one)];
        }),
      ),
      memory,
    );
    expect(left).toEqual([
      [Exit.succeed({ title: "a1" }), undefined],
      undefined,
      Exit.succeed({ title: "b1" }),
    ]);
  });
});
