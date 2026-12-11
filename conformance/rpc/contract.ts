// The RPC group every conformance case runs against. The Rust twin lives in
// packages/effect/core/examples/rpc_conformance_server.rs and must behave the same.
import { Context, Schema } from "effect";
import { Rpc, RpcGroup, RpcMiddleware } from "effect/rpc";

export class TestError extends Schema.Error<TestError>("TestError")({
  _tag: Schema.tag("TestError"),
  message: Schema.String,
}) {}

export class Unauthorized extends Schema.Error<Unauthorized>("Unauthorized")({
  _tag: Schema.tag("Unauthorized"),
}) {}

export class CurrentUser extends Context.Service<CurrentUser, { readonly name: string }>()(
  "CurrentUser",
) {}

export class AuthMiddleware extends RpcMiddleware.Service<
  AuthMiddleware,
  { provides: CurrentUser }
>()("AuthMiddleware", { error: Unauthorized }) {}

const Key = { key: Schema.String };

export const ConformanceRpcs = RpcGroup.make(
  Rpc.make("Echo", {
    payload: { message: Schema.String },
    success: Schema.Struct({ message: Schema.String }),
  }),
  Rpc.make("Add", { payload: { a: Schema.Number, b: Schema.Number }, success: Schema.Number }),
  Rpc.make("Void"),
  Rpc.make("Fail", { payload: { message: Schema.String }, error: TestError }),
  Rpc.make("Die"),
  Rpc.make("Crash"),
  Rpc.make("StreamCount", {
    payload: { count: Schema.Number },
    success: Schema.Number,
    stream: true,
  }),
  Rpc.make("StreamEach", {
    payload: { count: Schema.Number },
    success: Schema.Number,
    stream: true,
  }),
  Rpc.make("StreamFail", {
    payload: { count: Schema.Number },
    success: Schema.Number,
    error: TestError,
    stream: true,
  }),
  Rpc.make("StreamEmpty", { success: Schema.Number, stream: true }),
  Rpc.make("StreamNever", { payload: Key, success: Schema.Number, stream: true }),
  Rpc.make("SlowEnsuring", { payload: Key }),
  Rpc.make("SlowScoped", { payload: Key }),
  Rpc.make("Uninterruptible", { payload: Key, success: Schema.String }),
  Rpc.make("Wait", { payload: Key, success: Schema.String }),
  Rpc.make("Release", { payload: Key }),
  Rpc.make("Record", { payload: Key }),
  Rpc.make("GetLog", { payload: Key, success: Schema.Array(Schema.String) }),
  Rpc.make("Headers", { success: Schema.Array(Schema.Tuple([Schema.String, Schema.String])) }),
  Rpc.make("Span", {
    success: Schema.Struct({
      traceId: Schema.String,
      parentSpanId: Schema.NullOr(Schema.String),
      sampled: Schema.Boolean,
    }),
  }),
  // Calls `Span` on the Effect server at `rpc` over websockets and GETs `api`, an Effect HttpApi
  // that answers with its span's trace id, reporting the trace each hop saw.
  Rpc.make("Propagate", {
    payload: { rpc: Schema.String, api: Schema.String },
    success: Schema.Struct({ handler: Schema.String, rpc: Schema.String, api: Schema.String }),
  }),
  Rpc.make("WhoAmI", { success: Schema.String }).middleware(AuthMiddleware),
  // Tags are any string, payloads may be empty structs, as in t3code.
  Rpc.make("server.getConfig", { payload: Schema.Struct({}) }),
  // Snapshot then live values, cleaned up in the stream's scope.
  Rpc.make("Subscribe", { payload: Key, success: Schema.String, stream: true }),
  Rpc.make("Publish", { payload: { key: Schema.String, value: Schema.String } }),
  Rpc.make("Stamp", { success: Schema.Struct({ at: Schema.DateTimeUtc }) }),
);
