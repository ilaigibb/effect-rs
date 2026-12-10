// Everything this package provides, from one layer the app provides once at startup, as
// `NodeServices.layer` is for Node: Effect's services, this package's small ones, and the
// `RpcClient.Protocol` that the app's own clients reach its Rust with.
import { Effect, type FileSystem, Layer } from "effect";
import type { HttpClient } from "effect/http";
import type { RpcClient, RpcClientError } from "effect/rpc";
import * as AppEvents from "./AppEvents.ts";
import * as AppWindow from "./AppWindow.ts";
import * as Dialog from "./Dialog.ts";
import * as FileUrls from "./FileUrls.ts";
import * as PlatformClient from "./internal/platformClient.ts";
import * as Opener from "./Opener.ts";
import * as TauriFileSystem from "./TauriFileSystem.ts";
import * as TauriHttpClient from "./TauriHttpClient.ts";
import * as TauriRpcClient from "./TauriRpcClient.ts";

export type TauriServices =
  | FileSystem.FileSystem
  | HttpClient.HttpClient
  | Dialog.Dialog
  | Opener.Opener
  | AppWindow.AppWindow
  | AppEvents.AppEvents
  | FileUrls.FileUrls
  | RpcClient.Protocol;

declare global {
  /** Set in a dev browser tab by `@rsfx/platform-tauri/vite`. */
  var __RSFX_DEV__: { readonly port: number; readonly secret: string } | undefined;
}

/**
 * The one place the carrier is chosen: Tauri's IPC in the window, else the dev websocket whose
 * port and secret the dev server put in the page.
 */
export const carrier = Effect.suspend((): Effect.Effect<TauriRpcClient.Carrier> => {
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

const services = Layer.mergeAll(
  TauriFileSystem.layer,
  TauriHttpClient.layer,
  Dialog.layer,
  Opener.layer,
  AppWindow.layer,
  AppEvents.layer,
  FileUrls.layer,
).pipe(Layer.provide(PlatformClient.layer));

/** Every service, over the carrier this page has. */
export const layer: Layer.Layer<TauriServices, RpcClientError.RpcClientError> = Layer.mergeAll(
  services,
  TauriRpcClient.layerProtocol("app"),
).pipe(Layer.provide(Layer.effect(TauriRpcClient.CurrentCarrier)(carrier)));
