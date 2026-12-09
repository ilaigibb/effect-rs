// rsfx/testing against real Effect: a Rust program's `rsfx::clock` follows the test's TestClock as
// an Effect service's Clock does, and a test can wait until the program is idle.

import { spawnSync } from "node:child_process";
import { join } from "node:path";
import { NodeServices } from "@effect/platform-node";
import { RustProgram } from "rsfx/testing";
import { Clock, Effect, Fiber, Layer, PubSub, type Scope, Stream } from "effect";
import { type RpcClient, type RpcClientError, RpcTest } from "effect/rpc";
import { TestClock } from "effect/testing";
import { TestHost } from "effect/ui/testing";
import { beforeAll, describe, expect, it } from "vite-plus/test";
import { TickerRpcs } from "./contracts/src/ticker.ts";

const workspace = import.meta.dirname;
const exe = process.platform === "win32" ? ".exe" : "";
const env = { ...process.env, CARGO_BUILD_JOBS: process.env.CARGO_BUILD_JOBS ?? "2" };

beforeAll(() => {
  const build = spawnSync("cargo", ["build", "-p", "ticker"], {
    cwd: workspace,
    env,
    encoding: "utf8",
  });
  if (build.status !== 0) throw new Error(build.stderr);
}, 900_000);

const binary = (name: string) => join(workspace, "target", "debug", `${name}${exe}`);

const run = <A, E>(effect: Effect.Effect<A, E, NodeServices.NodeServices | Scope.Scope>) =>
  Effect.runPromise(effect.pipe(Effect.scoped, Effect.provide(NodeServices.layer)));

/** crates/ticker's Effect twin. */
const TickerHandlers = TickerRpcs.toLayer(
  Effect.gen(function* () {
    const log: Array<string> = [];
    const records = yield* PubSub.unbounded<string>();
    const record = (entry: string) =>
      Effect.andThen(
        Effect.sync(() => log.push(entry)),
        PubSub.publish(records, entry),
      );
    return TickerRpcs.of({
      "ticker.delay": ({ millis }) => Effect.andThen(Effect.sleep(millis), Clock.currentTimeMillis),
      "ticker.start": () =>
        Effect.asVoid(
          Effect.forkDetach(
            Effect.gen(function* () {
              for (let count = 1; ; count++) {
                yield* Effect.sleep(1000);
                yield* record(`tick ${count} at ${yield* Clock.currentTimeMillis}`);
              }
            }),
          ),
        ),
      "ticker.later": () =>
        Effect.andThen(
          Effect.promise(() => new Promise((resolve) => setTimeout(resolve, 200))),
          record("later"),
        ),
      "ticker.log": () => Effect.sync(() => [...log]),
      "ticker.records": () => Stream.fromPubSub(records),
    });
  }),
);

interface Ticker {
  readonly client: RpcClient.FromGroup<typeof TickerRpcs, RpcClientError.RpcClientError>;
  readonly settle: Effect.Effect<void, RustProgram.RustProgramError>;
}

const twins: ReadonlyArray<
  readonly [string, Effect.Effect<Ticker, unknown, NodeServices.NodeServices | Scope.Scope>]
> = [
  [
    "Effect",
    Effect.gen(function* () {
      const handlers = yield* Layer.build(TickerHandlers);
      const client = yield* Effect.provideContext(RpcTest.makeClient(TickerRpcs), handlers);
      return { client, settle: Effect.void };
    }),
  ],
  [
    "Rust",
    Effect.gen(function* () {
      const program = yield* RustProgram.make({ command: binary("ticker") });
      return { client: yield* program.client(TickerRpcs), settle: program.settle };
    }),
  ],
];

describe("rsfx::clock follows the test's TestClock as Effect's Clock does", () => {
  const onTestClock = <A, E>(
    effect: Effect.Effect<A, E, NodeServices.NodeServices | Scope.Scope>,
  ) => run(Effect.provide(effect, TestClock.layer()));

  for (const [name, twin] of twins) {
    describe(name, () => {
      it("a sleep ends once the clock reaches it, and reads the clock's time", () =>
        onTestClock(
          Effect.gen(function* () {
            const { client, settle } = yield* twin;
            const delay = yield* Effect.forkChild(client["ticker.delay"]({ millis: 1500 }));
            yield* settle;
            yield* TestClock.adjust(1000);
            yield* settle;
            expect(delay.pollUnsafe()).toBeUndefined();
            yield* TestClock.adjust(500);
            expect(yield* Fiber.join(delay)).toBe(1500);
          }),
        ));

      it("adjust runs each wake to the end before the next, background work included", () =>
        onTestClock(
          Effect.gen(function* () {
            const { client, settle } = yield* twin;
            yield* client["ticker.start"]();
            // The tick loop starts in the background; settle so its first sleep is on the clock.
            yield* settle;
            yield* TestClock.adjust(3500);
            expect(yield* client["ticker.log"]()).toEqual([
              "tick 1 at 1000",
              "tick 2 at 2000",
              "tick 3 at 3000",
            ]);
          }),
        ));
    });
  }
});

describe("settle waits until the Rust program is idle and what it sent has arrived", () => {
  /** Starts `ticker.later` with a subscriber listening, settles, and returns what it received. */
  const later = (settle: (program: RustProgram.RustProgram) => Effect.Effect<void, unknown>) =>
    Effect.gen(function* () {
      const program = yield* RustProgram.make({ command: binary("ticker") });
      const client = yield* program.client(TickerRpcs);
      const received: Array<string> = [];
      yield* Effect.forkScoped(
        Stream.runForEach(client["ticker.records"]({}), (entry) =>
          Effect.sync(() => received.push(entry)),
        ),
      );
      yield* settle(program);
      yield* Effect.forkScoped(client["ticker.later"]());
      yield* settle(program);
      return received;
    });

  it("RustProgram.settle", () =>
    run(
      Effect.gen(function* () {
        expect(yield* later((program) => program.settle)).toEqual(["later"]);
      }),
    ));

  it("TestHost.settle, which waits for every RustProgram made under its Layer", () =>
    run(
      Effect.gen(function* () {
        expect(yield* later(() => TestHost.settle)).toEqual(["later"]);
      }).pipe(Effect.provide(TestHost.layer())),
    ));
});

// RustProgram registers each program with TestHost as a tree whose `Load` stays pending until the
// program settles. That works only while `TestHost.settle` waits on a pending Load indefinitely.
describe("TestHost.settle waits for as long as a Load is pending", () => {
  it("even with nothing scheduled", () =>
    run(
      Effect.gen(function* () {
        const host = yield* TestHost.TestHost;
        let loading = true;
        const unregister = host.register({
          path: "/pin",
          pending: () => (loading ? [{ _tag: "Load", path: "/pin", name: "pin" }] : []),
          crashed: () => undefined,
        });
        setTimeout(() => (loading = false), 300);
        const started = Date.now();
        yield* TestHost.settle;
        unregister();
        expect(Date.now() - started).toBeGreaterThanOrEqual(290);
      }).pipe(Effect.provide(TestHost.layer())),
    ));
});

describe("rsfx::testing::roundtrip sends every imported type through real Effect and back", () => {
  const roundtrip = (extra: Record<string, string> = {}) =>
    spawnSync("cargo", ["test", "-p", "todo-store", "--test", "roundtrip"], {
      cwd: workspace,
      env: { ...env, ...extra },
      encoding: "utf8",
    });

  it("and every contract here survives, rsfx::arbitrary's values included", () => {
    const run = roundtrip();
    expect(run.status, run.stdout + run.stderr).toBe(0);
  }, 900_000);

  it("fails, naming the value, when Effect and Rust disagree about a contract", () => {
    const run = roundtrip({ RSFX_CODEGEN: join(workspace, "drift.ts") });
    expect(run.status).not.toBe(0);
    expect(run.stdout).toContain("values did not survive the trip between Rust and Effect");
    expect(run.stdout).toMatch(/Todo, made by Effect: \{.*"archivedAt":/);
  }, 900_000);
});
