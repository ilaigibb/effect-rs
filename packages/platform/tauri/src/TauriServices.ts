// Everything this package provides, from one layer the app provides once at startup, as
// `NodeServices.layer` is for Node: Effect's services, this package's small ones, and the
// `RpcClient.Protocol` that the app's own clients reach its Rust with.
import { type FileSystem, Layer } from "effect";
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
).pipe(Layer.provide(Layer.effect(TauriRpcClient.CurrentCarrier)(TauriRpcClient.carrier)));
