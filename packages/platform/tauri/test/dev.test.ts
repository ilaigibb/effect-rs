// A dev browser tab: the same `TauriServices.layer`, with no Tauri in the page, reaches the mock
// app's Rust through the plugin's dev server, using only what `rsfxTauri()` puts in the page.
// Anything else on the machine is refused: a socket without the secret, or from another origin.
// `TauriSocket` reaches the app's openers the same way. The app runs on its own dev host, as one
// of several apps sharing a dev server would.
import { Effect, FileSystem, Layer } from "effect";
import { RpcClient, RpcSerialization } from "effect/rpc";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { runInThisContext } from "node:vm";
import { afterAll, beforeAll, expect, it } from "vite-plus/test";
import { ConformanceRpcs } from "../../../../conformance/rpc/contract.ts";
import { FileUrls, TauriRpcClient, TauriServices, TauriSocket } from "../src/index.ts";
import { devScript, handoffFile, rsfxTauri } from "../src/vite.ts";
import { type MockApp, startTauri } from "./mockApp.ts";

// Nothing listens here: the dev URL only names the page's origin, and the handoff file.
const pagePort = 40_000 + Math.floor(Math.random() * 20_000);
const origin = `http://alice.localhost:${pagePort}`;

/** The headers of the plugin's last dev script response. */
const servedHeaders = new Map<string, string>();

/** The script the plugin's dev server gives a page asked for on `host`. */
const servedTo = (host: string) => {
  let body = "";
  servedHeaders.clear();
  rsfxTauri().configureServer({
    httpServer: { address: () => ({ port: pagePort, address: "127.0.0.1", family: "IPv4" }) },
    middlewares: {
      use: (path, handle) =>
        path === devScript &&
        handle(
          { headers: { host } },
          {
            setHeader: (name, value) => servedHeaders.set(name, value),
            end: (script) => (body = script),
          },
        ),
    },
  });
  return body;
};

const NodeWebSocket = globalThis.WebSocket;

/** Node's WebSocket, sending the `Origin` a browser would. Node's takes headers, the DOM's not. */
const socketFrom = (from: string): typeof WebSocket =>
  new Proxy(NodeWebSocket, {
    construct: (target, [url, protocols]: Array<unknown>) =>
      Reflect.construct(target, [url, { protocols, headers: { origin: from } }]),
  });

let tauri: MockApp | undefined;
let root = "";

beforeAll(async () => {
  tauri = await startTauri({ ipc: false, devUrl: `${origin}/` });
  root = mkdtempSync(join(tmpdir(), "rsfx-tauri-dev-"));
  runInThisContext(servedTo(`alice.localhost:${pagePort}`));
  globalThis.WebSocket = socketFrom(origin);
}, 300_000);

afterAll(() => {
  tauri?.stop();
  globalThis.WebSocket = NodeWebSocket;
  rmSync(root, { recursive: true, force: true });
  rmSync(dirname(handoffFile("alice.localhost", pagePort)), { recursive: true, force: true });
});

it("gives a dev browser tab the window's services", async () => {
  const path = join(root, "a b.txt");
  const result = await Effect.gen(function* () {
    const fs = yield* FileSystem.FileSystem;
    yield* fs.writeFileString(path, "hello tab");
    const client = yield* RpcClient.make(ConformanceRpcs);
    const urls = yield* FileUrls.FileUrls;
    return {
      text: yield* fs.readFileString(path),
      echo: yield* client.Echo({ message: "hi" }),
      url: urls.url(path),
    };
  }).pipe(Effect.scoped, Effect.provide(TauriServices.layer), Effect.runPromise);
  expect(result.text).toBe("hello tab");
  expect(result.echo).toEqual({ message: "hi" });

  const whole = await fetch(result.url);
  expect([whole.status, await whole.text()]).toEqual([200, "hello tab"]);
  // A file opened as a page (an SVG, say) runs no script that could read other files.
  expect(whole.headers.get("content-security-policy")).toMatch(/^sandbox;/);
  const part = await fetch(result.url, { headers: { range: "bytes=6-" } });
  expect([part.status, await part.text()]).toEqual([206, "tab"]);
  const guessed = await fetch(result.url.replace(/\/files\/[^/]+\//, "/files/guess/"));
  expect(guessed.status).toBe(403);
});

it("refuses a socket without the secret, or from another origin", async () => {
  const dev = globalThis.__RSFX_DEV__;
  if (dev === undefined) throw new Error("rsfxTauri() put no handoff in the page");
  /** Whether a socket to `url`, sent from `from`, opens. */
  const opens = (url: string, from: string) =>
    new Promise<boolean>((resolve) => {
      const socket = new (socketFrom(from))(url);
      socket.onopen = () => {
        socket.close();
        resolve(true);
      };
      socket.onerror = () => resolve(false);
    });
  const url = TauriRpcClient.devSocketUrl("platform", dev);
  const unsigned = url.replace(/\?secret=.*/, "");
  expect(
    await Promise.all([
      opens(url, origin),
      opens(url, `http://bob.localhost:${pagePort}`),
      opens(unsigned, origin),
      opens(TauriRpcClient.devSocketUrl("platform", { ...dev, secret: "guess" }), origin),
      opens(url, "https://evil.example"),
      opens(url, `http://alice.localhost:${pagePort + 1}`),
    ]),
  ).toEqual([true, true, false, false, false, false]);
});

it("gives each page the secret of the app on its host", () => {
  const bob = handoffFile("bob.localhost", pagePort);
  mkdirSync(dirname(bob), { recursive: true });
  writeFileSync(bob, JSON.stringify({ port: 1, secret: "bob's" }));
  try {
    const alice = globalThis.__RSFX_DEV__?.secret;
    expect(alice).toMatch(/^[0-9a-f]{48}$/);
    expect(servedTo(`alice.localhost:${pagePort}`)).toContain(alice);
    expect(servedTo(`bob.localhost:${pagePort}`)).toContain("bob's");
    expect(servedTo(`carol.localhost:${pagePort}`)).toBe("");
    // A page on bob's host may not load alice's script for her secret.
    expect(servedHeaders.get("cross-origin-resource-policy")).toBe("same-origin");
  } finally {
    rmSync(bob);
  }
});

it("gives a dev browser tab the app's sockets", async () => {
  const rpc = RpcClient.layerProtocolSocket().pipe(
    Layer.provide(TauriSocket.layer("conformance/rpc")),
    Layer.provide(RpcSerialization.layerNdjson),
  );
  const echoed = await Effect.flatMap(RpcClient.make(ConformanceRpcs), (client) =>
    client.Echo({ message: "hi" }),
  ).pipe(Effect.scoped, Effect.provide(rpc), Effect.runPromise);
  expect(echoed).toEqual({ message: "hi" });

  const refused = await TauriSocket.make("nope").pipe(
    Effect.flatMap((socket) => socket.reader),
    Effect.flip,
    Effect.scoped,
    Effect.runPromise,
  );
  expect(refused.reason._tag).toBe("SocketOpenError");
});
