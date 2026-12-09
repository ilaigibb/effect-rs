import { NodeServices } from "@effect/platform-node";
import { assert, describe, it } from "@effect/vitest";
import { Effect, Exit } from "effect";
import { RpcSerialization } from "effect/rpc";
import { join } from "node:path";
import { RustProgram } from "../../src/testing/index.ts";
import { Echo } from "./fixtures/echo.ts";

// `it.effect` runs on a TestClock, which never moves here: starting and stopping keep real time.
const program = (mode: string, options?: Partial<RustProgram.Options>) =>
  RustProgram.make({
    command: process.execPath,
    args: [join(import.meta.dirname, "fixtures", "program.ts"), mode],
    ...options,
  }).pipe(Effect.provide(NodeServices.layer));

const failure = <A>(exit: Exit.Exit<A, RustProgram.RustProgramError>) => {
  assert.isTrue(Exit.isFailure(exit));
  return Exit.isFailure(exit) ? String(exit.cause) : "";
};

// Each test starts real processes, which a cold run can take seconds over.
describe("RustProgram", { timeout: 30_000 }, () => {
  it.effect("connects real Effect clients, and stop waits for the program to clean up", () =>
    Effect.gen(function* () {
      const echo = yield* program("serve");
      const client = yield* echo.client(Echo);
      assert.strictEqual(yield* client.echo({ text: "hello" }), "hello");
      yield* echo.stop;
      assert.include(yield* echo.output, '{"cleaned":"server"}');
    }),
  );

  it.effect("start runs it again at a new address, and its clients carry on", () =>
    Effect.gen(function* () {
      const echo = yield* program("serve");
      const client = yield* echo.client(Echo);
      const first = yield* client.pid();
      const address = yield* echo.address;
      yield* echo.stop;
      yield* echo.start;
      assert.notStrictEqual(yield* echo.address, address);
      assert.notStrictEqual(yield* client.pid(), first);
    }),
  );

  it.effect("settle fails at once for a program built without rsfx's testing feature", () =>
    Effect.gen(function* () {
      const echo = yield* program("serve");
      const message = failure(yield* Effect.exit(echo.settle));
      assert.include(message, "node cannot settle: it is not built with rsfx's `testing` feature");
    }),
  );

  it.effect("fails to start a testing build on a serialization that drops its frames", () =>
    Effect.gen(function* () {
      const serialization = RpcSerialization.layerNdJsonRpc();
      const message = failure(yield* Effect.exit(program("frames", { serialization })));
      assert.include(message, "whose `Rsfx` frames its serialization drops");
    }),
  );

  it.effect("fails to start, with its output, when it exits before it listens", () =>
    Effect.gen(function* () {
      const message = failure(yield* Effect.exit(program("crash-early")));
      assert.include(message, "node exited with code 3 before it listened");
      assert.include(message, "boom");
    }),
  );

  it.effect("fails to start when it never says where it listens", () =>
    Effect.gen(function* () {
      const message = failure(yield* Effect.exit(program("silent", { startTimeout: "1 second" })));
      assert.include(message, "did not say where it listens within 1 seconds");
    }),
  );

  it.effect("stop kills it, and fails, when it ignores its stdin closing", () =>
    Effect.gen(function* () {
      const stubborn = yield* program("stubborn", { stopTimeout: "500 millis" });
      const message = failure(yield* Effect.exit(stubborn.stop));
      assert.include(message, "did not exit within 0.5 seconds of its stdin closing");
    }),
  );

  it.effect("stop fails when it exited on its own", () =>
    Effect.gen(function* () {
      const echo = yield* program("serve");
      const client = yield* echo.client(Echo);
      yield* Effect.exit(client.echo({ text: "exit" }));
      const message = failure(yield* Effect.exit(echo.stop));
      assert.include(message, "node exited with code 4");
    }),
  );
});
