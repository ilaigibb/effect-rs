// One trace from the real Effect client, through a handler on each server, to an Effect RPC
// server and an Effect HttpApi the handler calls. Swapping the middle server for Rust must leave
// the trace exactly as Effect leaves it.
import { NodeHttpServer } from "@effect/platform-node";
import { Context, Effect, Exit, Layer, Logger, Schema, Scope } from "effect";
import { FetchHttpClient, HttpRouter, HttpServer } from "effect/http";
import { HttpApi, HttpApiBuilder, HttpApiEndpoint, HttpApiGroup } from "effect/http-api";
import { RpcClient, RpcSerialization } from "effect/rpc";
import { Socket } from "effect/socket";
import { createServer } from "node:http";
import { afterAll, beforeAll, describe, expect, it } from "vite-plus/test";
import { ConformanceRpcs } from "./contract.ts";
import { type Implementation, implementations, type Server, startServer } from "./probe.ts";

const TraceApi = HttpApi.make("trace").add(
  HttpApiGroup.make("trace").add(
    HttpApiEndpoint.get("trace", "/trace", { success: Schema.Struct({ traceId: Schema.String }) }),
  ),
);

const TraceApiLive = HttpRouter.serve(
  HttpApiBuilder.layer(TraceApi).pipe(
    Layer.provide(
      HttpApiBuilder.group(TraceApi, "trace", (handlers) =>
        handlers.handle("trace", () =>
          Effect.orDie(Effect.map(Effect.currentSpan, (span) => ({ traceId: span.traceId }))),
        ),
      ),
    ),
  ),
  // Effect's server only makes a span for a request when it runs some middleware, so the logger
  // stays on and logs nowhere.
  { disableListenLog: true },
).pipe(
  Layer.provideMerge(NodeHttpServer.layer(createServer, { port: 0, host: "127.0.0.1" })),
  Layer.provide(Logger.layer([])),
);

type Transport = "websocket" | "http";

describe("trace propagation", () => {
  const servers = {} as Record<Implementation, Server>;
  const apiScope = Effect.runSync(Scope.make());
  let api = "";
  beforeAll(async () => {
    const [effect, rust, context] = await Promise.all([
      startServer("effect", "ndjson"),
      startServer("rust", "ndjson"),
      Effect.runPromise(Layer.buildWithScope(TraceApiLive, apiScope)),
    ]);
    servers.effect = effect;
    servers.rust = rust;
    const address = Context.get(context, HttpServer.HttpServer).address;
    if (!("port" in address)) throw new Error("expected a TCP address");
    api = `http://127.0.0.1:${address.port}/trace`;
  }, 300_000);
  afterAll(async () => {
    servers.effect?.stop();
    servers.rust?.stop();
    await Effect.runPromise(Scope.close(apiScope, Exit.void));
  });

  const protocol = (transport: Transport, server: Server) =>
    transport === "websocket"
      ? RpcClient.layerProtocolSocket().pipe(
          Layer.provide(Socket.layerWebSocket(`ws://127.0.0.1:${server.port}/rpc`)),
          Layer.provide(Socket.layerWebSocketConstructorGlobal),
        )
      : RpcClient.layerProtocolHttp({ url: `http://127.0.0.1:${server.port}/http` }).pipe(
          Layer.provide(FetchHttpClient.layer),
        );

  /** Which hops share a trace: the caller's with the handler's, the handler's with each callee's. */
  const traceThrough = async (implementation: Implementation, transport: Transport) => {
    const exit = await Effect.runPromiseExit(
      Effect.gen(function* () {
        const client = yield* RpcClient.make(ConformanceRpcs);
        const report = yield* client.Propagate({ rpc: `127.0.0.1:${servers.effect.port}`, api });
        const caller = yield* Effect.currentParentSpan;
        return {
          handler: report.handler === caller.traceId,
          rpc: report.rpc === report.handler,
          api: report.api === report.handler,
        };
      }).pipe(
        Effect.withSpan("caller"),
        Effect.scoped,
        Effect.provide(
          protocol(transport, servers[implementation]).pipe(
            Layer.provide(RpcSerialization.layerNdjson),
          ),
        ),
      ),
    );
    if (Exit.isFailure(exit)) throw new Error(`${implementation} over ${transport}: ${exit.cause}`);
    return exit.value;
  };

  for (const transport of ["websocket", "http"] as const) {
    it(`crosses a Rust handler as it crosses an Effect one, over ${transport}`, async () => {
      const [effect, rust] = await Promise.all(
        implementations.map((implementation) => traceThrough(implementation, transport)),
      );
      // Effect's HTTP protocol drops the caller's span, so its handler starts a new trace.
      expect(effect).toEqual({ handler: transport === "websocket", rpc: true, api: true });
      expect(rust).toEqual(effect);
    }, 60_000);
  }
});
