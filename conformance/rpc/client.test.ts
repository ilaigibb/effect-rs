// The real Effect RpcClient, run against the Effect conformance server and the Rust one. Each
// assertion must hold for both: the Rust server passes only if Effect's own client cannot tell.
import { Cause, Effect, Exit, Fiber, Layer, Option, Schedule, Stream } from "effect";
import { FetchHttpClient } from "effect/http";
import { RpcClient, RpcSerialization } from "effect/rpc";
import { Socket } from "effect/socket";
import { NodeSocket } from "@effect/platform-node";
import { afterAll, beforeAll, describe, expect, it } from "vite-plus/test";
import { ConformanceRpcs, TestError, Unauthorized } from "./contract.ts";
import {
  implementations,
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

type Transport = "websocket" | "socket" | "http";

const protocol = (transport: Transport, server: Server) => {
  switch (transport) {
    case "websocket":
      return RpcClient.layerProtocolSocket().pipe(
        Layer.provide(Socket.layerWebSocket(`ws://127.0.0.1:${server.port}/rpc`)),
        Layer.provide(Socket.layerWebSocketConstructorGlobal),
      );
    case "socket":
      return RpcClient.layerProtocolSocket().pipe(
        Layer.provide(NodeSocket.layerNet({ port: server.socketPort, host: "127.0.0.1" })),
      );
    case "http":
      return RpcClient.layerProtocolHttp({ url: `http://127.0.0.1:${server.port}/http` }).pipe(
        Layer.provide(FetchHttpClient.layer),
      );
  }
};

// TCP keeps no message boundaries, so the raw socket needs a framed serialization.
const transportsFor = (serialization: SerializationName): ReadonlyArray<Transport> =>
  serialization.startsWith("nd") ? ["websocket", "socket", "http"] : ["websocket", "http"];

let run = 0;

for (const implementation of implementations) {
  for (const serialization of serializationNames) {
    describe(`${implementation} server, ${serialization}`, () => {
      let server: Server;
      beforeAll(async () => {
        server = await startServer(implementation, serialization);
      }, 300_000);
      afterAll(() => server?.stop());

      for (const transport of transportsFor(serialization)) {
        describe(transport, () => {
          const call = <A, E>(
            body: (client: RpcClient.FromGroup<typeof ConformanceRpcs>) => Effect.Effect<A, E>,
          ) =>
            Effect.runPromiseExit(
              Effect.scoped(Effect.flatMap(RpcClient.make(ConformanceRpcs), body)).pipe(
                Effect.provide(
                  protocol(transport, server).pipe(
                    Layer.provide(serializationLayers[serialization]),
                  ),
                ),
              ),
            );
          const key = () => `client-${implementation}-${serialization}-${transport}-${run++}`;

          it("answers unary calls", async () => {
            const exit = await call((client) =>
              Effect.all([
                client.Echo({ message: "hi" }),
                client.Add({ a: 0.1, b: 0.2 }),
                client.Void(),
              ]),
            );
            expect(exit).toEqual(Exit.succeed([{ message: "hi" }, 0.30000000000000004, undefined]));
          });

          it("fails with the typed error", async () => {
            const exit = await call((client) => Effect.flip(client.Fail({ message: "bad" })));
            expect(Exit.isSuccess(exit) && exit.value).toBeInstanceOf(TestError);
            expect(Exit.isSuccess(exit) && exit.value.message).toBe("bad");
          });

          it("dies with the handler's defect", async () => {
            const exit = await call((client) => client.Die());
            expect(Exit.isFailure(exit) && Cause.squash(exit.cause)).toBe("boom");
          });

          it("streams every value, then the failure", async () => {
            const exit = await call((client) =>
              Effect.all([
                Stream.runCollect(client.StreamCount({ count: 3 })),
                Stream.runCollect(client.StreamEach({ count: 3 })),
                Stream.runCollect(client.StreamEmpty()),
                client.StreamFail({ count: 2 }).pipe(
                  Stream.runFold(
                    () => [] as Array<number>,
                    (all, n) => [...all, n],
                  ),
                  Effect.flip,
                ),
              ]),
            );
            expect(Exit.isSuccess(exit)).toBe(true);
            if (!Exit.isSuccess(exit)) return;
            const [count, each, empty, failure] = exit.value;
            expect([count, each, empty]).toEqual([[0, 1, 2], [0, 1, 2], []]);
            expect(failure).toBeInstanceOf(TestError);
          });

          it("sends headers, and middleware reads them", async () => {
            const exit = await call((client) =>
              Effect.all([
                RpcClient.withHeaders(client.Headers(), { "x-a": "1" }),
                RpcClient.withHeaders(client.WhoAmI(), { "x-user": "ann" }),
                Effect.flip(client.WhoAmI()),
              ]),
            );
            expect(Exit.isSuccess(exit)).toBe(true);
            if (!Exit.isSuccess(exit)) return;
            const [headers, name, unauthorized] = exit.value;
            expect(headers).toContainEqual(["x-a", "1"]);
            expect(name).toBe("ann");
            expect(unauthorized).toBeInstanceOf(Unauthorized);
          });

          it("parents the handler span on the client's, except over HTTP", async () => {
            const exit = await call((client) =>
              Effect.gen(function* () {
                const span = yield* client.Span();
                const parent = yield* Effect.currentParentSpan;
                return { span, traceId: parent.traceId };
              }).pipe(Effect.withSpan("caller")),
            );
            expect(Exit.isSuccess(exit)).toBe(true);
            if (!Exit.isSuccess(exit)) return;
            const { span, traceId } = exit.value;
            if (transport !== "http") {
              expect(span.traceId).toBe(traceId);
              expect(span.parentSpanId).not.toBeNull();
            } else {
              expect(span.traceId).not.toBe(traceId);
              expect(span.parentSpanId).toBeNull();
            }
          });

          it.runIf(transport !== "http")("interrupts a call and runs its finalizer", async () => {
            const k = key();
            const exit = await call((client) =>
              Effect.gen(function* () {
                const fiber = yield* Effect.forkChild(client.SlowEnsuring({ key: k }));
                yield* client.Wait({ key: `${k}:started` });
                yield* Fiber.interrupt(fiber);
                yield* client.Release({ key: `${k}:release` });
                // The client does not wait for the server's Exit, so poll the log the finalizer writes.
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
        });
      }
    });
  }
}
