/**
 * @title Sockets to what only Rust reaches
 *
 * `TauriSocket` is an Effect `Socket` to a byte stream the app's Rust opens with
 * `Builder::socket`, such as a tunnel to a server the page can't reach itself. An `RpcClient`
 * over it is an ordinary Effect client, so a web build swaps the transport by changing only the
 * layer. Bytes cross as binary. In the window, Rust stops reading once 1 MiB waits unacked by
 * the page; a dev browser tab has no such limit.
 */
import { TauriSocket } from "@rsfx/platform-tauri";
import { SampleRpcs } from "@rsfx/platform-tauri-sample/contract";
import { Effect, Layer } from "effect";
import { RpcClient, RpcSerialization } from "effect/rpc";

// The opener Rust registered as "core" gets "3", and the calling window.
const coreProtocol = (core: number) =>
  RpcClient.layerProtocolSocket({ retryTransientErrors: true }).pipe(
    // Each read opens a new stream, so the client reconnects when one drops.
    Layer.provide(TauriSocket.layer(`core/${core}`)),
    // A byte stream has no messages of its own, so the serialization frames them.
    Layer.provide(RpcSerialization.layerNdjson),
  );

export const greetCore = Effect.gen(function* () {
  const core = yield* RpcClient.make(SampleRpcs);
  return yield* core.Greet({ name: "page" });
}).pipe(Effect.scoped, Effect.provide(coreProtocol(3)));

// TCP from Rust, as `NodeSocket.layerNet`, to a `host:port` the app lists with `Builder::net`.
export const exampleCom = TauriSocket.layerNet({ host: "example.com", port: 443 });
