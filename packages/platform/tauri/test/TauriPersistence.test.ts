// `TauriPersistence.layerMemory` under real Effect, against the plugin in a mock Tauri app: the
// stores live in the app's Rust, so a page that connects again finds its entries, the app's Rust
// shares them, and entries expire on the page's `Clock`.
import { Effect, Exit, Layer, Schema } from "effect";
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
const page = <A, E>(
  program: Effect.Effect<A, E, Persistence.Persistence>,
  layer: Layer.Layer<Persistence.Persistence, unknown> = TauriPersistence.layerMemory,
) => Effect.runPromise(Effect.provide(program, layer));

const store = (storeId: string) =>
  Effect.flatMap(Persistence.Persistence, (persistence) => persistence.make({ storeId }));

describe("TauriPersistence", () => {
  it("keeps entries for the next page, as after the webview is destroyed", async () => {
    const sodium = Exit.succeed({ title: "Sodium" });
    await page(
      Effect.scoped(
        Effect.flatMap(store("reconnect"), (s) => s.set(new GetProject({ id: "a" }), sodium)),
      ),
    );
    const found = await page(
      Effect.scoped(Effect.flatMap(store("reconnect"), (s) => s.get(new GetProject({ id: "a" })))),
    );
    expect(found).toEqual(sodium);
  });

  it("shares entries with the app's Rust, both ways", async () => {
    await tauri!.persistence({
      op: "set",
      store: "shared",
      key: "GetProject:rust",
      value: { _tag: "Success", value: { title: "From Rust" } },
    });
    const [fromRust, missing] = await page(
      Effect.scoped(
        Effect.flatMap(store("shared"), (s) =>
          Effect.all([s.get(new GetProject({ id: "rust" })), s.get(new GetProject({ id: "no" }))]),
        ),
      ),
    );
    expect(fromRust).toEqual(Exit.succeed({ title: "From Rust" }));
    expect(missing).toBeUndefined();

    await page(
      Effect.scoped(
        Effect.flatMap(store("shared"), (s) =>
          s.set(new GetProject({ id: "page" }), Exit.fail("NotFound")),
        ),
      ),
    );
    const fromPage = await tauri!.persistence({
      op: "get",
      store: "shared",
      key: "GetProject:page",
    });
    // Rust reads it as the `Exit` Effect wrote, failure and all.
    const decoded = Schema.decodeUnknownSync(
      Schema.toCodecJson(Persistable.exitSchema(new GetProject({ id: "page" }))),
    )(fromPage);
    expect(decoded).toEqual(Exit.fail("NotFound"));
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
    );
    expect(left).toEqual([
      [Exit.succeed({ title: "a1" }), undefined],
      undefined,
      Exit.succeed({ title: "b1" }),
    ]);
  });
});
