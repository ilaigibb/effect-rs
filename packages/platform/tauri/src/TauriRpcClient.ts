// RPC to the app's Rust, served by `rsfx_platform_tauri::init`, over one of two carriers. In the
// Tauri window it is Tauri's IPC: batches of messages up in `invoke` calls, one in flight at a
// time so they arrive in order, and replies down a Tauri `Channel`, which keeps theirs. A dev
// browser tab has no IPC, so the same messages go over the plugin's dev websocket instead.
// `TauriServices.layer` picks the carrier once, at startup, with `carrier`.
import { Channel, invoke } from "@tauri-apps/api/core";
import { Context, Effect, Layer, Queue, Schema } from "effect";
import { RpcClient, RpcClientError, type RpcMessage, RpcSerialization } from "effect/rpc";
import { Socket } from "effect/socket";

/** Which server a client reaches: the app's own, or the one behind this package's services. */
export type Server = "app" | "platform";

/** How this page reaches the app's Rust. */
export type Carrier =
  | { readonly _tag: "Ipc" }
  | { readonly _tag: "DevSocket"; readonly port: number; readonly secret: string };

declare global {
  /** Set in a dev browser tab by `@rsfx/platform-tauri/vite`. */
  var __RSFX_DEV__: { readonly port: number; readonly secret: string } | undefined;
}

/**
 * The one place the carrier is chosen: Tauri's IPC in the window, else the dev websocket whose
 * port and secret the dev server put in the page.
 */
export const carrier = Effect.suspend((): Effect.Effect<Carrier> => {
  if ("__TAURI_INTERNALS__" in globalThis) return Effect.succeed({ _tag: "Ipc" });
  const dev = globalThis.__RSFX_DEV__;
  if (dev) return Effect.succeed({ _tag: "DevSocket", port: dev.port, secret: dev.secret });
  return Effect.die(
    new Error(
      "rsfx: this page is outside the Tauri window, and no dev server gave it the app's secret. " +
        "Fix: add rsfxTauri() from @rsfx/platform-tauri/vite to vite.config's plugins, and start the app in dev",
    ),
  );
});

export class CurrentCarrier extends Context.Service<CurrentCarrier, Carrier>()(
  "@rsfx/platform-tauri/TauriRpcClient/CurrentCarrier",
) {}

const command = (name: "connect" | "send" | "disconnect") => `plugin:rsfx|${name}`;

const ipcError = (message: string) => (cause: unknown) =>
  new RpcClientError.RpcClientError({
    reason: new RpcClientError.RpcClientDefect({ message, cause }),
  });

/** A client `Protocol` over Tauri's IPC, as `RpcClient.makeProtocolSocket` is over a socket. */
export const makeProtocolIpc = (server: Server) =>
  RpcClient.Protocol.make(
    Effect.fnUntraced(function* (writeResponse, clientIds) {
      const requestClientMap = new Map<string | number, number>();
      let currentError: RpcClientError.RpcClientError | undefined;

      const broadcast = (response: RpcMessage.FromServerEncoded) => {
        const deliver = Effect.forEach(clientIds, (clientId) => writeResponse(clientId, response));
        if (response._tag !== "Defect" && response._tag !== "ClientProtocolError") return deliver;
        requestClientMap.clear();
        return Effect.uninterruptible(deliver);
      };

      const route = (response: RpcMessage.FromServerEncoded): Effect.Effect<void> => {
        if (response._tag === "Pong") return Effect.void;
        if ("requestId" in response) {
          const clientId = requestClientMap.get(response.requestId);
          if (clientId !== undefined) {
            if (response._tag === "Exit") requestClientMap.delete(response.requestId);
            return writeResponse(clientId, response);
          }
        }
        return broadcast(response);
      };

      const replies = yield* Queue.unbounded<RpcMessage.FromServerEncoded>();
      const channel = new Channel<RpcMessage.FromServerEncoded>((reply) => {
        Queue.offerUnsafe(replies, reply);
      });
      yield* Effect.forkScoped(Effect.forever(Effect.flatMap(Queue.take(replies), route)));

      const id = yield* Effect.tryPromise({
        try: () => invoke<number>(command("connect"), { server, channel }),
        catch: ipcError("Could not connect to the rsfx Tauri plugin"),
      });
      yield* Effect.addFinalizer(() =>
        Effect.promise(() => invoke(command("disconnect"), { id }).catch(() => undefined)),
      );

      const outbox = yield* Queue.unbounded<RpcMessage.FromClientEncoded>();
      yield* Effect.forkScoped(
        Effect.forever(
          Effect.gen(function* () {
            const messages = yield* Queue.takeAll(outbox);
            const sent = yield* Effect.tryPromise({
              try: () => invoke(command("send"), { id, messages }),
              catch: ipcError("Could not send to the rsfx Tauri plugin"),
            }).pipe(Effect.result);
            if (sent._tag === "Failure" && !currentError) {
              currentError = sent.failure;
              yield* broadcast({ _tag: "ClientProtocolError", error: sent.failure });
            }
          }),
        ),
      );

      return {
        send(clientId, request) {
          if (currentError) return Effect.fail(currentError);
          if (request._tag === "Interrupt") requestClientMap.delete(request.requestId);
          if (request._tag === "Request") requestClientMap.set(request.id, clientId);
          return Effect.sync(() => {
            Queue.offerUnsafe(outbox, request);
          });
        },
        supportsAck: true,
        supportsTransferables: false,
        codecFor: Schema.toCodecJson as RpcSerialization.CodecFor,
      };
    }),
  );

/** The dev websocket for `server`. The secret proves the page came from the dev server. */
export const devSocketUrl = (
  server: Server,
  carrier: { readonly port: number; readonly secret: string },
) => `ws://127.0.0.1:${carrier.port}/${server}?secret=${encodeURIComponent(carrier.secret)}`;

/** A client `Protocol` to `server` over the current carrier. */
export const layerProtocol = (
  server: Server,
): Layer.Layer<RpcClient.Protocol, RpcClientError.RpcClientError, CurrentCarrier> =>
  Layer.unwrap(
    Effect.gen(function* () {
      const carrier = yield* CurrentCarrier;
      return carrier._tag === "Ipc"
        ? Layer.effect(RpcClient.Protocol)(makeProtocolIpc(server))
        : RpcClient.layerProtocolSocket({ retryTransientErrors: true }).pipe(
            Layer.provide(Socket.layerWebSocket(devSocketUrl(server, carrier))),
            Layer.provide(Socket.layerWebSocketConstructorGlobal),
            Layer.provide(RpcSerialization.layerJson),
          );
    }),
  );
