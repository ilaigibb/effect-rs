// The real Effect RpcClient, run against the Effect conformance server and the Rust one. Each
// assertion must hold for both: the Rust server passes only if Effect's own client cannot tell.
import { Effect, Layer } from "effect";
import { FetchHttpClient } from "effect/http";
import { RpcClient, RpcSerialization } from "effect/rpc";
import { Socket } from "effect/socket";
import { NodeSocket } from "@effect/platform-node";
import { afterAll, beforeAll, describe } from "vite-plus/test";
import { type Call, describeCalls } from "./client-calls.ts";
import { ConformanceRpcs } from "./contract.ts";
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
          const call: Call = (body) =>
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

          describeCalls(transport, call, key);
        });
      }
    });
  }
}
