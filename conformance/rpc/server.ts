// A real Effect RpcServer for the conformance group.
//
//   node conformance/rpc/server.ts <json|ndjson|jsonRpc|ndJsonRpc> [--no-fatal-defects] [--port=N]
//
// Serves the websocket protocol at /rpc and the HTTP protocol at /http on one
// port (ephemeral unless given, so a restarted server can come back on it) and the raw socket
// protocol on another, then prints
// `{"port":N,"socketPort":M}` as its first stdout line. With RSFX_TLS_CERT and RSFX_TLS_KEY
// (PEM file paths) set, the HTTP port serves https and wss instead.
import { NodeHttpServer, NodeRuntime, NodeSocketServer } from "@effect/platform-node";
import { Effect, Layer, Logger } from "effect";
import { HttpRouter, HttpServer } from "effect/http";
import { RpcSerialization, RpcServer } from "effect/rpc";
import { SocketServer } from "effect/socket";
import { readFileSync } from "node:fs";
import { createServer } from "node:http";
import { createServer as createSecureServer } from "node:https";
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
const port = Number(process.argv.find((arg) => arg.startsWith("--port="))?.slice(7) ?? 0);

const { RSFX_TLS_CERT: cert, RSFX_TLS_KEY: key } = process.env;
const makeServer = () =>
  cert && key
    ? createSecureServer({ cert: readFileSync(cert), key: readFileSync(key) })
    : createServer();

const Rpcs = Layer.mergeAll(
  RpcServer.layer(ConformanceRpcs, options).pipe(
    Layer.provide(RpcServer.layerProtocolWebsocket({ path: "/rpc" })),
  ),
  RpcServer.layer(ConformanceRpcs, options).pipe(
    Layer.provide(RpcServer.layerProtocolHttp({ path: "/http" })),
  ),
).pipe(Layer.provide([HandlersLive, AuthLive, serializations[name]]));

// The raw socket protocol: one TCP connection per client, messages framed by the serialization.
const SocketRpcs = RpcServer.layer(ConformanceRpcs, options).pipe(
  Layer.provide(RpcServer.layerProtocolSocketServer),
  Layer.provide([HandlersLive, AuthLive, serializations[name]]),
);

// `HttpRouter.serve`'s defaults, logger included: Effect's HTTP server makes a span for a request
// only when it runs some middleware. Its logs go nowhere, so stdout carries only the ports.
const App = Layer.mergeAll(
  HttpRouter.serve(Rpcs, { disableListenLog: true }).pipe(
    Layer.provideMerge(NodeHttpServer.layer(makeServer, { port, host: "127.0.0.1" })),
  ),
  SocketRpcs,
).pipe(
  Layer.provideMerge(NodeSocketServer.layer({ port: 0, host: "127.0.0.1" })),
  Layer.provide(Logger.layer([])),
);

Effect.gen(function* () {
  const server = yield* HttpServer.HttpServer;
  const socketServer = yield* SocketServer.SocketServer;
  if (!("port" in server.address) || !("port" in socketServer.address)) {
    return yield* Effect.die("expected TCP addresses");
  }
  console.log(JSON.stringify({ port: server.address.port, socketPort: socketServer.address.port }));
  return yield* Effect.never;
}).pipe(Effect.provide(App), NodeRuntime.runMain);
