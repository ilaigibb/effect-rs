// Effect's socket client and rsfx's, side by side, while a real Effect server is killed and
// restarted under them: at every step both must see the same result, for calls in flight, open
// streams and new calls, and both must reconnect on the same schedule.
import { spawn } from "node:child_process";
import { createServer } from "node:net";
import { createInterface } from "node:readline";
import { Cause, Deferred, Effect, Exit, Fiber, Layer, Predicate, Schedule, Stream } from "effect";
import { RpcClient, RpcSerialization } from "effect/rpc";
import { Socket } from "effect/socket";
import { describe, expect, it } from "vite-plus/test";
import { ConformanceRpcs } from "./contract.ts";
import { buildRust, rustExample, type SerializationName, startServer } from "./probe.ts";

type Outcome = { readonly ok: unknown } | { readonly error: string };

const outcome = (exit: Exit.Exit<unknown, unknown>): Outcome => {
  if (Exit.isSuccess(exit)) return { ok: exit.value ?? null };
  const error = Cause.squash(exit.cause);
  if (Predicate.hasProperty(error, "reason") && Predicate.hasProperty(error.reason, "_tag")) {
    const tag = error.reason._tag;
    if (tag === "SocketOpenError") return { error: "open" };
    if (tag === "SocketReadError" || tag === "SocketCloseError" || tag === "SocketWriteError")
      return { error: "closed" };
  }
  return { error: String(error) };
};

const freePort = () =>
  new Promise<number>((resolve) => {
    const server = createServer().listen(0, "127.0.0.1", () => {
      const address = server.address();
      const port = typeof address === "object" && address ? address.port : 0;
      server.close(() => resolve(port));
    });
  });

interface RustLine {
  readonly ready?: boolean;
  readonly id?: number;
  readonly chunk?: unknown;
  readonly result?: Outcome;
}

/** The Rust client, in the rpc_conformance_client example, driven over stdin. */
const startRust = async (serialization: SerializationName, url: string) => {
  buildRust();
  const child = spawn(rustExample("rpc_conformance_client"), [serialization, url], {
    stdio: ["pipe", "pipe", "ignore"],
  });
  const results = new Map<number, (result: Outcome) => void>();
  const chunks = new Map<number, () => void>();
  const ready = Promise.withResolvers<void>();
  createInterface({ input: child.stdout }).on("line", (line) => {
    const message: RustLine = JSON.parse(line);
    if (message.ready) ready.resolve();
    else if (message.id === undefined) return;
    else if ("chunk" in message) chunks.get(message.id)?.();
    else if (message.result) results.get(message.id)?.(message.result);
  });
  child.once("error", ready.reject);
  child.once("exit", (code) => ready.reject(new Error(`the Rust client exited with ${code}`)));
  await ready.promise;
  let next = 0;
  const command = (op: "echo" | "wait" | "stream", fields: Record<string, string>) => {
    const id = next++;
    const result = new Promise<Outcome>((resolve) => results.set(id, resolve));
    const first = new Promise<void>((resolve) => chunks.set(id, resolve));
    child.stdin.write(`${JSON.stringify({ id, op, ...fields })}\n`);
    return { result, first };
  };
  return { command, stop: () => child.kill() };
};

const scenario = (serialization: SerializationName) =>
  Effect.gen(function* () {
    const port = yield* Effect.promise(freePort);
    const args = [`--port=${port}`];
    let server = yield* Effect.promise(() => startServer("effect", serialization, args));
    const url = `ws://127.0.0.1:${port}/rpc`;
    const rust = yield* Effect.acquireRelease(
      Effect.promise(() => startRust(serialization, url)),
      (rust) => Effect.sync(rust.stop),
    );
    yield* Effect.addFinalizer(() => Effect.sync(() => server.stop()));
    // Built into the scenario's scope, so the socket lives as long as the client.
    const protocol = yield* Layer.build(
      RpcClient.layerProtocolSocket().pipe(
        Layer.provide(Socket.layerWebSocket(url)),
        Layer.provide(Socket.layerWebSocketConstructorGlobal),
        Layer.provide(
          serialization === "jsonRpc"
            ? RpcSerialization.layerJsonRpc()
            : RpcSerialization.layerNdjson,
        ),
      ),
    );
    const client = yield* RpcClient.make(ConformanceRpcs).pipe(Effect.provideContext(protocol));

    const steps: Array<{
      readonly step: string;
      readonly effect: Outcome;
      readonly rust: Outcome;
    }> = [];
    const both = (
      step: string,
      effect: Effect.Effect<Outcome>,
      rustResult: () => Promise<Outcome>,
    ) =>
      Effect.all([effect, Effect.promise(rustResult)], { concurrency: 2 }).pipe(
        Effect.tap(([effect, rust]) => Effect.sync(() => steps.push({ step, effect, rust }))),
      );
    const echo = (step: string) =>
      both(
        step,
        Effect.map(Effect.exit(client.Echo({ message: step })), outcome),
        () => rust.command("echo", { message: step }).result,
      );

    const effectReconnected = Effect.exit(client.Echo({ message: "settle" })).pipe(
      Effect.repeat({ until: Exit.isSuccess, schedule: Schedule.spaced("100 millis") }),
      Effect.timeout("30 seconds"),
    );
    const rustReconnected = async () => {
      const deadline = Date.now() + 30_000;
      while (!("ok" in (await rust.command("echo", { message: "settle" }).result))) {
        if (Date.now() > deadline) throw new Error("the Rust client never reconnected");
        await new Promise((resolve) => setTimeout(resolve, 100));
      }
    };

    yield* echo("connected");
    // A call and a stream left in flight, each acknowledged by the server before the kill.
    const effectWait = yield* Effect.forkChild(Effect.exit(client.Wait({ key: "effect-never" })));
    const rustWait = rust.command("wait", { key: "rust-never" });
    const firstChunk = yield* Deferred.make<void>();
    const effectStream = yield* Effect.forkChild(
      Effect.exit(
        Stream.runForEach(client.StreamNever({ key: `effect-${serialization}` }), () =>
          Deferred.succeed(firstChunk, undefined),
        ),
      ),
    );
    const rustStream = rust.command("stream", { key: `rust-${serialization}` });
    yield* Deferred.await(firstChunk);
    yield* Effect.promise(() => rustStream.first);
    yield* echo("in flight");

    for (const round of [1, 2]) {
      const killed = Date.now();
      const at = (millis: number) => Effect.sleep(Math.max(0, killed + millis - Date.now()));
      server.stop();
      if (round === 1) {
        yield* both(
          "call in flight",
          Effect.map(Fiber.join(effectWait), outcome),
          () => rustWait.result,
        );
        yield* both(
          "open stream",
          Effect.map(Fiber.join(effectStream), outcome),
          () => rustStream.result,
        );
      }
      // Effect retries after 500 ms, growing 1.5 times per failure without ever resetting, so
      // these land between its attempts in both rounds.
      for (const millis of [150, 900])
        yield* at(millis).pipe(Effect.andThen(echo(`${round}: ${millis} ms`)));
      server = yield* Effect.promise(() => startServer("effect", serialization, args));
      for (const millis of [1800, 3000, 5000])
        yield* at(millis).pipe(Effect.andThen(echo(`${round}: ${millis} ms`)));
      // A slow restart can outlast the probes; let both reconnect before the next round.
      yield* Effect.all([effectReconnected, Effect.promise(rustReconnected)], { concurrency: 2 });
      yield* echo(`${round}: reconnected`);
    }
    return steps;
  }).pipe(Effect.scoped);

for (const serialization of ["ndjson", "jsonRpc"] as const) {
  describe(`reconnect, ${serialization}`, () => {
    it("matches Effect's client through a server kill and restart", async () => {
      const steps = await Effect.runPromise(scenario(serialization));
      expect(steps.map(({ step, rust }) => ({ step, result: rust }))).toEqual(
        steps.map(({ step, effect }) => ({ step, result: effect })),
      );
      const seen = new Set(steps.map(({ effect }) => ("error" in effect ? effect.error : "ok")));
      expect(seen).toEqual(new Set(["ok", "closed", "open"]));
      expect(steps.at(-1)?.effect).toEqual({ ok: { message: "2: reconnected" } });
    }, 120_000);
  });
}
