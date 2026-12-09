// rsfx::SubscriptionRef against real Effect: a streaming RPC that serves `changes()` gives a client
// the list now, then the list after each change, as Effect's `SubscriptionRef.changes` does, and a
// client that cancels stops the stream on the server.

import { spawnSync } from "node:child_process";
import { join } from "node:path";
import { NodeServices } from "@effect/platform-node";
import { RustProgram } from "rsfx/testing";
import { Effect, Fiber, Layer, Queue, type Scope, Stream, SubscriptionRef } from "effect";
import { type RpcClient, type RpcClientError, RpcTest } from "effect/rpc";
import { beforeAll, describe, expect, it } from "vite-plus/test";
import { LiveRpcs } from "./contracts/src/live.ts";

const workspace = import.meta.dirname;
const exe = process.platform === "win32" ? ".exe" : "";
const env = { ...process.env, CARGO_BUILD_JOBS: process.env.CARGO_BUILD_JOBS ?? "2" };

beforeAll(() => {
  const build = spawnSync("cargo", ["build", "-p", "live"], {
    cwd: workspace,
    env,
    encoding: "utf8",
  });
  if (build.status !== 0) throw new Error(build.stderr);
}, 900_000);

const run = <A, E>(effect: Effect.Effect<A, E, NodeServices.NodeServices | Scope.Scope>) =>
  Effect.runPromise(effect.pipe(Effect.scoped, Effect.provide(NodeServices.layer)));

/** crates/live's Effect twin. */
const LiveHandlers = LiveRpcs.toLayer(
  Effect.gen(function* () {
    const todos = yield* SubscriptionRef.make<ReadonlyArray<string>>([]);
    let watching = 0;
    return LiveRpcs.of({
      "live.todos": () =>
        SubscriptionRef.changes(todos).pipe(
          Stream.onStart(Effect.sync(() => watching++)),
          Stream.ensuring(Effect.sync(() => watching--)),
        ),
      "live.add": ({ text }) => SubscriptionRef.update(todos, (list) => [...list, text]),
      "live.watching": () => Effect.sync(() => watching),
    });
  }),
);

interface Live {
  readonly client: RpcClient.FromGroup<typeof LiveRpcs, RpcClientError.RpcClientError>;
  readonly settle: Effect.Effect<void, RustProgram.RustProgramError>;
}

const twins: ReadonlyArray<
  readonly [string, Effect.Effect<Live, unknown, NodeServices.NodeServices | Scope.Scope>]
> = [
  [
    "Effect",
    Effect.gen(function* () {
      const handlers = yield* Layer.build(LiveHandlers);
      const client = yield* Effect.provideContext(RpcTest.makeClient(LiveRpcs), handlers);
      return { client, settle: Effect.void };
    }),
  ],
  [
    "Rust",
    Effect.gen(function* () {
      const program = yield* RustProgram.make({
        command: join(workspace, "target", "debug", `live${exe}`),
      });
      return { client: yield* program.client(LiveRpcs), settle: program.settle };
    }),
  ],
];

describe("a live list streams the list now, then every change", () => {
  for (const [name, twin] of twins) {
    it(name, () =>
      run(
        Effect.gen(function* () {
          const { client, settle } = yield* twin;
          /** Subscribes, and returns the lists it receives one at a time. */
          const watch = Effect.gen(function* () {
            const seen = yield* Queue.unbounded<ReadonlyArray<string>>();
            const fiber = yield* Effect.forkChild(
              Stream.runForEach(client["live.todos"](), (list) => Queue.offer(seen, list)),
            );
            return { next: Queue.take(seen), fiber };
          });

          const first = yield* watch;
          expect(yield* first.next).toEqual([]);
          yield* client["live.add"]({ text: "a" });
          expect(yield* first.next).toEqual(["a"]);
          yield* client["live.add"]({ text: "b" });
          expect(yield* first.next).toEqual(["a", "b"]);

          const late = yield* watch;
          expect(yield* late.next).toEqual(["a", "b"]);
          yield* client["live.add"]({ text: "c" });
          expect(yield* first.next).toEqual(["a", "b", "c"]);
          expect(yield* late.next).toEqual(["a", "b", "c"]);
          expect(yield* client["live.watching"]()).toBe(2);

          yield* Fiber.interrupt(first.fiber);
          yield* settle;
          expect(yield* client["live.watching"]()).toBe(1);
          yield* Fiber.interrupt(late.fiber);
          yield* settle;
          expect(yield* client["live.watching"]()).toBe(0);
        }),
      ),
    );
  }
});
