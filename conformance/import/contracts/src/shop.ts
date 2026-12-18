// An HttpApi Rust serves and calls through `import!`, covering each encoding and error case
// Effect's client and server agree on. Its Effect twin is conformance/import/http/server.ts.
import { Schema } from "effect";
import {
  HttpApi,
  HttpApiEndpoint,
  HttpApiError,
  HttpApiGroup,
  HttpApiSchema,
} from "effect/http-api";

export class Item extends Schema.Class<Item>("Item")({
  id: Schema.Int,
  name: Schema.String,
  tags: Schema.Array(Schema.String),
}) {}

/** Answered as an empty 404, as Modrinth answers a missing id. */
export class ItemNotFound extends Schema.TaggedError<ItemNotFound>()("ItemNotFound", {}) {}

export class OutOfStock extends Schema.TaggedError<OutOfStock>()("OutOfStock", {
  id: Schema.Int,
  restock: Schema.optionalKey(Schema.String),
}) {}

const itemNotFound = ItemNotFound.pipe(
  HttpApiSchema.status(404),
  HttpApiSchema.asNoContent({ decode: () => new ItemNotFound() }),
);

const Tags = Schema.fromJsonString(Schema.Array(Schema.String));

const Items = HttpApiGroup.make("items")
  .add(
    HttpApiEndpoint.get("getItem", "/items/:id", {
      params: { id: Schema.Int },
      success: Item,
      error: itemNotFound,
    }),
  )
  .add(
    HttpApiEndpoint.get("listItems", "/items", {
      query: Schema.Struct({
        limit: Schema.optionalKey(Schema.Int.check(Schema.isGreaterThanOrEqualTo(0))),
        inStock: Schema.optionalKey(Schema.Boolean),
        tags: Schema.optionalKey(Tags),
        ids: Schema.optionalKey(Schema.Array(Schema.String)),
      }).pipe(Schema.encodeKeys({ inStock: "in_stock" })),
      headers: { "x-shop": Schema.optionalKey(Schema.String) },
      success: Schema.Array(Item),
    }),
  )
  .add(
    HttpApiEndpoint.post("createItem", "/items", {
      payload: Schema.Struct({ name: Schema.String, tags: Schema.Array(Schema.String) }),
      success: Item.pipe(HttpApiSchema.status(201)),
      error: HttpApiError.Conflict,
    }),
  )
  .add(
    HttpApiEndpoint.post("buy", "/items/:id/buy", {
      params: { id: Schema.String },
      payload: { quantity: Schema.Int },
      success: HttpApiSchema.Created,
      error: [itemNotFound, OutOfStock.pipe(HttpApiSchema.status(409))],
    }),
  )
  .add(
    HttpApiEndpoint.delete("removeItem", "/items/:id", {
      params: { id: Schema.String },
      error: HttpApiError.NotFound,
    }),
  )
  .add(
    HttpApiEndpoint.post("receipt", "/items/:id/receipt", {
      params: { id: Schema.Int },
      payload: HttpApiSchema.StreamUint8Array({ maxBytes: 64 }),
      success: HttpApiSchema.StreamUint8Array(),
    }),
  )
  .add(
    HttpApiEndpoint.get("search", "/search", {
      payload: { q: Schema.String, page: Schema.optionalKey(Schema.Int) },
      success: Schema.Record(Schema.String, Schema.Int),
    }),
  )
  .add(
    HttpApiEndpoint.post("echo", "/echo", {
      payload: Schema.Uint8Array.pipe(HttpApiSchema.asUint8Array()),
      success: Schema.Uint8Array.pipe(HttpApiSchema.asUint8Array()),
    }),
  )
  .add(
    HttpApiEndpoint.post("shout", "/shout", {
      payload: Schema.String.pipe(HttpApiSchema.asText()),
      success: Schema.String.pipe(HttpApiSchema.asText(), HttpApiSchema.status(201)),
    }),
  )
  .add(
    HttpApiEndpoint.get("page", "/page", {
      success: Schema.String.pipe(HttpApiSchema.asText({ contentType: "text/html" })),
    }),
  )
  .add(
    HttpApiEndpoint.get("latin", "/latin", {
      success: Schema.String.pipe(
        HttpApiSchema.asText({ contentType: "text/plain; charset=latin1" }),
      ),
    }),
  )
  .add(
    /** Answers with its own `content-type`, which replaces the one its body declares. */
    HttpApiEndpoint.get("labeled", "/labeled", {
      success: HttpApiSchema.WithHeaders(
        Schema.String.pipe(HttpApiSchema.asText({ contentType: "text/html" })),
        { "content-type": Schema.String },
      ).pipe(HttpApiSchema.asText({ contentType: "text/html" })),
    }),
  )
  .add(
    /** The bytes of `DIGITS` that a `Range` of `bytes=<first>-<last>` names. */
    HttpApiEndpoint.get("part", "/digits", {
      headers: { range: Schema.String },
      success: HttpApiSchema.WithHeaders(
        HttpApiSchema.StreamUint8Array().pipe(HttpApiSchema.status(206)),
        { "content-range": Schema.String },
      ),
    }),
  );

export const DIGITS = "0123456789";

const Health = HttpApiGroup.make("health", { topLevel: true }).add(
  HttpApiEndpoint.get("health", "/health", { success: Schema.Literal("ok") }),
);

export class ShopApi extends HttpApi.make("shop").add(Items).add(Health) {}

/** An endpoint Rust cannot make, which `crates/unusable` names. */
export class TallyApi extends HttpApi.make("tally").add(
  HttpApiGroup.make("counts")
    .add(HttpApiEndpoint.get("read", "/count", { success: Schema.Int }))
    .add(
      HttpApiEndpoint.post("bump", "/count", {
        success: [Schema.Int, Schema.String.pipe(HttpApiSchema.status(202))],
      }),
    ),
) {}

class Missing extends Schema.TaggedError<Missing>()("Problem", { reason: Schema.Literal("missing") }) {}
class Taken extends Schema.TaggedError<Taken>()("Problem", { reason: Schema.Literal("taken") }) {}

/**
 * Names that meet in Rust and endpoints Rust cannot make, which `crates/unusable` imports: the
 * endpoints that work still compile and call, and serving the API names every reason.
 */
export class ClashingApi extends HttpApi.make("clashing")
  .add(HttpApiGroup.make("foo-bar").add(HttpApiEndpoint.get("a", "/a")))
  .add(HttpApiGroup.make("foo_bar").add(HttpApiEndpoint.get("b", "/b")))
  .add(HttpApiGroup.make("!!!"))
  .add(HttpApiGroup.make("http").add(HttpApiEndpoint.get("c", "/c")))
  .add(HttpApiGroup.make("root", { topLevel: true }).add(HttpApiEndpoint.get("ping", "/ping")))
  .add(
    HttpApiGroup.make("odd")
      .add(HttpApiEndpoint.get("new", "/new"))
      .add(HttpApiEndpoint.get("client", "/client"))
      .add(HttpApiEndpoint.get("x-y", "/x1"))
      .add(HttpApiEndpoint.get("x_y", "/x2"))
      .add(HttpApiEndpoint.get("file", "/files/:id.json", { params: { id: Schema.String } }))
      .add(
        HttpApiEndpoint.post("vendor", "/vendor", {
          payload: Schema.Struct({ a: Schema.String }).pipe(
            HttpApiSchema.asJson({ contentType: "application/vnd.acme+json" }),
          ),
        }),
      )
      .add(
        HttpApiEndpoint.get("garbled", "/garbled", {
          success: Schema.String.pipe(
            HttpApiSchema.asText({ contentType: "text/plain\nx-injected: 1" }),
          ),
        }),
      )
      .add(
        HttpApiEndpoint.get("greet", "/greet", {
          success: HttpApiSchema.WithHeaders(Schema.String.pipe(HttpApiSchema.asText()), {
            "x-greeting": Schema.String,
          }).pipe(HttpApiSchema.asJson()),
        }),
      )
      .add(
        HttpApiEndpoint.get("problem", "/problem", {
          error: [Missing.pipe(HttpApiSchema.status(404)), Taken.pipe(HttpApiSchema.status(409))],
        }),
      )
      .add(HttpApiEndpoint.get("fine", "/fine"))
      // Effect matches media types without case or parameters, so these are rsfx's own.
      .add(
        HttpApiEndpoint.post("shout", "/shout", {
          payload: Schema.String.pipe(HttpApiSchema.asText({ contentType: "Text/Plain; charset=utf-8" })),
          success: Schema.String.pipe(HttpApiSchema.asText({ contentType: "Text/Plain" })),
        }),
      )
      .add(
        HttpApiEndpoint.post("blob", "/blob", {
          payload: HttpApiSchema.StreamUint8Array({ contentType: "Application/Octet-Stream" }),
          success: Schema.Uint8Array.pipe(
            HttpApiSchema.asUint8Array({ contentType: "Application/Octet-Stream" }),
          ),
        }),
      ),
  ) {}
