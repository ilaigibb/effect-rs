// The calls a client makes to a `TodoRpcGroup` server, run by the real Effect RpcClient. The Rust
// client in crates/todo-rpc makes the same calls and prints the same lines, so each line is what
// a call gave: `{call, ok}`, `{call, failure}`, `{call, defect}`, or for a stream
// `{call, items, failure?}`, with values in their encoded JSON form.
import { Cause, Effect, Exit, Layer, Schema, Stream } from "effect";
import { FetchHttpClient } from "effect/http";
import { RpcClient, RpcSerialization } from "effect/rpc";
import { Socket } from "effect/socket";
import { TodoId } from "../contracts/src/ids.ts";
import { MixedRpcs, TodoLocked, TodoRpcGroup, Unauthorized } from "../contracts/src/rpc.ts";
import { Todo, TodoEvent, TodoNotFound } from "../contracts/src/todos.ts";

export const SEEDED = "0f8fad5b-d9cb-469f-a165-70867728950e";
export const LOCKED = "11111111-1111-4111-8111-111111111111";
export const UNKNOWN = "33333333-3333-4333-8333-333333333333";
export const NOBODY = "00000000";

export type Line = { readonly call: string } & Record<string, unknown>;
type Client = RpcClient.FromGroup<typeof TodoRpcGroup>;

const Failure = Schema.toCodecJson(Schema.Union([TodoNotFound, TodoLocked, Unauthorized]));
const encode =
  <S extends Schema.Top>(schema: S) =>
  (value: S["Type"]) =>
    Schema.encodeUnknownSync(Schema.toCodecJson(schema))(value) ?? null;

const failureOf = (cause: Cause.Cause<unknown>) => {
  const error = Cause.squash(cause);
  return Schema.is(Failure)(error)
    ? { failure: Schema.encodeUnknownSync(Failure)(error) }
    : { defect: String(error) };
};

const asUser = <A, E, R>(effect: Effect.Effect<A, E, R>) =>
  RpcClient.withHeaders(effect, { "x-user": "ann" });

const unary =
  <S extends Schema.Top, E, R>(call: string, effect: Effect.Effect<S["Type"], E, R>, success: S) =>
  (): Effect.Effect<Line, never, R> =>
    Effect.map(Effect.exit(effect), (exit) =>
      Exit.isSuccess(exit)
        ? { call, ok: encode(success)(exit.value) }
        : { call, ...failureOf(exit.cause) },
    );

// A stream reads the client's headers when it runs, so `user` sets them around the run.
const stream =
  <S extends Schema.Top, E, R>(
    call: string,
    values: Stream.Stream<S["Type"], E, R>,
    element: S,
    user = true,
  ) =>
  (): Effect.Effect<Line, never, R> =>
    Effect.gen(function* () {
      const items: Array<unknown> = [];
      const run = Stream.runForEach(values, (value) =>
        Effect.sync(() => items.push(encode(element)(value))),
      );
      const exit = yield* Effect.exit(user ? asUser(run) : run);
      return Exit.isSuccess(exit) ? { call, items } : { call, items, ...failureOf(exit.cause) };
    });

const id = (value: string) => TodoId.make(value);

// Over HTTP without framing the server answers once every exit is in, so an endless stream never
// answers, from Effect's server too: `feed` runs only where responses stream.
export const calls = (client: Client, streaming: boolean) => [
  unary("get", asUser(client["todos.get"]({ id: id(SEEDED) })), Todo),
  unary("get-unknown", asUser(client["todos.get"]({ id: id(UNKNOWN) })), Todo),
  unary("get-anonymous", client["todos.get"]({ id: id(SEEDED) }), Todo),
  unary("find", asUser(client["todos.find"]({ id: id(SEEDED) })), Schema.NullOr(Todo)),
  unary("find-unknown", asUser(client["todos.find"]({ id: id(UNKNOWN) })), Schema.NullOr(Todo)),
  unary(
    "create",
    asUser(client["todos.create"]({ title: "Write docs", tags: ["docs"], notes: "soon" })),
    Todo,
  ),
  unary("create-bare", asUser(client["todos.create"]({ title: "Write docs", tags: [] })), Todo),
  unary("complete", asUser(client["todos.complete"]({ id: id(SEEDED) })), Schema.Void),
  unary("complete-locked", asUser(client["todos.complete"]({ id: id(LOCKED) })), Schema.Void),
  unary("complete-unknown", asUser(client["todos.complete"]({ id: id(UNKNOWN) })), Schema.Void),
  unary("list-all", asUser(client["todos.list"]({ type: "all" })), Schema.Array(Todo)),
  unary(
    "list-rust",
    asUser(client["todos.list"]({ type: "tagged", tag: "rust" })),
    Schema.Array(Todo),
  ),
  unary("list-go", asUser(client["todos.list"]({ type: "tagged", tag: "go" })), Schema.Array(Todo)),
  unary("count", asUser(client["todos.count"]()), Schema.Number),
  unary("ping", asUser(client["todos.ping"]()), Schema.Void),
  unary(
    "config",
    asUser(client["server.getConfig"]({})),
    Schema.Struct({ version: Schema.String }),
  ),
  ...["NaN", "Infinity", "-Infinity"].map((text) =>
    unary(`parse-${text}`, asUser(client["math.parseNumber"]({ text })), Schema.Number),
  ),
  stream("watch", client["todos.watch"]({ id: id(SEEDED) }), TodoEvent),
  stream("watch-locked", client["todos.watch"]({ id: id(LOCKED) }), TodoEvent),
  stream("watch-unknown", client["todos.watch"]({ id: id(UNKNOWN) }), TodoEvent),
  stream("watch-anonymous", client["todos.watch"]({ id: id(SEEDED) }), TodoEvent, false),
  // Taking one value of an endless stream interrupts the rest.
  ...(streaming ? [stream("feed", Stream.take(client["todos.feed"]({}), 1), TodoEvent)] : []),
];

export type Transport = "websocket" | "http";

const serializations = {
  json: RpcSerialization.layerJson,
  ndjson: RpcSerialization.layerNdjson,
} as const;
export type SerializationName = keyof typeof serializations;

/** Makes every call, one at a time, over one connection to the server at `port`. */
export const runCalls = (port: number, transport: Transport, serialization: SerializationName) => {
  const protocol =
    transport === "websocket"
      ? RpcClient.layerProtocolSocket().pipe(
          Layer.provide(Socket.layerWebSocket(`ws://127.0.0.1:${port}/rpc`)),
          Layer.provide(Socket.layerWebSocketConstructorGlobal),
        )
      : RpcClient.layerProtocolHttp({ url: `http://127.0.0.1:${port}/http` }).pipe(
          Layer.provide(FetchHttpClient.layer),
        );
  return Effect.runPromise(
    Effect.scoped(
      Effect.flatMap(RpcClient.make(TodoRpcGroup), (client) =>
        Effect.forEach(
          calls(client, transport === "websocket" || serialization === "ndjson"),
          (call) => call(),
        ),
      ),
    ).pipe(Effect.provide(protocol.pipe(Layer.provide(serializations[serialization])))),
  );
};

/** The calls Rust can make to a `MixedRpcs` server, over websockets at /mixed. */
export const runMixedCalls = (port: number, serialization: SerializationName) =>
  Effect.runPromise(
    Effect.scoped(
      Effect.flatMap(RpcClient.make(MixedRpcs), (client) =>
        Effect.forEach(
          [
            unary("mixed-get", client["mixed.get"]({ id: id(SEEDED) }), Todo),
            unary("mixed-get-unknown", client["mixed.get"]({ id: id(UNKNOWN) }), Todo),
          ],
          (call) => call(),
        ),
      ),
    ).pipe(
      Effect.provide(
        RpcClient.layerProtocolSocket().pipe(
          Layer.provide(Socket.layerWebSocket(`ws://127.0.0.1:${port}/mixed`)),
          Layer.provide(Socket.layerWebSocketConstructorGlobal),
          Layer.provide(serializations[serialization]),
        ),
      ),
    ),
  );
