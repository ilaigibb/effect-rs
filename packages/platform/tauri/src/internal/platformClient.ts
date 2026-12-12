import { Context, Effect, Layer, Predicate } from "effect";
import { RpcClient, type RpcClientError } from "effect/rpc";
import { carrier, CurrentCarrier, layerProtocol } from "../TauriRpcClient.ts";
import { TauriRpcs } from "./tauriRpcs.ts";

/** The client of the plugin's platform server, which every service of this package calls. */
export class PlatformClient extends Context.Service<
  PlatformClient,
  RpcClient.FromGroup<typeof TauriRpcs, RpcClientError.RpcClientError>
>()("@rsfx/platform-tauri/PlatformClient") {}

export const layer: Layer.Layer<PlatformClient, RpcClientError.RpcClientError, CurrentCarrier> =
  Layer.effect(PlatformClient)(RpcClient.make(TauriRpcs)).pipe(
    Layer.provide(layerProtocol("platform")),
  );

/** The page's carrier, chosen once. One object, so layers built together share it. */
export const layerCarrier = Layer.effect(CurrentCarrier)(carrier);

/** The client over the page's carrier, for a layer that stands outside `TauriServices.layer`. */
export const layerLive: Layer.Layer<PlatformClient, RpcClientError.RpcClientError> = layer.pipe(
  Layer.provide(layerCarrier),
);

const isTransportError = (error: unknown): error is RpcClientError.RpcClientError =>
  Predicate.isTagged(error, "RpcClientError");

/** Losing the connection to the app's own Rust is a defect, as a broken Node runtime would be. */
export const dieOnTransport = <A, E, R>(
  effect: Effect.Effect<A, E | RpcClientError.RpcClientError, R>,
) => Effect.catchIf(effect, isTransportError, Effect.die);
