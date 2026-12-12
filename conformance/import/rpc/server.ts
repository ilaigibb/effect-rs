// A real Effect RpcServer for the imported `TodoRpcGroup`. Its Rust twin is
// crates/todo-rpc/src/main.rs, which serves the group imported with `import!`.
//
//   node conformance/import/rpc/server.ts <json|ndjson|jsonRpc|ndJsonRpc>
//
// Serves websockets at /rpc and HTTP at /http on an ephemeral port and prints `{"port":N}`.
// `MixedRpcs`, which Rust can only partly make, is at /mixed over websockets.
import { NodeHttpServer, NodeRuntime } from "@effect/platform-node";
import { DateTime, Effect, Layer, Schema, Stream } from "effect";
import { HttpRouter, HttpServer } from "effect/http";
import { RpcSerialization, RpcServer } from "effect/rpc";
import { createServer } from "node:http";
import { TodoId } from "../contracts/src/ids.ts";
import {
  Code,
  MixedRpcs,
  TodoAuth,
  TodoLocked,
  TodoRpcGroup,
  Unauthorized,
} from "../contracts/src/rpc.ts";
import { Todo, TodoNotFound } from "../contracts/src/todos.ts";
import { LOCKED, SEEDED } from "./calls.ts";

const CREATED = "22222222-2222-4222-8222-222222222222";

const seeded = new Todo({
  id: TodoId.make(SEEDED),
  title: "Ship rsfx",
  completed: false,
  priority: "high",
  assignee: null,
  tags: ["rust"],
});

const notFound = (id: string) => new TodoNotFound({ id: TodoId.make(id) });

const Handlers = TodoRpcGroup.toLayer({
  "todos.get": ({ id }) => (id === SEEDED ? Effect.succeed(seeded) : Effect.fail(notFound(id))),
  "todos.find": ({ id }) => Effect.succeed(id === SEEDED ? seeded : null),
  "todos.create": ({ title, tags, notes }) =>
    Effect.succeed(
      new Todo({
        id: TodoId.make(CREATED),
        title,
        completed: false,
        priority: "normal",
        assignee: null,
        tags,
        ...(notes === undefined ? {} : { notes }),
      }),
    ),
  "todos.complete": ({ id }) =>
    id === SEEDED
      ? Effect.void
      : id === LOCKED
        ? Effect.fail(new TodoLocked({ id: TodoId.make(id), until: "tomorrow" }))
        : Effect.fail(notFound(id)),
  "todos.list": (filter) =>
    Effect.succeed(filter.type === "all" || seeded.tags.includes(filter.tag) ? [seeded] : []),
  "todos.count": () => Effect.succeed(1),
  "todos.ping": () => Effect.void,
  "todos.watch": ({ id }) =>
    id === SEEDED
      ? Stream.make(
          { type: "created" as const, todo: seeded },
          {
            type: "completed" as const,
            id: TodoId.make(SEEDED),
            at: DateTime.makeUnsafe("2026-01-01T00:00:00.000Z"),
          },
        )
      : id === LOCKED
        ? Stream.make({ type: "deleted" as const, id: TodoId.make(id) }).pipe(
            Stream.concat(Stream.fail(notFound(id))),
          )
        : Stream.fail(notFound(id)),
  "todos.feed": () =>
    Stream.make({ type: "deleted" as const, id: TodoId.make(SEEDED) }).pipe(
      Stream.concat(Stream.never),
    ),
  "server.getConfig": () => Effect.succeed({ version: "1.0.0" }),
  "math.parseNumber": ({ text }) => Effect.succeed(Number(text)),
  "threads.open": (stats) => Effect.succeed(stats),
  "threads.settings": (settings) => Effect.succeed(settings),
  "accounts.unused": (fields) => Effect.succeed(fields),
  "accounts.never": () => Effect.void,
  "servers.status": (status) => Effect.succeed(status),
  "tags.stored": (stored) => Effect.succeed(stored),
  "codes.classify": ({ code }) =>
    Effect.succeed(
      Code.members.findIndex((member) => Schema.is(member)(code)) === 0 ? "short" : "any",
    ),
  "codes.tags": () => Effect.void,
  "servers.raw": () => Effect.void,
});

const MixedHandlers = MixedRpcs.toLayer({
  "mixed.get": ({ id }) => (id === SEEDED ? Effect.succeed(seeded) : Effect.fail(notFound(id))),
  "mixed.rename": () => Effect.void,
});

const Auth = Layer.succeed(TodoAuth)(
  TodoAuth.of((effect, { headers }) =>
    headers["x-user"] === undefined ? Effect.fail(new Unauthorized({ reason: "no user" })) : effect,
  ),
);

const serializations = {
  json: RpcSerialization.layerJson,
  ndjson: RpcSerialization.layerNdjson,
  jsonRpc: RpcSerialization.layerJsonRpc(),
  ndJsonRpc: RpcSerialization.layerNdJsonRpc(),
} as const;

if (import.meta.main) {
  const name = process.argv[2] ?? "ndjson";
  if (!Object.hasOwn(serializations, name)) throw new Error(`unknown serialization ${name}`);
  const serialization = serializations[name as keyof typeof serializations];
  const Rpcs = Layer.mergeAll(
    RpcServer.layer(TodoRpcGroup).pipe(
      Layer.provide(RpcServer.layerProtocolWebsocket({ path: "/rpc" })),
    ),
    RpcServer.layer(TodoRpcGroup).pipe(
      Layer.provide(RpcServer.layerProtocolHttp({ path: "/http" })),
    ),
    RpcServer.layer(MixedRpcs).pipe(
      Layer.provide(RpcServer.layerProtocolWebsocket({ path: "/mixed" })),
    ),
  ).pipe(Layer.provide([Handlers, MixedHandlers, Auth, serialization]));
  const App = HttpRouter.serve(Rpcs, { disableListenLog: true, disableLogger: true }).pipe(
    Layer.provideMerge(NodeHttpServer.layer(createServer, { port: 0, host: "127.0.0.1" })),
  );
  Effect.gen(function* () {
    const server = yield* HttpServer.HttpServer;
    if (!("port" in server.address)) return yield* Effect.die("expected a TCP address");
    console.log(JSON.stringify({ port: server.address.port }));
    return yield* Effect.never;
  }).pipe(Effect.provide(App), NodeRuntime.runMain);
}
