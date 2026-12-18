// An HttpApi imported with `import!`, against real Effect both ways: Effect's HttpApiClient calls
// the Rust server, and the Rust client calls Effect's HttpApiBuilder server. Each caller sees the
// same outcome from either server, for every encoding and error case `ShopApi` declares.

import { type ChildProcess, execFileSync, spawn, spawnSync } from "node:child_process";
import { join } from "node:path";
import { createInterface } from "node:readline";
import { Cause, Effect, Exit, Option, Stream } from "effect";
import { FetchHttpClient } from "effect/http";
import { HttpApiClient } from "effect/http-api";
import { afterAll, beforeAll, describe, expect, it } from "vite-plus/test";
import { ShopApi } from "./contracts/src/shop.ts";

const workspace = import.meta.dirname;
const exe = process.platform === "win32" ? ".exe" : "";
const shop = join(workspace, "target", "debug", `shop${exe}`);
const env = {
  ...process.env,
  CARGO_BUILD_JOBS: process.env.CARGO_BUILD_JOBS ?? "2",
  CARGO_TARGET_DIR: join(workspace, "target"),
};

const children: Array<ChildProcess> = [];
const servers = new Map<"effect" | "rust", string>();

const start = (command: string, args: ReadonlyArray<string>) =>
  new Promise<string>((resolve, reject) => {
    const child = spawn(command, args, { cwd: workspace, stdio: ["ignore", "pipe", "inherit"] });
    children.push(child);
    child.once("exit", (code) => reject(new Error(`${command} exited (${code})`)));
    const lines = createInterface({ input: child.stdout! });
    lines.once("line", (line) => {
      lines.close();
      resolve(`http://127.0.0.1:${(JSON.parse(line) as { port: number }).port}`);
    });
  });

beforeAll(async () => {
  const build = spawnSync("cargo", ["build", "-p", "shop"], {
    cwd: workspace,
    env,
    encoding: "utf8",
  });
  if (build.status !== 0) throw new Error(build.stderr);
  servers.set("effect", await start(process.execPath, [join(workspace, "http", "server.ts")]));
  servers.set("rust", await start(shop, ["serve"]));
}, 900_000);

afterAll(() => {
  for (const child of children) child.kill();
});

// The calls crates/shop's `call` makes, in its order, with what each caller sees.
const expected = [
  { ok: { id: 1, name: "Lamp", tags: ["home"] } },
  { error: { _tag: "ItemNotFound" } },
  {
    ok: [
      { id: 1, name: "Lamp", tags: ["home"] },
      { id: 0, name: "shop:main", tags: [] },
    ],
  },
  { ok: [] },
  { ok: { id: 3, name: "Kite", tags: ["toy"] } },
  { error: { _tag: "Conflict" } },
  { ok: null },
  { error: { _tag: "OutOfStock", id: 2, restock: "soon" } },
  { error: { _tag: "ItemNotFound" } },
  { ok: null },
  { error: { _tag: "NotFound" } },
  { ok: "paid" },
  { ok: { "a b&c": 2 } },
  { ok: "abc" },
  { ok: "HEY" },
  { ok: "4567 bytes 4-7/10" },
  { ok: "ok" },
];

const text = (bytes: Uint8Array) => new TextDecoder().decode(bytes);

// Effect's built-in errors carry a marker for its error reporter, which is not on the wire.
const plain = (value: unknown): unknown =>
  JSON.parse(
    JSON.stringify(value ?? null, (key, inner: unknown) =>
      key.startsWith("~effect/") ? undefined : inner,
    ),
  );

describe.each(["effect", "rust"] as const)("%s server", (name) => {
  it("answers Effect's HttpApiClient", async () => {
    const outcomes = await Effect.runPromise(
      Effect.gen(function* () {
        const client = yield* HttpApiClient.make(ShopApi, { baseUrl: servers.get(name)! });
        const { items } = client;
        const calls = [
          items.getItem({ params: { id: 1 } }),
          items.getItem({ params: { id: 9 } }),
          items.listItems({
            query: { limit: 1, inStock: true, tags: ["home"], ids: ["1", "2"] },
            headers: { "x-shop": "main" },
          }),
          items.listItems({ query: { inStock: false }, headers: {} }),
          items.createItem({ payload: { name: "Kite", tags: ["toy"] } }),
          items.createItem({ payload: { name: "Lamp", tags: [] } }),
          items.buy({ params: { id: "1" }, payload: { quantity: 2 } }),
          items.buy({ params: { id: "2" }, payload: { quantity: 9 } }),
          items.buy({ params: { id: "7" }, payload: { quantity: 1 } }),
          items.removeItem({ params: { id: "1" } }),
          items.removeItem({ params: { id: "5" } }),
          items
            .receipt({ params: { id: 1 }, payload: Stream.make(new TextEncoder().encode("paid")) })
            .pipe(Effect.flatMap((body) => Stream.mkString(Stream.decodeText(body)))),
          items.search({ payload: { q: "a b&c", page: 2 } }),
          Effect.map(items.echo({ payload: new TextEncoder().encode("abc") }), text),
          items.shout({ payload: "hey" }),
          Effect.flatMap(items.part({ headers: { range: "bytes=4-7" } }), ({ body, headers }) =>
            Effect.map(
              Stream.mkString(Stream.decodeText(body)),
              (digits) => `${digits} ${headers["content-range"]}`,
            ),
          ),
          client.health(),
        ];
        return yield* Effect.forEach(calls, (call) =>
          Effect.map(Effect.exit(call), (exit) =>
            Exit.isSuccess(exit)
              ? { ok: plain(exit.value) }
              : Option.match(Cause.findErrorOption(exit.cause), {
                  onSome: (error) => ({ error: plain(error) }),
                  onNone: () => ({ defect: Cause.pretty(exit.cause) }),
                }),
          ),
        );
      }).pipe(Effect.provide(FetchHttpClient.layer)),
    );
    expect(outcomes).toEqual(expected);
  });

  it("answers the Rust client", () => {
    const output = execFileSync(shop, ["call", servers.get(name)!], { encoding: "utf8" });
    expect(output.trim().split("\n").map((line) => JSON.parse(line))).toEqual(expected);
  });

  it("sends text with the content type it declares", async () => {
    const response = await fetch(`${servers.get(name)}/page`);
    expect(response.headers.get("content-type")).toBe("text/html");
    expect(await response.text()).toBe("<p>shop</p>");
  });

  it("sends a declared content type whole, parameters included", async () => {
    const response = await fetch(`${servers.get(name)}/latin`);
    expect(response.headers.get("content-type")).toBe("text/plain; charset=latin1");
    expect(await response.text()).toBe("shop");
  });

  it("lets a success's own content-type header replace the declared one", async () => {
    const response = await fetch(`${servers.get(name)}/labeled`);
    expect(response.headers.get("content-type")).toBe("text/html; charset=utf-8");
    expect(await response.text()).toBe("<p>shop</p>");
  });

  it("sends a no-content error as an empty 404", async () => {
    const response = await fetch(`${servers.get(name)}/items/9`);
    expect(response.status).toBe(404);
    expect(await response.text()).toBe("");
  });
});
