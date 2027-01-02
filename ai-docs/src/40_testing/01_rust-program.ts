/**
 * @title Testing a Rust server from an Effect test
 *
 * `RustProgram.make` starts the program with `RSFX_TEST=1` and waits until it listens. Closing
 * the test's scope stops it. Build it first with the feature that turns on `rs-effx/testing`:
 * `cargo build -p ai-docs --features testing --example streams`.
 */
import { NodeServices } from "@effect/platform-node";
import { assert, describe, it } from "@effect/vitest";
import { RustProgram } from "@rsfx/vitest";
import { TodoRpcs } from "@acme/contracts/todos";
import { Effect, Fiber, Stream } from "effect";
import { TestClock } from "effect/testing";

// A program from `cargo build`. Pass the port through the environment, so tests never clash.
const todoServer = RustProgram.make({
  command: "target/debug/examples/streams",
  env: { PORT: "0" },
});

describe("the Rust todo server", () => {
  it.effect("adds a todo that watchers see", () =>
    Effect.gen(function* () {
      const program = yield* todoServer;
      // A real Effect client, as `RpcTest.makeClient` gives for a TypeScript server.
      const todos = yield* program.client(TodoRpcs);
      const lists = yield* Effect.forkChild(Stream.runCollect(Stream.take(todos.WatchTodos(), 2)));
      // `AddTodo` sleeps on `rsfx::clock`. Settle so the sleep is on the clock, then move it.
      const added = yield* Effect.forkChild(todos.AddTodo({ title: "Ship it" }));
      yield* program.settle;
      yield* TestClock.adjust("50 millis");
      assert.strictEqual((yield* Fiber.join(added)).title, "Ship it");
      const [before, after] = yield* Fiber.join(lists);
      assert.deepStrictEqual([before?.length, after?.length], [0, 1]);
    }).pipe(Effect.provide(NodeServices.layer)),
  );

  it.effect("fails with the contract's error", () =>
    Effect.gen(function* () {
      const program = yield* todoServer;
      const todos = yield* program.client(TodoRpcs);
      const error = yield* Effect.flip(todos.GetTodo({ id: "missing" }));
      // The Rust handler's `TodoNotFound` is the contract's class, not a copy of it.
      assert.strictEqual(error._tag, "TodoNotFound");
    }).pipe(Effect.provide(NodeServices.layer)),
  );
});
