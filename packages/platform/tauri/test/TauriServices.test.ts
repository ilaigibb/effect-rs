// `TauriServices.layer` against real Effect: the same program runs with Node's services
// (`NodeFileSystem`, `FetchHttpClient`) and with the Tauri window's, done by the plugin in a mock
// Tauri app, and must see the same results and the same errors. The window's services must be
// what Node's are, so code written for Node runs in the window unchanged.
import { NodeFileSystem } from "@effect/platform-node";
import { Cause, Effect, Exit, FileSystem, Layer, Option, type PlatformError, type Scope, Stream } from "effect";
import { FetchHttpClient, HttpClient, HttpClientRequest } from "effect/http";
import { createServer, type Server } from "node:http";
import type { AddressInfo } from "node:net";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { gzipSync } from "node:zlib";
import { join } from "node:path";
import { afterAll, beforeAll, describe, expect, it } from "vite-plus/test";
import { AppWindow, FileUrls, Opener, TauriServices } from "../src/index.ts";
import { type MockApp, startTauri } from "./mockApp.ts";

let tauri: MockApp | undefined;
let http: Server | undefined;
let base = "";
let root = "";

beforeAll(async () => {
  tauri = await startTauri({ ipc: true });
  root = mkdtempSync(join(tmpdir(), "rsfx-tauri-fs-"));
  http = createServer((request, response) => {
    const url = new URL(request.url ?? "/", "http://localhost");
    if (url.pathname === "/text") {
      response.writeHead(200, { "content-type": "text/plain", "x-a": "1" });
      return response.end("hello");
    }
    if (url.pathname === "/missing") {
      response.writeHead(404, { "content-type": "text/plain" });
      return response.end("nope");
    }
    if (url.pathname === "/redirect") {
      response.writeHead(302, { location: "/text" });
      return response.end();
    }
    if (url.pathname === "/stream") {
      response.writeHead(200, { "content-type": "application/octet-stream" });
      let sent = 0;
      const next = () => {
        if (sent === 3) return response.end();
        response.write(new Uint8Array(1000).fill(sent++));
        setImmediate(next);
      };
      return next();
    }
    if (url.pathname === "/large") {
      // Compressed, as real sites send it: the client decodes it into many chunks at once.
      response.writeHead(200, {
        "content-type": "application/octet-stream",
        "content-encoding": "gzip",
      });
      return response.end(gzipSync(new Uint8Array(1 << 20).fill(7)));
    }
    if (url.pathname === "/cookie") {
      response.writeHead(200, [
        ["content-type", "text/plain"],
        ["set-cookie", "a=1; Path=/"],
        ["set-cookie", "b=2; HttpOnly"],
      ]);
      return response.end(request.headers.cookie ?? "no cookie");
    }
    if (url.pathname === "/echo") {
      const chunks: Array<Buffer> = [];
      request.on("data", (chunk: Buffer) => chunks.push(chunk));
      return request.on("end", () => {
        response.writeHead(200, { "content-type": "application/json" });
        response.end(
          JSON.stringify({
            method: request.method,
            type: request.headers["content-type"],
            body: Buffer.concat(chunks).toString("utf8"),
          }),
        );
      });
    }
    // `/hang` never answers.
  });
  await new Promise<void>((resolve) => http!.listen(0, "127.0.0.1", resolve));
  base = `http://127.0.0.1:${(http.address() as AddressInfo).port}`;
}, 300_000);

afterAll(() => {
  tauri?.stop();
  http?.closeAllConnections();
  http?.close();
  rmSync(root, { recursive: true, force: true });
});

const node = Layer.mergeAll(NodeFileSystem.layer, FetchHttpClient.layer);
const window = TauriServices.layer;

/** Runs `program` with Node's services and the window's, in a directory of its own for each. */
const both = async <A, E>(
  name: string,
  program: (
    dir: string,
  ) => Effect.Effect<A, E, FileSystem.FileSystem | HttpClient.HttpClient | Scope.Scope>,
) => {
  const run = (
    layer: Layer.Layer<FileSystem.FileSystem | HttpClient.HttpClient, unknown>,
    side: string,
  ) =>
    Effect.runPromiseExit(
      Effect.scoped(program(join(root, `${name}-${side}`))).pipe(Effect.provide(layer)),
    );
  return { node: await run(node, "node"), window: await run(window, "window") };
};

/** A `PlatformError` as both sides must agree on it: the reason, method and path, by name. */
const failure = (error: unknown) => {
  if (typeof error !== "object" || error === null || !("reason" in error)) return error;
  const reason = error.reason as {
    readonly _tag: string;
    readonly method: string;
    readonly pathOrDescriptor?: unknown;
  };
  const path = reason.pathOrDescriptor;
  return {
    reason: reason._tag,
    method: reason.method,
    path:
      typeof path === "string"
        ? path.replace(/^.*-(node|window)[\\/]/, "").replace(/\\/g, "/")
        : path,
  };
};

type Step = { readonly ok: unknown } | { readonly error: unknown };

/** Node's `Buffer` as the `Uint8Array` it is, wherever a result holds one. */
const bytes = (value: unknown): unknown =>
  value instanceof Uint8Array
    ? new Uint8Array(value)
    : Array.isArray(value)
      ? value.map(bytes)
      : Option.isOption(value)
        ? Option.map(value, bytes)
        : value;

/** Each step's outcome, so one run compares every step at once. */
const step = <A, E, R>(effect: Effect.Effect<A, E, R>): Effect.Effect<Step, never, R> =>
  Effect.map(Effect.exit(effect), (exit) =>
    Exit.isSuccess(exit)
      ? { ok: bytes(exit.value) }
      : { error: failure(Option.getOrUndefined(Cause.findErrorOption(exit.cause))) },
  );

describe("FileSystem", () => {
  it("reads, writes and lists as NodeFileSystem does", async () => {
    const { node, window } = await both("files", (dir) =>
      Effect.gen(function* () {
        const fs = yield* FileSystem.FileSystem;
        const at = (path: string) => join(dir, path);
        yield* fs.makeDirectory(at("a/b"), { recursive: true });
        yield* fs.writeFileString(at("a/b/one.txt"), "one");
        yield* fs.writeFile(at("a/two.bin"), new Uint8Array([1, 2, 3]));
        const sorted = (names: ReadonlyArray<string>) =>
          [...names].map((name) => name.replace(/\\/g, "/")).sort();
        return [
          yield* step(fs.readFileString(at("a/b/one.txt"))),
          yield* step(fs.readFile(at("a/two.bin"))),
          yield* step(fs.exists(at("a/b"))),
          yield* step(fs.exists(at("nothing"))),
          yield* step(Effect.map(fs.stat(at("a/two.bin")), (info) => [info.type, info.size])),
          yield* step(Effect.map(fs.stat(at("a")), (info) => info.type)),
          yield* step(Effect.map(fs.readDirectory(at("a")), sorted)),
          yield* step(Effect.map(fs.readDirectory(at("a"), { recursive: true }), sorted)),
          yield* step(
            Effect.map(fs.readDirectoryEntries(at("a")), (entries) =>
              [...entries].sort((x, y) => x.name.localeCompare(y.name)),
            ),
          ),
          yield* step(fs.copyFile(at("a/two.bin"), at("copy.bin"))),
          yield* step(fs.readFile(at("copy.bin"))),
          yield* step(fs.copy(at("a"), at("tree"))),
          yield* step(Effect.map(fs.readDirectory(at("tree"), { recursive: true }), sorted)),
          yield* step(fs.writeFileString(at("tree/b/one.txt"), "changed")),
          yield* step(fs.copy(at("a"), at("tree"))),
          yield* step(fs.readFileString(at("tree/b/one.txt"))),
          yield* step(fs.copy(at("a"), at("tree"), { overwrite: true })),
          yield* step(fs.readFileString(at("tree/b/one.txt"))),
          yield* step(fs.rename(at("copy.bin"), at("moved.bin"))),
          yield* step(fs.exists(at("copy.bin"))),
          yield* step(fs.truncate(at("moved.bin"), 1)),
          yield* step(fs.readFile(at("moved.bin"))),
          yield* step(fs.utimes(at("moved.bin"), new Date(1_000_000), new Date(2_000_000))),
          yield* step(Effect.map(fs.stat(at("moved.bin")), (info) => info.mtime)),
          yield* step(fs.link(at("moved.bin"), at("linked.bin"))),
          yield* step(fs.readFile(at("linked.bin"))),
          yield* step(
            Effect.map(fs.realPath(at("a/../moved.bin")), (path) => path === at("moved.bin")),
          ),
        ];
      }),
    );
    expect(window).toEqual(node);
    expect(Exit.isSuccess(node)).toBe(true);
  });

  it("fails as NodeFileSystem does", async () => {
    const { node, window } = await both("errors", (dir) =>
      Effect.gen(function* () {
        const fs = yield* FileSystem.FileSystem;
        const at = (path: string) => join(dir, path);
        yield* fs.makeDirectory(at("full"), { recursive: true });
        yield* fs.writeFileString(at("full/file"), "x");
        return [
          yield* step(fs.readFile(at("missing"))),
          yield* step(fs.readFile(at("full"))),
          yield* step(fs.stat(at("missing"))),
          yield* step(fs.access(at("missing"))),
          yield* step(fs.makeDirectory(at("full"))),
          yield* step(fs.makeDirectory(at("deep/er"))),
          yield* step(fs.remove(at("missing"))),
          yield* step(fs.remove(at("missing"), { force: true })),
          yield* step(fs.remove(at("full"))),
          yield* step(fs.readDirectory(at("missing"))),
          yield* step(fs.rename(at("missing"), at("elsewhere"))),
          yield* step(fs.writeFileString(at("full/file"), "y", { flag: "wx" })),
          yield* step(fs.open(at("full/file"), { flag: "wx" })),
          yield* step(fs.remove(at("full"), { recursive: true })),
          yield* step(fs.exists(at("full"))),
        ];
      }),
    );
    expect(window).toEqual(node);
  });

  it("reads and writes through an open file, and streams", async () => {
    const { node, window } = await both("handles", (dir) =>
      Effect.gen(function* () {
        const fs = yield* FileSystem.FileSystem;
        yield* fs.makeDirectory(dir, { recursive: true });
        const path = join(dir, "file");
        const file = yield* fs.open(path, { flag: "w+" });
        const steps: Array<Step> = [
          yield* step(file.writeAll(new TextEncoder().encode("hello world"))),
          yield* step(file.seek(0n, "start")),
          yield* step(file.readAlloc(5)),
          yield* step(file.readAlloc(100)),
          yield* step(file.readAlloc(100)),
          yield* step(file.seek(-5n, "current")),
          yield* step(file.seek(-100n, "current")),
          yield* step(file.readAlloc(3, { position: 6n })),
          yield* step(file.truncate(5)),
          yield* step(Effect.map(file.stat, (info) => info.size)),
          yield* step(file.sync),
        ];
        const appended = yield* fs.open(path, { flag: "a" });
        steps.push(yield* step(appended.write(new TextEncoder().encode("!"))));
        // Not the whole error: each side numbers its own descriptors.
        const method = (effect: Effect.Effect<unknown, PlatformError.PlatformError>) =>
          step(Effect.map(Effect.flip(effect), (error) => error.reason.method));
        const readable = yield* fs.open(path, { flag: "r" });
        steps.push(
          yield* method(appended.read(new Uint8Array(1))),
          yield* method(appended.readAlloc(1)),
          yield* method(readable.write(new Uint8Array(1))),
          yield* method(readable.writeAll(new Uint8Array(1))),
        );
        steps.push(yield* step(fs.readFileString(path)));
        steps.push(
          yield* step(
            Stream.run(
              Stream.make(new Uint8Array([1]), new Uint8Array([2, 3])),
              fs.sink(join(dir, "sunk")),
            ),
          ),
        );
        steps.push(yield* step(Stream.runCollect(fs.stream(join(dir, "sunk"), { chunkSize: 2 }))));
        const temp = yield* fs.makeTempDirectoryScoped({ prefix: "rsfx-" });
        steps.push(yield* step(fs.exists(temp)));
        const tempFile = yield* fs.makeTempFile({ suffix: ".txt" });
        steps.push({ ok: tempFile.endsWith(".txt") }, yield* step(fs.readFileString(tempFile)));
        return steps;
      }),
    );
    expect(window).toEqual(node);
    expect(Exit.isSuccess(node)).toBe(true);
  });
});

describe("HttpClient", () => {
  /** What a response must agree on: status, the headers the server set, and the body. */
  const response = (request: HttpClientRequest.HttpClientRequest) =>
    Effect.gen(function* () {
      const client = yield* HttpClient.HttpClient;
      const response = yield* client.execute(request);
      return {
        status: response.status,
        type: response.headers["content-type"],
        a: response.headers["x-a"],
        body: yield* response.text,
      };
    });

  it("answers as fetch does, without CORS", async () => {
    const { node, window } = await both("http", () =>
      Effect.all([
        step(response(HttpClientRequest.get(`${base}/text`))),
        step(response(HttpClientRequest.get(`${base}/missing`))),
        step(response(HttpClientRequest.get(`${base}/redirect`))),
        step(
          response(
            HttpClientRequest.post(`${base}/echo`).pipe(
              HttpClientRequest.bodyText("hi", "text/plain"),
            ),
          ),
        ),
        step(
          Effect.gen(function* () {
            const client = yield* HttpClient.HttpClient;
            const response = yield* client.get(`${base}/cookie`, { headers: { cookie: "c=3" } });
            const cookies = Object.values(response.cookies.cookies).map(({ name, value }) => [
              name,
              value,
            ]);
            return { body: yield* response.text, cookies };
          }),
        ),
        step(
          Effect.gen(function* () {
            const client = yield* HttpClient.HttpClient;
            const response = yield* client.get(`${base}/stream`);
            const chunks = yield* Stream.runCollect(response.stream);
            return chunks.reduce((total, chunk) => total + chunk.length, 0);
          }),
        ),
      ]),
    );
    expect(window).toEqual(node);
    expect(Exit.isSuccess(window) && window.value[4]).toEqual({
      ok: {
        body: "c=3",
        cookies: [
          ["a", "1"],
          ["b", "2"],
        ],
      },
    });
  });

  it("reads a body that arrives faster than it is read", async () => {
    const { node, window } = await both("http-large", () =>
      Effect.gen(function* () {
        const client = yield* HttpClient.HttpClient;
        const response = yield* client.get(`${base}/large`);
        return (yield* response.arrayBuffer).byteLength;
      }).pipe(Effect.timeout("10 seconds")),
    );
    expect(window).toEqual(node);
    expect(window).toEqual(Exit.succeed(1 << 20));
  });

  it("fails with a TransportError when the server is gone, and can be interrupted", async () => {
    const { node, window } = await both("http-errors", () =>
      Effect.gen(function* () {
        const client = yield* HttpClient.HttpClient;
        const refused = yield* Effect.flip(client.get("http://127.0.0.1:1/"));
        const hung = yield* client.get(`${base}/hang`).pipe(Effect.timeoutOption("100 millis"));
        return [refused._tag, refused.reason._tag, Option.isNone(hung)];
      }),
    );
    expect(window).toEqual(node);
    expect(window).toEqual(Exit.succeed(["HttpClientError", "TransportError", true]));
  });
});

describe("the window's own services", () => {
  it("knows its window, and serves files through the custom protocol", async () => {
    const exit = await Effect.runPromiseExit(
      Effect.gen(function* () {
        const appWindow = yield* AppWindow.AppWindow;
        yield* appWindow.setTitle("rsfx");
        const state = yield* appWindow.state;
        const urls = yield* FileUrls.FileUrls;
        return [state.label, urls.url("C:\\a b.png")];
      }).pipe(Effect.provide(window)),
    );
    const protocol = process.platform === "win32" ? "http://rsfx.localhost/" : "rsfx://localhost/";
    expect(exit).toEqual(Exit.succeed(["main", `${protocol}C%3A%5Ca%20b.png`]));
  });

  it("opens web links only, so a page can't launch programs by URL", async () => {
    const error = await Effect.flatMap(Opener.Opener, (opener) =>
      Effect.flip(opener.openUrl("file:///C:/Windows/System32/calc.exe")),
    ).pipe(Effect.provide(window), Effect.runPromise);
    expect(error.message).toMatch(/opens http, https, mailto and tel links only/);
  });
});
