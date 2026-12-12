// `sql.reactive` against a real Effect UI `Query`: a screen holds a Rust program's SQLite settings
// in a `Query.StreamService`, sees the value now, then each write, and after the program restarts
// gets the value as it is now, with no catch-up.

import { spawnSync } from "node:child_process";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { NodeServices } from "@effect/platform-node";
import { RustProgram } from "@rsfx/vitest";
import { Effect, Fiber, Layer, Queue, Schema, type Scope, Stream } from "effect";
import { AsyncResult } from "effect/reactivity";
import { Query } from "effect/ui";
import { afterAll, beforeAll, expect, it } from "vite-plus/test";
import { SettingsRpcs } from "./contracts/src/settings.ts";

const workspace = import.meta.dirname;
const exe = process.platform === "win32" ? ".exe" : "";
const env = { ...process.env, CARGO_BUILD_JOBS: process.env.CARGO_BUILD_JOBS ?? "2" };
const dataDir = mkdtempSync(join(tmpdir(), "rsfx-reactive-"));

beforeAll(() => {
  const build = spawnSync("cargo", ["build", "-p", "reactive"], {
    cwd: workspace,
    env,
    encoding: "utf8",
  });
  if (build.status !== 0) throw new Error(build.stderr);
}, 900_000);

afterAll(() => rmSync(dataDir, { recursive: true, force: true }));

const run = <A, E>(effect: Effect.Effect<A, E, NodeServices.NodeServices | Scope.Scope>) =>
  Effect.runPromise(effect.pipe(Effect.scoped, Effect.provide(NodeServices.layer)));

/** One settings section, as a screen declares it. */
class Settings extends Query.StreamService<Settings>()("settings/Settings", {
  args: { section: Schema.String },
  success: Schema.String,
  error: Schema.Unknown,
}) {}

it(
  "a Query follows Rust's SQLite settings, and a reconnect gets them as they are now",
  () =>
    run(
      Effect.gen(function* () {
        const program = yield* RustProgram.make({
          command: join(workspace, "target", "debug", `reactive${exe}`),
          env: { SETTINGS_DB: join(dataDir, "settings.db") },
        });
        const client = yield* program.client(SettingsRpcs);
        const layer = Layer.merge(
          Settings.toLayer(({ section }) => client["settings.watch"]({ section })),
          Query.layer(),
        );
        const clientSection = { section: "client" };

        yield* Effect.gen(function* () {
          const seen = yield* Queue.unbounded<string>();
          const watcher = yield* Effect.forkChild(
            Stream.runForEach(Settings.changes(clientSection), (result) =>
              AsyncResult.isSuccess(result) ? Queue.offer(seen, result.value) : Effect.void,
            ),
          );
          expect(yield* Queue.take(seen)).toBe("{}");
          yield* client["settings.set"]({ section: "client", value: '{"memory":4096}' });
          expect(yield* Queue.take(seen)).toBe('{"memory":4096}');
          yield* Fiber.interrupt(watcher);

          // The program goes away and comes back. Its stream is gone; writes land meanwhile.
          yield* program.stop;
          yield* program.start;
          yield* client["settings.set"]({ section: "client", value: '{"memory":8192}' });
          // A new stream starts from the value now.
          yield* Settings.invalidate(clientSection);
          expect(yield* Settings.get(clientSection)).toBe('{"memory":8192}');
        }).pipe(Effect.provide(layer));
      }),
    ),
  120_000,
);
