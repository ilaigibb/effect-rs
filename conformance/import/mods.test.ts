// `rsfx::LiveMap` against a real Effect UI `Query`: a screen folds a Rust map's changes into its
// rows with `Stream.mapAccum(applyChange)`, keeps the objects of rows that did not change, and a
// new stream starts from a fresh snapshot.

import { spawnSync } from "node:child_process";
import { join } from "node:path";
import { NodeServices } from "@effect/platform-node";
import { LiveMap } from "@rsfx/effect";
import { RustProgram } from "@rsfx/vitest";
import { Effect, Fiber, Layer, Queue, Schema, type Scope, Stream } from "effect";
import { AsyncResult } from "effect/reactivity";
import { Query } from "effect/ui";
import { beforeAll, expect, it } from "vite-plus/test";
import { Mod, ModRpcs } from "./contracts/src/mods.ts";

const workspace = import.meta.dirname;
const exe = process.platform === "win32" ? ".exe" : "";
const env = { ...process.env, CARGO_BUILD_JOBS: process.env.CARGO_BUILD_JOBS ?? "2" };

beforeAll(() => {
  const build = spawnSync("cargo", ["build", "-p", "mods"], {
    cwd: workspace,
    env,
    encoding: "utf8",
  });
  if (build.status !== 0) throw new Error(build.stderr);
}, 900_000);

const run = <A, E>(effect: Effect.Effect<A, E, NodeServices.NodeServices | Scope.Scope>) =>
  Effect.runPromise(effect.pipe(Effect.scoped, Effect.provide(NodeServices.layer)));

/** Every mod, as a screen holds the list. */
class Mods extends Query.StreamService<Mods>()("mods/Mods", {
  success: Schema.ReadonlyMap(Schema.String, Mod),
  error: Schema.Unknown,
}) {}

it(
  "a Query follows a Rust LiveMap one change at a time",
  () =>
    run(
      Effect.gen(function* () {
        const program = yield* RustProgram.make({
          command: join(workspace, "target", "debug", `mods${exe}`),
        });
        const client = yield* program.client(ModRpcs);
        const layer = Layer.merge(
          Mods.toLayer(() =>
            client["mods.watch"]().pipe(
              Stream.mapAccum(
                (): ReadonlyMap<string, Mod> => new Map(),
                (rows, change) => {
                  const next = LiveMap.applyChange(rows, change, (mod) => mod.id);
                  return [next, [next]] as const;
                },
              ),
            ),
          ),
          Query.layer(),
        );
        const put = (id: string, enabled: boolean) =>
          client["mods.put"]({ mod: new Mod({ id, name: `Mod ${id}`, enabled }) });

        yield* Effect.gen(function* () {
          const seen = yield* Queue.unbounded<ReadonlyMap<string, Mod>>();
          const watcher = yield* Effect.forkChild(
            Stream.runForEach(Mods.changes({}), (result) =>
              AsyncResult.isSuccess(result) ? Queue.offer(seen, result.value) : Effect.void,
            ),
          );
          expect((yield* Queue.take(seen)).size).toBe(0);
          yield* put("sodium", true);
          expect([...(yield* Queue.take(seen)).keys()]).toEqual(["sodium"]);
          yield* put("iris", true);
          const both = yield* Queue.take(seen);
          expect([...both.keys()]).toEqual(["sodium", "iris"]);

          // One row changes; the other keeps its object, so its view is not built again.
          yield* put("iris", false);
          const changed = yield* Queue.take(seen);
          expect(changed.get("iris")?.enabled).toBe(false);
          expect(changed.get("sodium")).toBe(both.get("sodium"));

          yield* client["mods.remove"]({ id: "sodium" });
          expect([...(yield* Queue.take(seen)).keys()]).toEqual(["iris"]);
          yield* Fiber.interrupt(watcher);

          // A new stream starts from a snapshot of the map as it is now.
          yield* put("lithium", true);
          yield* Mods.invalidate();
          expect([...(yield* Mods.get({})).keys()].toSorted()).toEqual(["iris", "lithium"]);
        }).pipe(Effect.provide(layer));
      }),
    ),
  120_000,
);
