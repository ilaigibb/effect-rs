// Two real Effect servers of one engine, the twin of crates/hosts: CoreRpcs at /core and
// DesktopRpcs at /desktop, each with its own middleware, over websockets with JSON.
//
//   node conformance/import/rpc/hosts.ts      prints `{"port":N}`
//
// `runHostCalls` makes, with Effect's client, the calls crates/hosts makes with the Rust one.
import { NodeHttpServer, NodeRuntime } from "@effect/platform-node";
import { Cause, Context, DateTime, Effect, Exit, Layer, Option, Schema, Stream } from "effect";
import { HttpRouter, HttpServer } from "effect/http";
import { type Rpc, RpcClient, RpcSerialization, RpcServer } from "effect/rpc";
import { Socket } from "effect/socket";
import { createServer } from "node:http";
import {
  AuditDenied,
  Audited,
  CoreAuth,
  CoreRpcs,
  DesktopRpcs,
  DesktopSession,
  EngineRpcs,
  PresenceCard,
  Remote,
  SessionExpired,
  Surface,
} from "../contracts/src/hosts.ts";
import { TodoId } from "../contracts/src/ids.ts";
import type { UserId } from "../contracts/src/presence.ts";
import { TodoLocked, Unauthorized } from "../contracts/src/rpc.ts";
import { TodoNotFound } from "../contracts/src/todos.ts";
import { LOCKED, NOBODY, SEEDED, UNKNOWN, type Line } from "./calls.ts";

/** What a handler sees of the RPC it answers, which the Rust engine reads from `RpcContext`. */
const view = (rpc: Rpc.AnyWithProps) =>
  Effect.succeed({
    remote: Context.get(rpc.annotations, Remote),
    surface: Option.getOrNull(Context.getOption(rpc.annotations, Surface)),
    middleware: [...rpc.middlewares].map((middleware) => middleware.key),
  });

const engine = {
  "engine.install": ({ id }: { readonly id: TodoId }) =>
    id === SEEDED
      ? Effect.succeed(`installed ${id}`)
      : id === LOCKED
        ? Effect.fail(new TodoLocked({ id, until: "tomorrow" }))
        : Effect.fail(new TodoNotFound({ id })),
  "engine.progress": ({ id }: { readonly id: TodoId }) =>
    id === SEEDED
      ? Stream.make("downloading", "done")
      : Stream.make("looking").pipe(Stream.concat(Stream.fail(new TodoNotFound({ id })))),
  "engine.presence": ({ user }: { readonly user: UserId }) =>
    Effect.succeed({
      status: {
        user_id: user,
        profile_name: "Ann",
        last_update: DateTime.makeUnsafe("2026-12-11T10:00:00Z"),
      },
      note: "online",
      playing: { id: "1.21.4", stable: true },
    }),
  "engine.whois": (user: UserId) => Effect.succeed(user === NOBODY ? ("nobody" as UserId) : user),
  "engine.remote": (_: void, { rpc }: { readonly rpc: Rpc.AnyWithProps }) => view(rpc),
  "engine.local": (_: void, { rpc }: { readonly rpc: Rpc.AnyWithProps }) => view(rpc),
} satisfies Parameters<typeof EngineRpcs.toLayer>[0];

const Handlers = Layer.mergeAll(
  CoreRpcs.toLayer({
    ...engine,
    "core.status": () => Effect.succeed("serving"),
    "core.audit": (_, { rpc }) => view(rpc),
  }),
  DesktopRpcs.toLayer({ ...engine, "desktop.focus": () => Effect.void }),
  Layer.succeed(CoreAuth)(
    CoreAuth.of((effect, { headers }) =>
      headers["x-user"] === undefined
        ? Effect.fail(new Unauthorized({ reason: "no user" }))
        : effect,
    ),
  ),
  Layer.succeed(Audited)(
    Audited.of((effect, { headers }) =>
      headers["x-audit"] === undefined
        ? Effect.fail(new AuditDenied({ reason: "no audit" }))
        : effect,
    ),
  ),
  Layer.succeed(DesktopSession)(
    DesktopSession.of((effect, { headers }) =>
      headers["x-session"] === undefined
        ? Effect.fail(new SessionExpired({ since: "login" }))
        : effect,
    ),
  ),
);

const Failure = Schema.toCodecJson(
  Schema.Union([TodoNotFound, TodoLocked, Unauthorized, SessionExpired, AuditDenied]),
);

const failureOf = (cause: Cause.Cause<unknown>) => {
  const error = Cause.squash(cause);
  return Schema.is(Failure)(error)
    ? { failure: Schema.encodeUnknownSync(Failure)(error) }
    : { defect: String(error) };
};

const signedIn = <A, E, R>(effect: Effect.Effect<A, E, R>) =>
  RpcClient.withHeaders(effect, { "x-user": "ann", "x-session": "s1" });

/** A call's line. `encode` gives a success's JSON where Effect decodes it to more than JSON. */
const unary =
  <A, E, R>(call: string, effect: Effect.Effect<A, E, R>, encode = (value: A): unknown => value) =>
  (): Effect.Effect<Line, never, R> =>
    Effect.map(Effect.exit(effect), (exit) =>
      Exit.isSuccess(exit)
        ? { call, ok: encode(exit.value) ?? null }
        : { call, ...failureOf(exit.cause) },
    );

const encodeCard = Schema.encodeSync(Schema.toCodecJson(PresenceCard));

const streamed =
  <A, E, R>(call: string, values: Stream.Stream<A, E, R>, user: boolean) =>
  (): Effect.Effect<Line, never, R> =>
    Effect.gen(function* () {
      const items: Array<unknown> = [];
      const run = Stream.runForEach(values, (value) => Effect.sync(() => items.push(value)));
      const exit = yield* Effect.exit(user ? signedIn(run) : run);
      return Exit.isSuccess(exit) ? { call, items } : { call, ...failureOf(exit.cause), items };
    });

const connect = (port: number, path: string) =>
  RpcClient.layerProtocolSocket().pipe(
    Layer.provide(Socket.layerWebSocket(`ws://127.0.0.1:${port}/${path}`)),
    Layer.provide(Socket.layerWebSocketConstructorGlobal),
    Layer.provide(RpcSerialization.layerJson),
  );

/** The calls crates/hosts makes, in its order, through each group's own connection. */
export const runHostCalls = (port: number): Promise<Array<Line>> =>
  Effect.runPromise(
    Effect.gen(function* () {
      // Each group has its own connection, which lives as long as this scope.
      const toCore = yield* Layer.build(connect(port, "core"));
      const toDesktop = yield* Layer.build(connect(port, "desktop"));
      const core = yield* RpcClient.make(CoreRpcs).pipe(Effect.provide(toCore));
      const desktop = yield* RpcClient.make(DesktopRpcs).pipe(Effect.provide(toDesktop));
      const id = TodoId.make;
      const calls = [
        unary("core-install", signedIn(core["engine.install"]({ id: id(SEEDED) }))),
        unary("core-install-locked", signedIn(core["engine.install"]({ id: id(LOCKED) }))),
        unary("core-install-unknown", signedIn(core["engine.install"]({ id: id(UNKNOWN) }))),
        unary("core-install-anonymous", core["engine.install"]({ id: id(SEEDED) })),
        unary("core-status", signedIn(core["core.status"]())),
        // Its group's middleware runs before its own, as Effect runs a set's last first.
        unary("core-audit-anonymous", core["core.audit"]()),
        unary("core-audit-unaudited", signedIn(core["core.audit"]())),
        unary(
          "core-audit",
          RpcClient.withHeaders(signedIn(core["core.audit"]()), { "x-audit": "1" }),
        ),
        unary("desktop-install", signedIn(desktop["engine.install"]({ id: id(SEEDED) }))),
        unary("desktop-install-locked", signedIn(desktop["engine.install"]({ id: id(LOCKED) }))),
        unary("desktop-install-anonymous", desktop["engine.install"]({ id: id(SEEDED) })),
        unary(
          "core-presence",
          signedIn(core["engine.presence"]({ user: "a1B2c3D4" })),
          encodeCard,
        ),
        unary("desktop-presence-anonymous", desktop["engine.presence"]({ user: "a1B2c3D4" })),
        unary("desktop-focus", signedIn(desktop["desktop.focus"]())),
        streamed("core-progress", core["engine.progress"]({ id: id(SEEDED) }), true),
        streamed("core-progress-anonymous", core["engine.progress"]({ id: id(SEEDED) }), false),
        streamed("desktop-progress-unknown", desktop["engine.progress"]({ id: id(UNKNOWN) }), true),
        streamed(
          "desktop-progress-anonymous",
          desktop["engine.progress"]({ id: id(SEEDED) }),
          false,
        ),
      ];
      return yield* Effect.forEach(calls, (call) => call());
    }).pipe(Effect.scoped),
  );

if (import.meta.main) {
  const Rpcs = Layer.mergeAll(
    RpcServer.layer(CoreRpcs).pipe(
      Layer.provide(RpcServer.layerProtocolWebsocket({ path: "/core" })),
    ),
    RpcServer.layer(DesktopRpcs).pipe(
      Layer.provide(RpcServer.layerProtocolWebsocket({ path: "/desktop" })),
    ),
  ).pipe(Layer.provide([Handlers, RpcSerialization.layerJson]));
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
