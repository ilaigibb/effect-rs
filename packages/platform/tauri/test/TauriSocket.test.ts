// `TauriSocket` against the rsfx plugin in the mock Tauri app: the real Effect `RpcClient` over a
// socket to an rsfx `RpcServer` behind the app's own opener, and `makeNet` to a TCP echo server
// here, through Rust's flow control.
import { Effect, Layer, Schedule, Stream } from "effect";
import { RpcClient, RpcSerialization } from "effect/rpc";
import { Socket } from "effect/socket";
import { type AddressInfo, createServer } from "node:net";
import { afterAll, beforeAll, expect, it } from "vite-plus/test";
import { ConformanceRpcs, TestError } from "../../../../conformance/rpc/contract.ts";
import { TauriSocket } from "../src/index.ts";
import { type MockApp, startTauri } from "./mockApp.ts";

const echo = createServer((socket) => socket.pipe(socket));
let tauri: MockApp | undefined;

beforeAll(async () => {
  await new Promise<void>((resolve) => echo.listen(0, "127.0.0.1", resolve));
  const { port } = echo.address() as AddressInfo;
  tauri = await startTauri({ ipc: true, net: `127.0.0.1:${port}` });
}, 300_000);

afterAll(() => {
  tauri?.stop();
  echo.close();
});

it("carries an RpcClient to the app's opener, and reconnects when the stream drops", async () => {
  const rpc = RpcClient.layerProtocolSocket({ retryTransientErrors: true }).pipe(
    Layer.provide(TauriSocket.layer("conformance/rpc")),
    Layer.provide(RpcSerialization.layerNdjson),
  );
  const result = await Effect.gen(function* () {
    const client = yield* RpcClient.make(ConformanceRpcs);
    const echoed = yield* client.Echo({ message: "hi" });
    const failed = yield* Effect.flip(client.Fail({ message: "bad" }));
    const counted = yield* Stream.runCollect(client.StreamCount({ count: 3 }));
    tauri!.cut();
    const again = yield* client
      .Echo({ message: "again" })
      .pipe(Effect.retry(Schedule.spaced("20 millis")), Effect.timeout("10 seconds"));
    return { echoed, failed, counted, again };
  }).pipe(Effect.scoped, Effect.provide(rpc), Effect.runPromise);
  expect(result.echoed).toEqual({ message: "hi" });
  expect(result.failed).toBeInstanceOf(TestError);
  expect(result.counted).toEqual([0, 1, 2]);
  expect(result.again).toEqual({ message: "again" });
});

it("streams more than Rust's window to a host the app allows", async () => {
  const { port } = echo.address() as AddressInfo;
  const sent = new Uint8Array(3 << 20).map((_, i) => i % 251);
  const received = await Effect.gen(function* () {
    const socket = yield* TauriSocket.makeNet({ host: "127.0.0.1", port });
    const write = yield* socket.writer;
    const chunks: Array<Uint8Array> = [];
    let length = 0;
    yield* Stream.runForEachWhile(Socket.toStream(socket), (chunk) =>
      Effect.sync(() => {
        chunks.push(chunk);
        length += chunk.length;
        return length < sent.length;
      }),
    ).pipe(Effect.forkScoped);
    yield* write.write(sent);
    return yield* Effect.sync(() => length).pipe(
      Effect.repeat({
        until: (length) => length >= sent.length,
        schedule: Schedule.spaced("5 millis"),
      }),
      Effect.map(() => Buffer.concat(chunks)),
    );
  }).pipe(Effect.scoped, Effect.timeout("20 seconds"), Effect.runPromise);
  expect(received.equals(sent)).toBe(true);
}, 30_000);

it("fails to open a name the app has no opener for, or a host it does not allow", async () => {
  const open = (socket: Effect.Effect<Socket.Socket>) =>
    socket.pipe(
      Effect.flatMap((socket) => socket.reader),
      Effect.flip,
      Effect.scoped,
      Effect.map((error) => String(error.reason._tag === "SocketOpenError" && error.reason.cause)),
      Effect.runPromise,
    );
  expect(await open(TauriSocket.make("nope/1"))).toContain(
    'Fix: register one on the rsfx plugin with Builder::socket("nope", ..)',
  );
  expect(await open(TauriSocket.makeNet({ host: "example.com", port: 443 }))).toContain(
    "Fix: list it in the rsfx plugin's Builder::net",
  );
});
