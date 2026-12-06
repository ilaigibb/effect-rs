// A real Effect RpcServer for the conformance group.
//
//   node conformance/rpc/server.ts <json|ndjson|jsonRpc|ndJsonRpc> [--no-fatal-defects]
//
// Serves the websocket protocol at /rpc and the HTTP protocol at /http on an
// ephemeral port, then prints `{"port":N}` as its first stdout line.
import { NodeHttpServer, NodeRuntime } from "@effect/platform-node";
import { Effect, Layer } from "effect";
import { HttpRouter, HttpServer } from "effect/http";
import { RpcSerialization, RpcServer } from "effect/rpc";
import { createServer } from "node:http";
import { ConformanceRpcs } from "./contract.ts";
import { AuthLive, HandlersLive } from "./handlers.ts";

export const serializations = {
  json: RpcSerialization.layerJson,
  ndjson: RpcSerialization.layerNdjson,
  jsonRpc: RpcSerialization.layerJsonRpc(),
  ndJsonRpc: RpcSerialization.layerNdJsonRpc(),
} as const;

export type SerializationName = keyof typeof serializations;

const isSerialization = (name: string): name is SerializationName =>
  Object.hasOwn(serializations, name);

const name = process.argv[2] ?? "ndjson";
if (!isSerialization(name)) {
  console.error(
    `unknown serialization ${name}; expected one of ${Object.keys(serializations).join(", ")}`,
  );
  process.exit(2);
}
const options = { disableFatalDefects: process.argv.includes("--no-fatal-defects") };

const Rpcs = Layer.mergeAll(
  RpcServer.layer(ConformanceRpcs, options).pipe(
    Layer.provide(RpcServer.layerProtocolWebsocket({ path: "/rpc" })),
  ),
  RpcServer.layer(ConformanceRpcs, options).pipe(
    Layer.provide(RpcServer.layerProtocolHttp({ path: "/http" })),
  ),
).pipe(Layer.provide([HandlersLive, AuthLive, serializations[name]]));

const App = HttpRouter.serve(Rpcs, { disableListenLog: true, disableLogger: true }).pipe(
  Layer.provideMerge(NodeHttpServer.layer(createServer, { port: 0, host: "127.0.0.1" })),
);

Effect.gen(function* () {
  const server = yield* HttpServer.HttpServer;
  if (!("port" in server.address)) return yield* Effect.die("expected a TCP address");
  console.log(JSON.stringify({ port: server.address.port }));
  return yield* Effect.never;
}).pipe(Effect.provide(App), NodeRuntime.runMain);
