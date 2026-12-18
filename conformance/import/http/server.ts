// The real Effect server for `ShopApi`: the twin of crates/shop's `serve`. Run it with
// `node conformance/import/http/server.ts`; it prints `{"port":N}` as its first stdout line.
import * as Http from "node:http";
import { NodeHttpServer, NodeRuntime } from "@effect/platform-node";
import { Effect, Layer, Stream } from "effect";
import { HttpRouter, HttpServer } from "effect/http";
import { HttpApiBuilder, HttpApiError, HttpApiSchema } from "effect/http-api";
import { DIGITS, Item, ItemNotFound, OutOfStock, ShopApi } from "../contracts/src/shop.ts";

const items = [
  new Item({ id: 1, name: "Lamp", tags: ["home"] }),
  new Item({ id: 2, name: "Rope", tags: [] }),
];

const ItemsLive = HttpApiBuilder.group(ShopApi, "items", (handlers) =>
  handlers
    .handle("getItem", ({ params }) => {
      const item = items.find((item) => item.id === params.id);
      return item ? Effect.succeed(item) : Effect.fail(new ItemNotFound());
    })
    .handle("listItems", ({ query, headers }) => {
      let found = items
        .filter((item) => query.ids === undefined || query.ids.includes(String(item.id)))
        .filter(
          (item) => query.tags === undefined || item.tags.some((tag) => query.tags!.includes(tag)),
        )
        .filter(() => query.inStock !== false);
      if (query.limit !== undefined) found = found.slice(0, query.limit);
      const shop = headers["x-shop"];
      if (shop !== undefined) found.push(new Item({ id: 0, name: `shop:${shop}`, tags: [] }));
      return Effect.succeed(found);
    })
    .handle("createItem", ({ payload }) =>
      payload.name === "Lamp"
        ? Effect.fail(new HttpApiError.Conflict())
        : Effect.succeed(new Item({ id: 3, ...payload })),
    )
    .handle("buy", ({ params, payload }) => {
      if (params.id !== "1" && params.id !== "2") return Effect.fail(new ItemNotFound());
      return payload.quantity > 5
        ? Effect.fail(new OutOfStock({ id: Number(params.id), restock: "soon" }))
        : Effect.void;
    })
    .handle("removeItem", ({ params }) =>
      params.id === "1" ? Effect.void : Effect.fail(new HttpApiError.NotFound()),
    )
    .handle("receipt", ({ payload }) => Effect.succeed(payload))
    .handle("search", ({ payload }) => Effect.succeed({ [payload.q]: payload.page ?? 1 }))
    .handle("echo", ({ payload }) => Effect.succeed(payload))
    .handle("shout", ({ payload }) => Effect.succeed(payload.toUpperCase()))
    .handle("page", () => Effect.succeed("<p>shop</p>"))
    .handle("latin", () => Effect.succeed("shop"))
    .handle("labeled", () =>
      Effect.succeed(
        HttpApiSchema.withHeaders({
          body: "<p>shop</p>",
          headers: { "content-type": "text/html; charset=utf-8" },
        }),
      ),
    )
    .handle("part", ({ headers }) => {
      const [first, last] = headers.range.slice("bytes=".length).split("-").map(Number);
      return Effect.succeed(
        HttpApiSchema.withHeaders({
          body: Stream.make(new TextEncoder().encode(DIGITS.slice(first, last! + 1))),
          headers: { "content-range": `bytes ${first}-${last}/${DIGITS.length}` },
        }),
      );
    }),
);

const HealthLive = HttpApiBuilder.group(ShopApi, "health", (handlers) =>
  handlers.handle("health", () => Effect.succeed("ok" as const)),
);

const ServerLive = HttpRouter.serve(
  HttpApiBuilder.layer(ShopApi).pipe(Layer.provide([ItemsLive, HealthLive])),
  { disableListenLog: true, disableLogger: true },
).pipe(Layer.provideMerge(NodeHttpServer.layer(Http.createServer, { port: 0, host: "127.0.0.1" })));

const main = Effect.gen(function* () {
  const address = (yield* HttpServer.HttpServer).address;
  if (!("port" in address)) return yield* Effect.die("expected a TCP address");
  process.stdout.write(`${JSON.stringify({ port: address.port })}\n`);
  return yield* Effect.never;
});

NodeRuntime.runMain(Effect.provide(main, ServerLive));
