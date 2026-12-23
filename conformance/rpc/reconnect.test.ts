// Effect's socket client and rsfx's, side by side, while their way to a real Effect server is
// killed and restarted under them: at every step both must see the same result, for calls in
// flight, open streams and new calls, and both must reconnect on the same schedule.
import { spawn } from "node:child_process";
import { connect, createServer, type Socket as NetSocket } from "node:net";
import { createInterface } from "node:readline";
import { Cause, Deferred, Effect, Exit, Fiber, Layer, Predicate, Schedule, Stream } from "effect";
import { RpcClient, RpcSerialization } from "effect/rpc";
import { Socket } from "effect/socket";
import { beforeAll, describe, expect, it } from "vite-plus/test";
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

/**
 * A proxy to the server on `target`, on a port the first `restart` picks. `kill` refuses new
 * connections and cuts the open ones, as the server's death would; `restart` accepts again.
 * `garble` sends every open client a websocket text frame that is not JSON. Restarting a server
 * process takes as long as it takes, and a restart that lands on a retry decides how many failed
 * opens each client counts, which sets every later retry.
 */
const proxy = (target: number) => {
  let port = 0;
  const sockets = new Set<NetSocket>();
  const clients = new Set<NetSocket>();
  const server = createServer((socket) => {
    clients.add(socket);
    socket.once("close", () => clients.delete(socket));
    const upstream = connect(target, "127.0.0.1");
    for (const [one, other] of [
      [socket, upstream],
      [upstream, socket],
    ]) {
      sockets.add(one);
      one.on("error", () => {});
      one.once("close", () => {
        sockets.delete(one);
        other.destroy();
      });
    }
    socket.pipe(upstream).pipe(socket);
  });
  const restart = () =>
    new Promise<number>((resolve) =>
      server.listen(port, "127.0.0.1", () => {
        const address = server.address();
        if (typeof address === "object" && address) port = address.port;
        resolve(port);
      }),
    );
  const kill = () => {
    server.close();
    for (const socket of sockets) socket.destroy();
  };
  const garble = () => {
    const text = Buffer.from("not json\n");
    for (const client of clients)
      client.write(Buffer.concat([Buffer.from([0x81, text.length]), text]));
  };
  return { restart, kill, garble };
};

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
    const server = yield* Effect.acquireRelease(
      Effect.promise(() => startServer("effect", serialization)),
      (server) => Effect.sync(server.stop),
    );
    const link = proxy(server.port);
    const port = yield* Effect.acquireRelease(Effect.promise(link.restart), () =>
      Effect.sync(link.kill),
    );
    const url = `ws://127.0.0.1:${port}/rpc`;
    const rust = yield* Effect.acquireRelease(
      Effect.promise(() => startRust(serialization, url)),
      (rust) => Effect.sync(rust.stop),
    );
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
      link.kill();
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
      // Effect retries after 500 ms, growing 1.5 times per failure without ever resetting: at
      // 500 and 1250 ms in round one, and at 1125 ms in round two. The probes and the restart at
      // about 900 ms land between those attempts.
      for (const millis of [150, 900])
        yield* at(millis).pipe(Effect.andThen(echo(`${round}: ${millis} ms`)));
      yield* Effect.promise(link.restart);
      for (const millis of [1800, 3000, 5000])
        yield* at(millis).pipe(Effect.andThen(echo(`${round}: ${millis} ms`)));
      yield* Effect.all([effectReconnected, Effect.promise(rustReconnected)], { concurrency: 2 });
      yield* echo(`${round}: reconnected`);
    }

    // Nothing after a frame a client cannot decode can be trusted, so Effect reconnects.
    const effectCall = yield* Effect.forkChild(Effect.exit(client.Wait({ key: "effect-bad" })));
    const rustCall = rust.command("wait", { key: "rust-bad" });
    yield* echo("before a bad frame");
    link.garble();
    yield* both(
      "call in flight at a bad frame",
      Effect.map(Fiber.join(effectCall), outcome),
      () => rustCall.result,
    );
    yield* Effect.all([effectReconnected, Effect.promise(rustReconnected)], { concurrency: 2 });
    yield* echo("after a bad frame");
    return steps;
  }).pipe(Effect.scoped);

// Built inside the first test, a slow build would read as that test timing out.
beforeAll(buildRust, 900_000);

for (const serialization of ["ndjson", "jsonRpc"] as const) {
  describe(`reconnect, ${serialization}`, () => {
    it("matches Effect's client through a server kill and restart", async () => {
      const steps = await Effect.runPromise(scenario(serialization));
      expect(steps.map(({ step, rust }) => ({ step, result: rust }))).toEqual(
        steps.map(({ step, effect }) => ({ step, result: effect })),
      );
      const seen = new Set(steps.map(({ effect }) => ("error" in effect ? effect.error : "ok")));
      expect(seen).toEqual(new Set(["ok", "closed", "open"]));
      expect(steps.at(-2)?.effect).toEqual({ error: "closed" });
      expect(steps.at(-1)?.effect).toEqual({ ok: { message: "after a bad frame" } });
    }, 120_000);
  });
}
