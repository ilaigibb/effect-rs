// The real Effect RpcClient through rsfx's relay to the Rust server: the conformance server's
// `/relay` forwards each websocket to the server over a byte stream, dropping `x-secret` and
// setting `x-user` on every request.
import { Effect, Exit, Fiber, Layer, Option, Schedule, Stream } from "effect";
import { RpcClient, RpcSerialization } from "effect/rpc";
import { Socket } from "effect/socket";
import { afterAll, beforeAll, describe, expect, it } from "vite-plus/test";
import { ConformanceRpcs } from "./contract.ts";
import {
  compare,
  loadCases,
  runCase,
  type SerializationName,
  serializationNames,
  type Server,
  startServer,
} from "./probe.ts";

const serializationLayers: Record<
  SerializationName,
  Layer.Layer<RpcSerialization.RpcSerialization>
> = {
  json: RpcSerialization.layerJson,
  ndjson: RpcSerialization.layerNdjson,
  jsonRpc: RpcSerialization.layerJsonRpc(),
  ndJsonRpc: RpcSerialization.layerNdJsonRpc(),
};

let run = 0;

for (const serialization of serializationNames) {
  describe(`relay, ${serialization}`, () => {
    let server: Server;
    beforeAll(async () => {
      server = await startServer("rust", serialization);
    }, 300_000);
    afterAll(() => server?.stop());

    const call = <A, E>(
      body: (client: RpcClient.FromGroup<typeof ConformanceRpcs>) => Effect.Effect<A, E>,
    ) =>
      Effect.runPromiseExit(
        Effect.scoped(Effect.flatMap(RpcClient.make(ConformanceRpcs), body)).pipe(
          Effect.provide(
            RpcClient.layerProtocolSocket().pipe(
              Layer.provide(Socket.layerWebSocket(`ws://127.0.0.1:${server.port}/relay`)),
              Layer.provide(Socket.layerWebSocketConstructorGlobal),
              Layer.provide(serializationLayers[serialization]),
            ),
          ),
        ),
      );
    const key = () => `relay-${serialization}-${run++}`;

    it("carries calls and streams", async () => {
      const exit = await call((client) =>
        Effect.all([
          client.Echo({ message: "hi" }),
          Stream.runCollect(client.StreamCount({ count: 3 })),
        ]),
      );
      expect(exit).toEqual(Exit.succeed([{ message: "hi" }, [0, 1, 2]]));
    });

    it("rewrites every request's headers", async () => {
      const exit = await call((client) =>
        Effect.all([
          RpcClient.withHeaders(client.Headers(), { "x-a": "1", "x-secret": "s", "x-user": "ann" }),
          RpcClient.withHeaders(client.WhoAmI(), { "x-user": "ann" }),
          client.WhoAmI(),
        ]),
      );
      expect(exit).toEqual(
        Exit.succeed([
          [
            ["x-a", "1"],
            ["x-user", "relayed"],
          ],
          "relayed",
          "relayed",
        ]),
      );
    });

    it("passes an interrupt through, and the handler's finalizer runs", async () => {
      const k = key();
      const exit = await call((client) =>
        Effect.gen(function* () {
          const fiber = yield* Effect.forkChild(client.SlowEnsuring({ key: k }));
          yield* client.Wait({ key: `${k}:started` });
          yield* Fiber.interrupt(fiber);
          yield* client.Release({ key: `${k}:release` });
          return yield* client.GetLog({ key: k }).pipe(
            Effect.repeat({
              until: (log) => log.length > 0,
              schedule: Schedule.spaced("5 millis"),
            }),
            Effect.timeoutOption("5 seconds"),
          );
        }),
      );
      expect(exit).toEqual(Exit.succeed(Option.some(["finalized"])));
    });

    // Effect's client never batches, so this sends the batch case raw, to Effect's server and
    // through the relay, which splits it for the server and must answer as one array again.
    it.runIf(serialization === "jsonRpc" || serialization === "ndJsonRpc")(
      "answers a JSON-RPC batch as Effect's server does",
      async () => {
        const batch = loadCases().find((testCase) => testCase.name === "json-rpc-batch");
        if (!batch) throw new Error("the json-rpc-batch case is missing");
        const effect = await startServer("effect", serialization);
        try {
          const options = { transport: "websocket", serialization } as const;
          const [expected, relayed] = await Promise.all([
            runCase(batch.steps, { ...options, port: effect.port }),
            runCase(batch.steps, { ...options, port: server.port, path: "/relay" }),
          ]);
          expect(relayed[0]?.received).toHaveLength(1);
          expect(
            compare(expected, relayed, serialization, JSON.stringify(batch.steps)).diff,
          ).toEqual([]);
        } finally {
          effect.stop();
        }
      },
      60_000,
    );

    it("interrupts what a client left running when it goes away", async () => {
      const k = key();
      const left = await call((client) =>
        Effect.gen(function* () {
          yield* Effect.forkChild(Stream.runDrain(client.StreamNever({ key: k })));
          yield* client.Wait({ key: `${k}:started` });
        }),
      );
      expect(left).toEqual(Exit.void);
      const exit = await call((client) =>
        client.GetLog({ key: k }).pipe(
          Effect.repeat({
            until: (log) => log.includes("finalized"),
            schedule: Schedule.spaced("5 millis"),
          }),
          Effect.timeoutOption("5 seconds"),
        ),
      );
      expect(exit).toEqual(Exit.succeed(Option.some(["started", "finalized"])));
    });
  });
}
