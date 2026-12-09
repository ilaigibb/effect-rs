// Stands in for a Rust program in test mode, so RustProgram's own tests need no cargo build:
//   serve        serves `Echo`, says where it listens, and exits once its stdin closes
//   frames       like serve, but says it takes `Rsfx` frames, as a `testing` build does
//   stubborn     like serve, but keeps running after its stdin closes
//   silent       never says where it listens
//   crash-early  writes to stderr and exits with code 3 before it listens
import { NodeHttpServer, NodeRuntime } from "@effect/platform-node";
import { Effect, Layer } from "effect";
import { HttpRouter, HttpServer } from "effect/http";
import { RpcSerialization, RpcServer } from "effect/rpc";
import { createServer } from "node:http";
import { Echo } from "./echo.ts";

const mode = process.argv[2] ?? "serve";
if (process.env.RSFX_TEST !== "1") {
  console.error("RSFX_TEST is not 1");
  process.exit(5);
}
if (mode === "crash-early") {
  console.error("boom");
  process.exit(3);
}

const stdinClosed = new Promise<void>((resolve) => {
  process.stdin.on("end", resolve);
  process.stdin.resume();
});

const Handlers = Echo.toLayer({
  echo: ({ text }) => (text === "exit" ? Effect.sync(() => process.exit(4)) : Effect.succeed(text)),
  pid: () => Effect.succeed(process.pid),
});
const App = HttpRouter.serve(
  RpcServer.layer(Echo).pipe(
    Layer.provide(RpcServer.layerProtocolWebsocket({ path: "/rpc" })),
    Layer.provide([Handlers, RpcSerialization.layerJson]),
  ),
  { disableListenLog: true, disableLogger: true },
).pipe(Layer.provideMerge(NodeHttpServer.layer(createServer, { port: 0, host: "127.0.0.1" })));

Effect.gen(function* () {
  const server = yield* HttpServer.HttpServer;
  if (!("port" in server.address)) return yield* Effect.die("expected a TCP address");
  if (mode !== "silent") {
    const address = `127.0.0.1:${server.address.port}`;
    console.log(JSON.stringify({ rsfx: "listening", address, frames: mode === "frames" }));
  }
  yield* Effect.promise(() => stdinClosed);
  if (mode === "stubborn") return yield* Effect.never;
  console.log(JSON.stringify({ cleaned: "server" }));
}).pipe(Effect.provide(App), NodeRuntime.runMain);
