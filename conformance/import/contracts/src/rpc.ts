// An RPC group written the way t3code writes its `WsRpcGroup`: dotted tags from a constant,
// payloads shared between RPCs, inline structs, unions, streams and a group middleware.
import * as Effect from "effect/Effect";
import * as Schema from "effect/Schema";
import * as SchemaTransformation from "effect/SchemaTransformation";
import * as Rpc from "effect/rpc/Rpc";
import * as RpcGroup from "effect/rpc/RpcGroup";
import * as RpcMiddleware from "effect/rpc/RpcMiddleware";
import { TodoId } from "./ids.ts";
import { NonBlank, Todo, TodoEvent, TodoNotFound } from "./todos.ts";

export const TODO_METHODS = {
  get: "todos.get",
  find: "todos.find",
  create: "todos.create",
  complete: "todos.complete",
  list: "todos.list",
  count: "todos.count",
  ping: "todos.ping",
  watch: "todos.watch",
  feed: "todos.feed",
  getConfig: "server.getConfig",
  parseNumber: "math.parseNumber",
  openThread: "threads.open",
  threadSettings: "threads.settings",
  unusedFields: "accounts.unused",
  never: "accounts.never",
  serverStatus: "servers.status",
  storedTags: "tags.stored",
  classifyCode: "codes.classify",
  tagCodes: "codes.tags",
  rawStatus: "servers.raw",
} as const;

// Shared by several RPCs, as t3code shares `PullRequestRef`.
export const TodoRef = Schema.Struct({ id: TodoId });

// Lenient the way t3code reads stored threads: a value this build cannot read becomes a fixed
// fallback instead of failing the whole thread.
export const StoredTags = Schema.Array(Schema.String).pipe(
  Schema.catchDecoding(() => Effect.succeedSome([])),
);

const LenientOpens = Schema.NullOr(
  Schema.Struct({ openedAt: Schema.Finite, score: Schema.Finite }),
).pipe(Schema.catchDecoding(() => Effect.succeedSome(null)));

export const ThreadStats = Schema.Struct({
  tags: StoredTags,
  opens: Schema.optional(LenientOpens),
  pinned: Schema.optionalKey(Schema.Boolean.pipe(Schema.catchDecoding(() => Effect.succeedNone))),
});

// Its fallback depends on what failed, which Rust cannot know.
export const IssueTags = Schema.Array(Schema.String).pipe(
  Schema.catchDecoding((issue) => Effect.succeedSome([String(issue)])),
);

// Filled in the way t3code reads settings an older build stored without them.
export const ThreadSettings = Schema.Struct({
  archived: Schema.Boolean.pipe(Schema.withDecodingDefault(Effect.succeed(false))),
  label: Schema.NullOr(Schema.String).pipe(Schema.withDecodingDefault(Effect.succeed("inbox"))),
  retries: Schema.Finite.pipe(Schema.withDecodingDefaultKey(Effect.succeed(2))),
  // The default is the encoded value: milliseconds, not a Duration.
  refreshEvery: Schema.DurationFromMillis.pipe(Schema.withDecodingDefault(Effect.succeed(60_000))),
  // `Unknown` takes `null` itself, so a present `null` stays.
  note: Schema.Unknown.pipe(Schema.withDecodingDefault(Effect.succeed("none"))),
});

// Fields the way Amberite mirrors Rust's `Option<Never>` and `Vec<Never>`: only null or empty.
export const UnusedFields = Schema.Struct({
  os: Schema.NullOr(Schema.Never),
  passkeys: Schema.Array(Schema.Never),
  organizations: Schema.Record(Schema.String, Schema.Never),
});

// As Amberite reads a Minecraft server's description: text, or any JSON object it passes on.
export const ServerStatus = Schema.Struct({
  description: Schema.optionalKey(Schema.Union([Schema.String, Schema.ObjectKeyword])),
  extra: Schema.ObjectKeyword,
});

// A list JavaScript checks cheaply, with its JSON form declared the way Effect's own
// declarations declare theirs.
const isList = (value: unknown): value is ReadonlyArray<string> => Array.isArray(value);
export const CheapTags = Schema.declare(isList, {
  toCodecJson: () =>
    Schema.link<ReadonlyArray<string>>()(
      Schema.Array(Schema.String),
      SchemaTransformation.passthrough(),
    ),
});

export const TagStore = Schema.Struct({ tags: CheapTags });

// The same list without a JSON form: Effect's codec takes any JSON, then runs `isList`.
export const GuardedTags = Schema.declare(isList);

// Effect checks the fallback against a check added after `catchDecoding`, and fails past it.
export const CheckedFallback = Schema.Struct({
  name: Schema.String.pipe(Schema.catchDecoding(() => Effect.succeedSome("anonymous"))).check(
    Schema.isMinLength(2),
  ),
});

// Its default changes every time it runs.
export const OpenedAt = Schema.Struct({
  at: Schema.Number.pipe(Schema.withDecodingDefault(Effect.sync(() => Date.now()))),
});

export const TodoFilter = Schema.Union([
  Schema.Struct({ type: Schema.Literal("all") }),
  Schema.Struct({ type: Schema.Literal("tagged"), tag: Schema.String }),
]);

// Members that differ only by a check, so both are a plain `String` in Rust. Effect picks the
// first member whose checks pass: "abcd" is the second.
export const Code = Schema.Union([Schema.String.check(Schema.isMaxLength(3)), Schema.String]);

export class TodoLocked extends Schema.TaggedError<TodoLocked>()("TodoLocked", {
  id: TodoId,
  until: Schema.String,
}) {}

export class Unauthorized extends Schema.TaggedError<Unauthorized>()("Unauthorized", {
  reason: Schema.String,
}) {}

export class TodoAuth extends RpcMiddleware.Service<TodoAuth>()("acme/TodoAuth", {
  error: Unauthorized,
}) {}

export const TodoRpcGroup = RpcGroup.make(
  Rpc.make(TODO_METHODS.get, { payload: TodoRef, success: Todo, error: TodoNotFound }),
  // Rust's handler returns `Option<Todo>`, as for a `NullOr` field.
  Rpc.make(TODO_METHODS.find, { payload: TodoRef, success: Schema.NullOr(Todo) }),
  Rpc.make(TODO_METHODS.create, {
    payload: {
      title: Schema.String,
      tags: Schema.Array(Schema.String),
      notes: Schema.optionalKey(Schema.String),
    },
    success: Todo,
  }),
  Rpc.make(TODO_METHODS.complete, {
    payload: TodoRef,
    error: Schema.Union([TodoNotFound, TodoLocked]),
  }),
  Rpc.make(TODO_METHODS.list, { payload: TodoFilter, success: Schema.Array(Todo) }),
  Rpc.make(TODO_METHODS.count, { success: Schema.Number }),
  Rpc.make(TODO_METHODS.ping),
  Rpc.make(TODO_METHODS.watch, {
    payload: TodoRef,
    success: TodoEvent,
    error: TodoNotFound,
    stream: true,
  }),
  Rpc.make(TODO_METHODS.feed, { payload: Schema.Struct({}), success: TodoEvent, stream: true }),
  Rpc.make(TODO_METHODS.getConfig, {
    payload: Schema.Struct({}),
    success: Schema.Struct({ version: Schema.String }),
  }),
  // Answers NaN and the infinities, which JSON has no number for.
  Rpc.make(TODO_METHODS.parseNumber, {
    payload: { text: Schema.String },
    success: Schema.Number,
  }),
  Rpc.make(TODO_METHODS.openThread, { payload: ThreadStats, success: ThreadStats }),
  Rpc.make(TODO_METHODS.threadSettings, { payload: ThreadSettings, success: ThreadSettings }),
  Rpc.make(TODO_METHODS.unusedFields, { payload: UnusedFields, success: UnusedFields }),
  // No payload decodes, so the handler never runs.
  Rpc.make(TODO_METHODS.never, { payload: Schema.Never }),
  Rpc.make(TODO_METHODS.serverStatus, { payload: ServerStatus, success: ServerStatus }),
  Rpc.make(TODO_METHODS.storedTags, { payload: TagStore, success: TagStore }),
  // Answers which member of `Code` the server decoded.
  Rpc.make(TODO_METHODS.classifyCode, {
    payload: { code: Code },
    success: Schema.Literals(["short", "any"]),
  }),
  // Parts that are no struct, holding what Effect checks: a template inside an array, and any
  // array or object.
  Rpc.make(TODO_METHODS.tagCodes, {
    payload: Schema.Array(Schema.TemplateLiteral(["code-", Schema.Number])),
  }),
  Rpc.make(TODO_METHODS.rawStatus, { payload: Schema.ObjectKeyword }),
).middleware(TodoAuth);

// RPCs Rust cannot make. Each group imports, and the RPC fails where Rust uses it.

export const FilteredRpcs = RpcGroup.make(
  Rpc.make("todos.rename", { payload: { id: TodoId, title: NonBlank } }),
);

export class ClientToken extends RpcMiddleware.Service<ClientToken>()("acme/ClientToken", {
  requiredForClient: true,
}) {}

export const ClientMiddlewareRpcs = RpcGroup.make(Rpc.make("todos.ping")).middleware(ClientToken);

export const ClashingRpcs = RpcGroup.make(Rpc.make("todos.get"), Rpc.make("todos_get"));

// Not a clash: a merged group's own payload field would take the Rust name of the RPC it shares.
export const TagRpcs = RpcGroup.make(Rpc.make("todos.tag", { payload: { name: Schema.String } }));
export const TaggingRpcs = TagRpcs.merge(
  RpcGroup.make(Rpc.make("todos", { payload: { tag: Schema.Struct({ color: Schema.String }) } })),
);

export const DefectRpcs = RpcGroup.make(Rpc.make("todos.ping", { defect: Schema.String }));

// Uses `NonBlank`, so Rust cannot make it either, and says `NonBlank` is why.
export const Rename = Schema.Struct({ id: TodoId, title: NonBlank });

// A Rust client calls `mixed.get`; a Rust server for the group must not build.
export const MixedRpcs = RpcGroup.make(
  Rpc.make("mixed.get", { payload: TodoRef, success: Todo, error: TodoNotFound }),
  Rpc.make("mixed.rename", { payload: Rename }),
);
