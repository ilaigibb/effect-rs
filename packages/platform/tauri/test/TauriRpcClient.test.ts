// The real Effect client over Tauri's IPC, against the Rust conformance server in a mock Tauri
// app. It passes every conformance/rpc client assertion, and Tauri's IPC carries what a websocket
// carries: the same calls, made over a websocket to Effect's own server and the Rust one, send
// and receive the same messages. A connection belongs to its webview, and an outside page gets
// none.
import { Effect, Exit, Fiber, Layer, Option, Schedule, Stream } from "effect";
import { RpcClient, RpcClientError, type RpcMessage, RpcSerialization } from "effect/rpc";
import { Socket } from "effect/socket";
import { Channel, invoke } from "@tauri-apps/api/core";
import { TauriRpcClient } from "../src/index.ts";
import { afterAll, beforeAll, describe, expect, it } from "vite-plus/test";
import { describeCalls } from "../../../../conformance/rpc/client-calls.ts";
import { ConformanceRpcs } from "../../../../conformance/rpc/contract.ts";
import { type Server, startServer } from "../../../../conformance/rpc/probe.ts";
import { type MockApp, startTauri } from "./mockApp.ts";

const ipc = Layer.effect(RpcClient.Protocol)(TauriRpcClient.makeProtocolIpc("app"));

type Client = RpcClient.FromGroup<typeof ConformanceRpcs, RpcClientError.RpcClientError>;
type Frame =
  | readonly ["->", RpcMessage.FromClientEncoded]
  | readonly ["<-", RpcMessage.FromServerEncoded];

/** Puts every message the client sends or receives in `frames`. */
const recording = (frames: Array<Frame>) =>
  Layer.effect(RpcClient.Protocol)(
    Effect.gen(function* () {
      const protocol = yield* RpcClient.Protocol;
      return {
        ...protocol,
        send: (clientId, request, transferables) => {
          frames.push(["->", request]);
          return protocol.send(clientId, request, transferables);
        },
        run: (clientId, f) =>
          protocol.run(clientId, (response) => {
            frames.push(["<-", response]);
            return f(response);
          }),
      } satisfies RpcClient.Protocol["Service"];
    }),
  );

// Headers are left out: a websocket's carry its upgrade request's, and Tauri has none.
const calls = (key: string) => (client: Client) =>
  Effect.gen(function* () {
    yield* client.Echo({ message: "hi" });
    yield* client.Add({ a: 0.1, b: 0.2 });
    yield* client.Void();
    yield* Effect.exit(client.Fail({ message: "bad" }));
    yield* Effect.exit(client.Die());
    yield* Stream.runCollect(client.StreamCount({ count: 3 }));
    yield* Stream.runCollect(client.StreamEach({ count: 3 }));
    yield* Stream.runCollect(client.StreamEmpty());
    yield* Effect.exit(Stream.runCollect(client.StreamFail({ count: 2 })));
    yield* RpcClient.withHeaders(client.WhoAmI(), { "x-user": "ann" });
    yield* Effect.exit(client.WhoAmI());
    yield* Effect.withSpan(client.Span(), "caller");
    const fiber = yield* Effect.forkChild(client.SlowEnsuring({ key }));
    yield* client.Wait({ key: `${key}:started` });
    yield* Fiber.interrupt(fiber);
    yield* client.Release({ key: `${key}:release` });
    yield* Stream.runCollect(Stream.take(client.StreamNever({ key: `${key}:stream` }), 1));
  });

/**
 * The frames in comparable form. Ids the client or server made up (request, trace, span and
 * fiber ids) are numbered in order of appearance. Sent frames keep their order; received ones
 * are grouped per request, as concurrent requests may finish in any order. After the client
 * interrupts a request it ignores the request's replies, and when they arrive is a race, so
 * they are dropped.
 */
const canonical = (frames: ReadonlyArray<Frame>) => {
  const ids = new Map<string, string>();
  const rename = (prefix: string, value: unknown) => {
    const text = String(value);
    if (!ids.has(`${prefix}${text}`)) ids.set(`${prefix}${text}`, `<${prefix}${ids.size}>`);
    return ids.get(`${prefix}${text}`)!;
  };
  const normalize = (value: unknown): unknown => {
    if (Array.isArray(value)) return value.map(normalize);
    if (typeof value === "string" && /^[0-9a-f]{16}([0-9a-f]{16})?$/.test(value))
      return rename("hex", value);
    if (typeof value !== "object" || value === null) return value;
    return Object.fromEntries(
      Object.entries(value).map(([name, field]) => [
        name,
        name === "id" || name === "requestId"
          ? rename("request", field)
          : name === "interruptors" || name === "fiberId"
            ? "<fiber>"
            : normalize(field),
      ]),
    );
  };
  const interrupted = new Set<string>();
  const sent: Array<string> = [];
  const received: Array<{ readonly request: string; readonly frame: string }> = [];
  for (const [direction, message] of frames) {
    const frame = normalize(message) as { readonly requestId?: string };
    const text = `${direction} ${JSON.stringify(frame)}`;
    if (direction === "->") {
      sent.push(text);
      if (message._tag === "Interrupt") interrupted.add(frame.requestId!);
    } else if (!interrupted.has(frame.requestId ?? "")) {
      received.push({ request: frame.requestId ?? "", frame: text });
    }
  }
  received.sort((a, b) => (a.request < b.request ? -1 : a.request > b.request ? 1 : 0));
  return [...sent, ...received.map(({ frame }) => frame)];
};

let run = 0;

const record = async (protocol: Layer.Layer<RpcClient.Protocol, unknown>) => {
  const frames: Array<Frame> = [];
  const exit = await Effect.runPromiseExit(
    // Each server is its own process, so the gate and log keys can be the same for all of them.
    Effect.scoped(Effect.flatMap(RpcClient.make(ConformanceRpcs), calls("tauri-frames"))).pipe(
      Effect.provide(recording(frames).pipe(Layer.provide(protocol))),
    ),
  );
  expect(exit).toEqual(Exit.void);
  return canonical(frames);
};

const websocket = (server: Server) =>
  RpcClient.layerProtocolSocket().pipe(
    Layer.provide(Socket.layerWebSocket(`ws://127.0.0.1:${server.port}/rpc`)),
    Layer.provide(Socket.layerWebSocketConstructorGlobal),
    Layer.provide(RpcSerialization.layerJson),
  );

describe("TauriRpcClient over IPC", () => {
  let tauri: MockApp | undefined;
  const servers: Array<Server> = [];
  beforeAll(async () => {
    tauri = await startTauri({ ipc: true });
    servers.push(await startServer("effect", "json"), await startServer("rust", "json"));
  }, 300_000);
  afterAll(() => {
    tauri?.stop();
    for (const server of servers) server.stop();
  });

  describeCalls(
    "tauri",
    (body) =>
      Effect.runPromiseExit(
        Effect.scoped(Effect.flatMap(RpcClient.make(ConformanceRpcs), body)).pipe(
          Effect.provide(ipc),
        ),
      ),
    () => `client-tauri-${run++}`,
  );

  it("carries the same messages as a websocket, to Effect's server and the Rust one", async () => {
    const overTauri = await record(ipc);
    expect(overTauri).toEqual(await record(websocket(servers[0])));
    expect(overTauri).toEqual(await record(websocket(servers[1])));
  });

  it("interrupts a webview's calls when it disconnects", async () => {
    const key = `tauri-disconnect-${run++}`;
    const id = await invoke<number>("plugin:rsfx|connect", {
      server: "app",
      channel: new Channel(),
    });
    const request = {
      _tag: "Request",
      id: "0",
      tag: "SlowEnsuring",
      payload: { key },
      headers: [],
    };
    await invoke("plugin:rsfx|send", { id, messages: [request] });
    const log = await Effect.runPromise(
      Effect.scoped(
        Effect.gen(function* () {
          const client = yield* RpcClient.make(ConformanceRpcs);
          yield* client.Wait({ key: `${key}:started` });
          yield* Effect.promise(() => invoke("plugin:rsfx|disconnect", { id }));
          yield* client.Release({ key: `${key}:release` });
          return yield* client.GetLog({ key }).pipe(
            Effect.repeat({
              until: (log) => log.length > 0,
              schedule: Schedule.spaced("5 millis"),
            }),
            Effect.timeoutOption("5 seconds"),
          );
        }),
      ).pipe(Effect.provide(ipc)),
    );
    expect(log).toEqual(Option.some(["finalized"]));
    await expect(invoke("plugin:rsfx|send", { id, messages: [request] })).rejects.toBe(
      "the rsfx connection is closed",
    );
  });

  it("keeps a connection to the webview that opened it", async () => {
    const id = await invoke<number>("plugin:rsfx|connect", {
      server: "app",
      channel: new Channel(),
    });
    const closed = "the rsfx connection is closed";
    await expect(tauri!.invoke("other", "plugin:rsfx|send", { id, messages: [] })).rejects.toBe(
      closed,
    );
    await tauri!.invoke("other", "plugin:rsfx|disconnect", { id });
    await expect(invoke("plugin:rsfx|send", { id, messages: [] })).resolves.toBeNull();
    await invoke("plugin:rsfx|disconnect", { id });
    await expect(invoke("plugin:rsfx|send", { id, messages: [] })).rejects.toBe(closed);
  });

  it("serves the app's own pages only", async () => {
    await expect(
      tauri!.invoke("outside", "plugin:rsfx|connect", {
        server: "platform",
        channel: "__CHANNEL__:1",
      }),
    ).rejects.toBe("rsfx serves the app's own pages only");
    await expect(
      tauri!.invoke("other", "plugin:rsfx|connect", {
        server: "platform",
        channel: "__CHANNEL__:1",
      }),
    ).resolves.toBeTypeOf("number");
  });
});
