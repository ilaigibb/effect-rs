// Real Effect handlers for the conformance group.
import { DateTime, Deferred, Effect, Layer, Option, Queue, Stream } from "effect";
import { FetchHttpClient, HttpClient } from "effect/http";
import { RpcClient, RpcSerialization } from "effect/rpc";
import { Socket } from "effect/socket";
import {
  AuthMiddleware,
  ConformanceRpcs,
  CurrentUser,
  TestError,
  Unauthorized,
} from "./contract.ts";

const gates = new Map<string, Deferred.Deferred<void>>();
const gate = (key: string) => {
  let deferred = gates.get(key);
  if (!deferred) {
    deferred = Deferred.makeUnsafe<void>();
    gates.set(key, deferred);
  }
  return deferred;
};
const wait = (key: string) => Deferred.await(gate(key));
const release = (key: string) => Deferred.succeed(gate(key), undefined);

const logs = new Map<string, Array<string>>();
const record = (key: string, entry: string) =>
  Effect.sync(() => {
    const log = logs.get(key) ?? [];
    log.push(entry);
    logs.set(key, log);
  });

const topics = new Map<string, Queue.Queue<string>>();
const topic = (key: string) =>
  Effect.suspend(() => {
    const existing = topics.get(key);
    if (existing) return Effect.succeed(existing);
    return Effect.tap(Queue.unbounded<string>(), (queue) =>
      Effect.sync(() => topics.set(key, queue)),
    );
  });

const range = (count: number) => Array.from({ length: count }, (_, i) => i);

export const HandlersLive = ConformanceRpcs.toLayer({
  Echo: ({ message }) => Effect.succeed({ message }),
  Add: ({ a, b }) => Effect.succeed(a + b),
  Void: () => Effect.void,
  Fail: ({ message }) => Effect.fail(new TestError({ message })),
  Die: () => Effect.die("boom"),
  Crash: () =>
    Effect.sync(() => {
      throw new Error("secret crash detail");
    }),
  StreamCount: ({ count }) => Stream.fromIterable(range(count)),
  StreamEach: ({ count }) => Stream.fromIterable(range(count)).pipe(Stream.rechunk(1)),
  StreamFail: ({ count }) =>
    Stream.fromIterable(range(count)).pipe(
      Stream.concat(Stream.fail(new TestError({ message: "stream failed" }))),
    ),
  StreamEmpty: () => Stream.empty,
  StreamNever: ({ key }) =>
    Stream.make(0).pipe(
      Stream.concat(
        Stream.fromEffect(
          record(key, "started").pipe(
            Effect.andThen(release(`${key}:started`)),
            Effect.andThen(Effect.never),
          ),
        ),
      ),
      Stream.ensuring(record(key, "finalized")),
    ),
  SlowEnsuring: ({ key }) =>
    Effect.andThen(release(`${key}:started`), Effect.never).pipe(
      Effect.ensuring(Effect.andThen(wait(`${key}:release`), record(key, "finalized"))),
    ),
  SlowScoped: ({ key }) =>
    Effect.gen(function* () {
      yield* Effect.addFinalizer(() =>
        Effect.andThen(wait(`${key}:release`), record(key, "finalized")),
      );
      yield* release(`${key}:started`);
      return yield* Effect.never;
    }),
  Uninterruptible: ({ key }) =>
    Effect.gen(function* () {
      yield* release(`${key}:started`);
      yield* wait(`${key}:release`);
      yield* record(key, "completed");
      return "done";
    }).pipe(Effect.uninterruptible),
  Stamp: () => Effect.succeed({ at: DateTime.makeUnsafe("2026-12-11T10:00:00Z") }),
  Wait: ({ key }) => Effect.as(wait(key), key),
  Release: ({ key }) => release(key),
  Record: ({ key }) => record(key, "recorded"),
  GetLog: ({ key }) => Effect.sync(() => logs.get(key) ?? []),
  Headers: (_, { headers }) =>
    Effect.succeed(
      Object.entries(headers).filter(([key]) => key.startsWith("x-")) as Array<[string, string]>,
    ),
  Span: () =>
    Effect.map(Effect.currentSpan, (span) => ({
      traceId: span.traceId,
      parentSpanId: Option.match(span.parent, {
        onNone: () => null,
        onSome: (parent) => parent.spanId,
      }),
      sampled: span.sampled,
    })),
  Propagate: ({ rpc, api }) =>
    Effect.gen(function* () {
      const handler = yield* Effect.currentSpan;
      const downstream = yield* Effect.scoped(
        Effect.flatMap(RpcClient.make(ConformanceRpcs), (client) => client.Span()),
      );
      const response = yield* HttpClient.get(api);
      const body = (yield* response.json) as { readonly traceId: string };
      return { handler: handler.traceId, rpc: downstream.traceId, api: body.traceId };
    }).pipe(
      Effect.provide([
        RpcClient.layerProtocolSocket().pipe(
          Layer.provide(Socket.layerWebSocket(`ws://${rpc}/rpc`)),
          Layer.provide(Socket.layerWebSocketConstructorGlobal),
          Layer.provide(RpcSerialization.layerNdjson),
        ),
        FetchHttpClient.layer,
      ]),
      Effect.orDie,
    ),
  WhoAmI: () => Effect.map(CurrentUser, (user) => user.name),
  "server.getConfig": () => Effect.void,
  Subscribe: ({ key }) =>
    Stream.unwrap(
      Effect.map(topic(key), (queue) =>
        Stream.make("snapshot").pipe(
          Stream.concat(Stream.fromQueue(queue)),
          Stream.ensuring(record(key, "unsubscribed")),
        ),
      ),
    ),
  Publish: ({ key, value }) =>
    Effect.flatMap(topic(key), (queue) => Effect.asVoid(Queue.offer(queue, value))),
});

export const AuthLive = Layer.succeed(AuthMiddleware)(
  AuthMiddleware.of((effect, { headers }) => {
    const name = headers["x-user"];
    return name === undefined
      ? Effect.fail(new Unauthorized({}))
      : Effect.provideService(effect, CurrentUser, { name });
  }),
);
