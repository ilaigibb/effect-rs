// The real Effect HttpApiClient against both servers, with the same assertions for each.
import { Cause, Effect, Exit, Option, Stream } from "effect";
import { FetchHttpClient, HttpClient, HttpClientRequest } from "effect/http";
import { HttpApiClient } from "effect/http-api";
import { afterAll, beforeAll, describe, expect, test } from "vite-plus/test";
import { Api } from "./api.ts";
import { startEffect, startRust, type Server } from "./servers.ts";

const servers = new Map<Server["name"], Server>();

beforeAll(async () => {
  const started = await Promise.all([startEffect(), startRust()]);
  for (const server of started) servers.set(server.name, server);
}, 300_000);

afterAll(() => {
  for (const server of servers.values()) server.stop();
});

// A JSON-shaped summary of what the caller sees: the value, the typed error, or the kind of defect.
const outcome = (effect: Effect.Effect<unknown, unknown, HttpClient.HttpClient>) =>
  Effect.runPromise(
    effect.pipe(
      Effect.flatMap((value) =>
        Stream.isStream(value) ? Stream.runCollect(value) : Effect.succeed(value),
      ),
      Effect.exit,
      Effect.map((exit) =>
        Exit.isSuccess(exit)
          ? { ok: plain(exit.value) }
          : Option.match(Cause.findErrorOption(exit.cause), {
              onSome: (error) => ({ error: plain(error) }),
              onNone: () => ({ defect: true }),
            }),
      ),
      Effect.provide(FetchHttpClient.layer),
    ),
  );

const plain = (value: unknown): unknown =>
  value instanceof Uint8Array ? Array.from(value) : JSON.parse(JSON.stringify(value ?? null));

const errorTag = (result: { error?: unknown }) =>
  (result.error as { _tag?: string } | undefined)?._tag;

const withClient = <A>(
  name: Server["name"],
  use: (client: HttpApiClient.ForApi<typeof Api>) => Effect.Effect<A, unknown>,
  transformClient?: (client: HttpClient.HttpClient) => HttpClient.HttpClient,
) =>
  outcome(
    Effect.flatMap(
      HttpApiClient.make(Api, { baseUrl: servers.get(name)!.baseUrl, transformClient }),
      use,
    ),
  );

const alice = { id: 1, name: "Alice", email: "alice@example.com" };

describe.each(["effect", "rust"] as const)("HttpApiClient against %s", (name) => {
  test("decodes a success and a typed error", async () => {
    expect(await withClient(name, (c) => c.users.get({ params: { id: 1 } }))).toEqual({
      ok: alice,
    });
    expect(await withClient(name, (c) => c.users.get({ params: { id: 9 } }))).toEqual({
      error: { _tag: "UserNotFound", id: 9 },
    });
  });

  test("encodes query strings, arrays and options", async () => {
    const result = await withClient(name, (c) =>
      c.users.list({
        query: { search: "", limit: 4, tag: ["a b", "&"], cursor: Option.some("c/1") },
      }),
    );
    expect(result).toEqual({
      ok: [alice, { id: 2, name: "Bob" }, { id: -1, name: "tag:a b" }, { id: -1, name: "tag:&" }],
    });
    expect(
      await withClient(name, (c) => c.users.list({ query: { cursor: Option.none() } })),
    ).toEqual({
      ok: [alice, { id: 2, name: "Bob" }],
    });
  });

  test("JSON payloads, custom success status and error unions", async () => {
    expect(await withClient(name, (c) => c.users.create({ payload: { name: "Cy" } }))).toEqual({
      ok: { id: 3, name: "Cy" },
    });
    expect(
      await withClient(name, (c) =>
        c.users.create({ payload: { name: "Cy", email: "taken@example.com" } }),
      ),
    ).toEqual({ error: { _tag: "EmailTaken", email: "taken@example.com" } });
    expect(
      await withClient(name, (c) =>
        c.users.rename({
          params: { id: 1 },
          headers: { "x-request-id": "r 1" },
          payload: { name: "Al" },
        }),
      ),
    ).toEqual({ ok: { ...alice, name: "Al#r 1" } });
    const forbidden = await withClient(name, (c) =>
      c.users.rename({
        params: { id: 2 },
        headers: { "x-request-id": "r" },
        payload: { name: "B" },
      }),
    );
    expect(errorTag(forbidden)).toBe("Forbidden");
    expect(await withClient(name, (c) => c.users.remove({ params: { id: 1 } }))).toEqual({
      ok: null,
    });
  });

  test("errors without a status, defects and built-in errors", async () => {
    expect(await withClient(name, (c) => c.misc.noStatus())).toEqual({
      error: { _tag: "NoStatusError", reason: "nope" },
    });
    expect(errorTag(await withClient(name, (c) => c.misc.defect()))).toBe(
      errorTag(await withClient("effect", (c) => c.misc.defect())),
    );
    for (const kind of ["bad", "notfound", "conflict", "unavailable", "unauthorized"]) {
      expect(await withClient(name, (c) => c.misc.builtin({ params: { kind } }))).toEqual(
        await withClient("effect", (c) => c.misc.builtin({ params: { kind } })),
      );
    }
    expect(await withClient(name, (c) => c.misc.builtin({ params: { kind: "a/b c?" } }))).toEqual({
      ok: null,
    });
  });

  test("text, bytes, form and multi-content-type payloads", async () => {
    expect(await withClient(name, (c) => c.misc.text({ payload: "héllo" }))).toEqual({
      ok: "echo:héllo",
    });
    expect(
      await withClient(name, (c) => c.misc.bytes({ payload: new Uint8Array([0, 1, 255]) })),
    ).toEqual({
      ok: [255, 1, 0],
    });
    expect(await withClient(name, (c) => c.misc.form({ payload: { a: "1 2", b: "&=" } }))).toEqual({
      ok: { a: "1 2", b: "&=" },
    });
    expect(await withClient(name, (c) => c.misc.multi({ payload: { n: 7 } }))).toEqual({
      ok: { n: 7 },
    });
    expect(await withClient(name, (c) => c.misc.multi({ payload: { a: "z" } }))).toEqual({
      ok: { a: "z" },
    });
    expect(await withClient(name, (c) => c.misc.search({ payload: { q: "hi", page: 2 } }))).toEqual(
      {
        ok: { q: "hi", page: 2 },
      },
    );
  });

  test("several success statuses", async () => {
    expect(await withClient(name, (c) => c.misc.status({ params: { which: "item" } }))).toEqual({
      ok: { n: 1 },
    });
    expect(await withClient(name, (c) => c.misc.status({ params: { which: "form" } }))).toEqual({
      ok: { a: "x" },
    });
    expect(await withClient(name, (c) => c.misc.status({ params: { which: "none" } }))).toEqual({
      ok: null,
    });
    expect(await withClient(name, (c) => c.misc.accepted())).toEqual({ ok: null });
    expect(await withClient(name, (c) => c.health())).toEqual({ ok: null });
  });

  test("numbers in path and query", async () => {
    expect(
      await withClient(name, (c) =>
        c.misc.numbers({ params: { a: 1.5, b: 2 }, query: { flag: true } }),
      ),
    ).toEqual({ ok: { sum: 3.5, flag: true } });
    expect(
      await withClient(name, (c) => c.misc.numbers({ params: { a: 1e21, b: -2 }, query: {} })),
    ).toEqual({
      ok: { sum: 1e21 - 2, flag: false },
    });
  });

  test("NDJSON and SSE streams, and a failing SSE stream", async () => {
    expect(await withClient(name, (c) => c.misc.ndjson({ query: { count: 3 } }))).toEqual({
      ok: [{ n: 1 }, { n: 2 }, { n: 3 }],
    });
    expect(await withClient(name, (c) => c.misc.sse({ query: { count: 2 } }))).toEqual({
      ok: [{ n: 1 }, { n: 2 }],
    });
    expect(await withClient(name, (c) => c.misc.sseFail())).toEqual({
      error: { _tag: "Blocked", by: "stream" },
    });
  });

  test("a byte stream both ways", async () => {
    const echoed = await withClient(name, (c) =>
      c.misc
        .stream({ payload: Stream.make(new Uint8Array([1, 2]), new Uint8Array([3])) })
        .pipe(
          Effect.flatMap(Stream.runCollect),
          Effect.map((chunks) => chunks.flatMap((chunk) => Array.from(chunk))),
        ),
    );
    expect(echoed).toEqual({ ok: [1, 2, 3] });
  });

  test("wildcard, static and raw routes on one path", async () => {
    // Effect's client leaves the `*` in the path, so the wildcard matches the literal "*".
    expect(await withClient(name, (c) => c.misc.files({ params: { "*": "a/b.txt" } }))).toEqual({
      ok: "file:*",
    });
    expect(await withClient(name, (c) => c.misc.hookGet({ params: { id: "x y" } }))).toEqual({
      ok: "get:x y",
    });
    expect(await withClient(name, (c) => c.misc.hookStatic())).toEqual({ ok: "static" });
    expect(
      await withClient(name, (c) => c.misc.hookPost({ params: { id: "7" }, payload: "hi" })),
    ).toEqual({
      ok: "raw:7:hi",
    });
  });

  test("security schemes and middleware order", async () => {
    const bearer = HttpClient.mapRequest(HttpClientRequest.bearerToken("good-token"));
    expect(await withClient(name, (c) => c.secure.bearer(), bearer)).toEqual({ ok: alice });
    expect(errorTag(await withClient(name, (c) => c.secure.bearer()))).toBe("Unauthorized");
    expect(
      await withClient(
        name,
        (c) => c.secure.basic(),
        HttpClient.mapRequest(HttpClientRequest.basicAuth("alice", "secret")),
      ),
    ).toEqual({ ok: alice });
    expect(
      await withClient(
        name,
        (c) => c.secure.key(),
        HttpClient.mapRequest(HttpClientRequest.setHeader("x-api-key", "good-key")),
      ),
    ).toEqual({ ok: alice });
    // Gate runs before BearerAuth, so its error wins over the missing token.
    expect(
      await withClient(
        name,
        (c) => c.secure.both(),
        HttpClient.mapRequest(HttpClientRequest.setHeader("x-block", "me")),
      ),
    ).toEqual({ error: { _tag: "Blocked", by: "me" } });
    expect(await withClient(name, (c) => c.secure.item({ params: { id: 2 } }), bearer)).toEqual({
      ok: { id: 2, name: "Bob" },
    });
  });
});
