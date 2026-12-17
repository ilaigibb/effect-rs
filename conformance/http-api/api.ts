// The conformance HttpApi. `packages/effect/core/examples/http_api_conformance/` declares the
// same API in Rust; both servers answer the cases in `cases/` and must agree.
import { Context, Schema } from "effect";
import {
  HttpApi,
  HttpApiEndpoint,
  HttpApiError,
  HttpApiGroup,
  HttpApiMiddleware,
  HttpApiSchema,
  HttpApiSecurity,
} from "effect/http-api";

export class User extends Schema.Class<User>("User")({
  id: Schema.Int,
  name: Schema.String,
  email: Schema.optionalKey(Schema.String),
}) {}

export class UserNotFound extends Schema.TaggedError<UserNotFound>()(
  "UserNotFound",
  { id: Schema.Int },
  { httpApiStatus: 404 },
) {}

export class EmailTaken extends Schema.TaggedError<EmailTaken>()(
  "EmailTaken",
  { email: Schema.String },
  { httpApiStatus: 409 },
) {}

// No `httpApiStatus`: Effect answers these with 500.
export class NoStatusError extends Schema.TaggedError<NoStatusError>()("NoStatusError", {
  reason: Schema.String,
}) {}

export class Blocked extends Schema.TaggedError<Blocked>()(
  "Blocked",
  { by: Schema.String },
  { httpApiStatus: 403 },
) {}

export class CurrentUser extends Context.Service<CurrentUser, User>()("CurrentUser") {}

export class BearerAuth extends HttpApiMiddleware.Service<BearerAuth, { provides: CurrentUser }>()(
  "BearerAuth",
  { security: { bearer: HttpApiSecurity.bearer }, error: HttpApiError.Unauthorized },
) {}

export class KeyAuth extends HttpApiMiddleware.Service<KeyAuth, { provides: CurrentUser }>()(
  "KeyAuth",
  {
    security: {
      header: HttpApiSecurity.apiKey({ in: "header", key: "x-api-key" }),
      query: HttpApiSecurity.apiKey({ in: "query", key: "api_key" }),
      cookie: HttpApiSecurity.apiKey({ in: "cookie", key: "session" }),
    },
    error: HttpApiError.Unauthorized,
  },
) {}

export class BasicAuth extends HttpApiMiddleware.Service<BasicAuth, { provides: CurrentUser }>()(
  "BasicAuth",
  { security: { basic: HttpApiSecurity.basic }, error: HttpApiError.Unauthorized },
) {}

// A plain (non-security) middleware that can reject the request with its own error.
export class Gate extends HttpApiMiddleware.Service<Gate>()("Gate", { error: Blocked }) {}

const UserId = { id: Schema.Int };

export const CreateUser = Schema.Struct({
  name: Schema.String,
  email: Schema.optionalKey(Schema.String),
});

export class UsersGroup extends HttpApiGroup.make("users")
  .add(
    HttpApiEndpoint.get("get", "/:id", { params: UserId, success: User, error: UserNotFound }),
    HttpApiEndpoint.get("list", "/", {
      query: {
        search: Schema.optional(Schema.String),
        limit: Schema.optional(Schema.Int),
        tag: Schema.optional(Schema.Array(Schema.String)),
        cursor: Schema.OptionFromOptionalKey(Schema.String),
      },
      success: Schema.Array(User),
    }),
    HttpApiEndpoint.post("create", "/", {
      payload: CreateUser,
      success: User.pipe(HttpApiSchema.status(201)),
      error: EmailTaken,
    }),
    HttpApiEndpoint.patch("rename", "/:id", {
      params: UserId,
      headers: { "x-request-id": Schema.String },
      payload: Schema.Struct({ name: Schema.String }),
      success: User,
      error: [UserNotFound, HttpApiError.Forbidden],
    }),
    HttpApiEndpoint.delete("remove", "/:id", { params: UserId, error: UserNotFound }),
  )
  .prefix("/users") {}

export const Item = Schema.Struct({ n: Schema.Int });
export const FormData = Schema.Struct({ a: Schema.String, b: Schema.optional(Schema.String) });

export class MiscGroup extends HttpApiGroup.make("misc")
  .add(
    HttpApiEndpoint.get("noStatus", "/no-status", { error: NoStatusError }),
    HttpApiEndpoint.get("defect", "/defect", { success: Schema.String }),
    HttpApiEndpoint.get("builtin", "/builtin/:kind", {
      params: { kind: Schema.String },
      error: [
        HttpApiError.BadRequest,
        HttpApiError.NotFound,
        HttpApiError.Conflict,
        HttpApiError.ServiceUnavailable,
        HttpApiError.UnauthorizedNoContent,
      ],
    }),
    HttpApiEndpoint.post("text", "/text", {
      payload: Schema.String.pipe(HttpApiSchema.asText()),
      success: Schema.String.pipe(HttpApiSchema.asText()),
    }),
    HttpApiEndpoint.post("bytes", "/bytes", {
      payload: Schema.Uint8Array.pipe(HttpApiSchema.asUint8Array()),
      success: Schema.Uint8Array.pipe(HttpApiSchema.asUint8Array()),
    }),
    HttpApiEndpoint.post("stream", "/stream", {
      payload: HttpApiSchema.StreamUint8Array({ maxBytes: 16 }),
      success: HttpApiSchema.StreamUint8Array(),
    }),
    HttpApiEndpoint.post("form", "/form", {
      payload: FormData.pipe(HttpApiSchema.asFormUrlEncoded()),
      success: FormData,
    }),
    HttpApiEndpoint.post("multi", "/multi", {
      payload: [Item, FormData.pipe(HttpApiSchema.asFormUrlEncoded())],
      success: Schema.Union([Item, FormData]),
    }),
    HttpApiEndpoint.get("search", "/search", {
      payload: { q: Schema.String, page: Schema.optional(Schema.Int) },
      success: Schema.Struct({ q: Schema.String, page: Schema.optional(Schema.Int) }),
    }),
    HttpApiEndpoint.get("status", "/status/:which", {
      params: { which: Schema.String },
      success: [Item, FormData.pipe(HttpApiSchema.status(202)), HttpApiSchema.Created],
    }),
    HttpApiEndpoint.post("accepted", "/accepted", { success: HttpApiSchema.Accepted }),
    HttpApiEndpoint.get("numbers", "/numbers/:a/:b", {
      params: { a: Schema.Number, b: Schema.Int },
      query: { flag: Schema.optional(Schema.Boolean) },
      success: Schema.Struct({ sum: Schema.Number, flag: Schema.Boolean }),
    }),
    HttpApiEndpoint.get("ndjson", "/ndjson", {
      query: { count: Schema.Int },
      success: HttpApiSchema.StreamNdjson({ schema: Item }),
    }),
    HttpApiEndpoint.get("sse", "/sse", {
      query: { count: Schema.Int },
      success: HttpApiSchema.StreamSse({ data: Item }),
    }),
    HttpApiEndpoint.get("gated", "/gated").middleware(Gate),
    HttpApiEndpoint.get("files", "/files/*", {
      params: { "*": Schema.String },
      success: Schema.String.pipe(HttpApiSchema.asText()),
    }),
    // Same path, several methods; the POST is served by a raw handler.
    HttpApiEndpoint.post("hookPost", "/hook/:id", {
      params: { id: Schema.String },
      payload: Schema.String.pipe(HttpApiSchema.asText()),
      success: Schema.String.pipe(HttpApiSchema.asText()),
    }),
    HttpApiEndpoint.get("hookGet", "/hook/:id", {
      params: { id: Schema.String },
      success: Schema.String,
    }),
    HttpApiEndpoint.get("hookStatic", "/hook/static", { success: Schema.String }),
    HttpApiEndpoint.get("sseFail", "/sse-fail", {
      success: HttpApiSchema.StreamSse({ data: Item, error: Blocked }),
    }),
  )
  .prefix("/misc") {}

export class SecureGroup extends HttpApiGroup.make("secure")
  .add(
    HttpApiEndpoint.get("bearer", "/bearer", { success: User }).middleware(BearerAuth),
    HttpApiEndpoint.get("key", "/key", { success: User }).middleware(KeyAuth),
    HttpApiEndpoint.get("basic", "/basic", { success: User }).middleware(BasicAuth),
    // Middleware added last runs first.
    HttpApiEndpoint.get("both", "/both", { success: User }).middleware(BearerAuth).middleware(Gate),
    HttpApiEndpoint.get("item", "/item/:id", { params: UserId, success: User }).middleware(
      BearerAuth,
    ),
  )
  .prefix("/secure") {}

export class HealthGroup extends HttpApiGroup.make("health", { topLevel: true }).add(
  HttpApiEndpoint.get("health", "/health"),
) {}

export class Api extends HttpApi.make("conformance")
  .add(UsersGroup)
  .add(MiscGroup)
  .add(SecureGroup)
  .add(HealthGroup) {}
