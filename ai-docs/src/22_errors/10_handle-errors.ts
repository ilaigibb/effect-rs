/**
 * @title Handling a Rust server's errors in Effect
 *
 * Every typed error the Rust side returns arrives as the contract's own class, so `catchTag`
 * works unchanged. A Rust panic arrives as a defect, as a thrown error in an Effect handler does.
 */
import { AdminRpcs } from "@acme/contracts/admin";
import { Context, Effect, Layer } from "effect";
import { FetchHttpClient, HttpClient, HttpClientRequest } from "effect/http";
import { RpcClient, RpcSerialization } from "effect/rpc";

export class AdminClient extends Context.Service<AdminClient>()("acme/AdminClient", {
  make: RpcClient.make(AdminRpcs),
}) {
  // RPC over HTTP, which the Rust example serves on POST /admin.
  static readonly layer = (token: string) =>
    Layer.effect(this, this.make).pipe(
      Layer.provide(RpcClient.layerProtocolHttp({ url: "http://127.0.0.1:3001/admin" })),
      Layer.provide(RpcSerialization.layerJson),
      Layer.provide(
        Layer.effect(
          HttpClient.HttpClient,
          Effect.map(
            HttpClient.HttpClient,
            HttpClient.mapRequest(HttpClientRequest.bearerToken(token)),
          ),
        ),
      ),
      Layer.provide(FetchHttpClient.layer),
    );
}

export const deleteTodo = Effect.fn("deleteTodo")(function* (id: string) {
  const admin = yield* AdminClient;
  return yield* admin.DeleteTodo({ id }).pipe(
    Effect.as("deleted" as const),
    Effect.catchTags({
      // The RPC's own error, returned by the Rust handler.
      TodoNotFound: () => Effect.succeed("missing" as const),
      // The middleware's error, returned by the Rust `RpcMiddleware`.
      Unauthorized: (error) => Effect.fail(new Error(`not allowed: ${error.reason}`)),
    }),
  );
});
