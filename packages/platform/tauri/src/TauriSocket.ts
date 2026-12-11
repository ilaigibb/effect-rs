// Effect `Socket`s to byte streams the app's Rust opens, as `NodeSocket` is for Node. The Rust
// plugin's `Builder::socket` registers an opener per name, and a socket's name picks one by its
// first segment; `makeNet` is TCP to a host the app's `Builder::net` lists. Each `reader` opens
// a fresh stream, so `RpcClient.layerProtocolSocket` reconnects as it does over a websocket.
//
// In the window, bytes come down a Tauri `Channel` as ArrayBuffers and go up as raw `invoke`
// bodies, one write in flight so they arrive in order. Rust stops reading once 1 MiB waits in
// the page unacked. A dev browser tab sends the same bytes over the plugin's dev websocket.
import { Channel, invoke } from "@tauri-apps/api/core";
import { Effect, Layer } from "effect";
import { Socket } from "effect/socket";
import * as TauriRpcClient from "./TauriRpcClient.ts";

/** What Rust sends after the stream's last bytes. */
interface End {
  readonly error?: string;
}

// A quarter of Rust's window: the stream keeps flowing without an invoke per chunk.
const ACK_EVERY = 256 * 1024;

const command = (name: "socket_open" | "socket_write" | "socket_ack" | "socket_close") =>
  `plugin:rsfx|${name}`;

const openError = (cause: unknown) =>
  new Socket.SocketError({
    reason: new Socket.SocketOpenError({ kind: "Unknown", cause: new Error(String(cause)) }),
  });

const openIpc = (name: string) =>
  Effect.gen(function* () {
    let id: number | undefined;
    let unacked = 0;
    let open = true;
    let controller: ReadableStreamDefaultController<Uint8Array> | undefined;
    const readable = new ReadableStream<Uint8Array>(
      {
        start: (started) => {
          controller = started;
        },
        // With no high-water mark this runs only once the reader has taken everything that came.
        pull: () => {
          if (id === undefined || unacked < ACK_EVERY) return;
          const bytes = unacked;
          unacked = 0;
          invoke(command("socket_ack"), { id, bytes }).catch(() => undefined);
        },
        cancel: () => {
          open = false;
        },
      },
      { highWaterMark: 0 },
    );
    const channel = new Channel<ArrayBuffer | End>((message) => {
      if (!open || !controller) return;
      if (message instanceof ArrayBuffer) {
        unacked += message.byteLength;
        return controller.enqueue(new Uint8Array(message));
      }
      open = false;
      if (message.error === undefined) controller.close();
      else controller.error(new Error(message.error));
    });
    const close = (id: number) => invoke(command("socket_close"), { id }).catch(() => undefined);
    // An opener can take long, as a tunnel does to an unreachable host, so the open stays
    // interruptible, and a socket that opens after all is closed when it lands.
    id = yield* Effect.uninterruptibleMask((restore) => {
      const opening = invoke<number>(command("socket_open"), { name, channel });
      return restore(Effect.tryPromise({ try: () => opening, catch: openError })).pipe(
        Effect.onInterrupt(() => Effect.sync(() => void opening.then(close, () => undefined))),
        Effect.tap((id) => Effect.addFinalizer(() => Effect.promise(() => close(id)))),
      );
    });
    const headers = { "rsfx-socket": String(id) };
    const writable = new WritableStream<Uint8Array>({
      write: (chunk) => invoke<void>(command("socket_write"), chunk, { headers }),
    });
    return { readable, writable };
  });

/** The dev websocket for the socket `name`. The secret proves the page came from the dev server. */
const devSocketUrl = (name: string, dev: { readonly port: number; readonly secret: string }) => {
  const url = new URL(`ws://127.0.0.1:${dev.port}/socket`);
  url.searchParams.set("secret", dev.secret);
  url.searchParams.set("name", name);
  return url.href;
};

/**
 * A socket to the stream the app's Rust opens for `name`, such as `"core/3"`: the opener
 * registered as `"core"` gets `"3"`. A name no opener has fails each open with a
 * `SocketOpenError`.
 */
export const make = (name: string): Effect.Effect<Socket.Socket> =>
  Effect.flatMap(TauriRpcClient.carrier, (carrier) =>
    carrier._tag === "Ipc"
      ? Socket.fromTransformStream(openIpc(name))
      : Socket.makeWebSocket(devSocketUrl(name, carrier)).pipe(
          Effect.provide(Socket.layerWebSocketConstructorGlobal),
        ),
  );

export const layer = (name: string): Layer.Layer<Socket.Socket> =>
  Layer.effect(Socket.Socket)(make(name));

/** TCP from the app's Rust to a `host:port` its `Builder::net` lists, as `NodeSocket.makeNet`. */
export const makeNet = (options: { readonly host: string; readonly port: number }) =>
  make(`net/${options.host}:${options.port}`);

export const layerNet = (options: {
  readonly host: string;
  readonly port: number;
}): Layer.Layer<Socket.Socket> => Layer.effect(Socket.Socket)(makeNet(options));
