// Effect's `HttpClient` in the Tauri window, sent by the app's Rust, so CORS never applies.
// It is Effect's own `FetchHttpClient` over a `fetch` that goes through the plugin, so requests,
// responses and errors behave exactly as with `fetch`.
import { Cause, Effect, Exit, Fiber, Layer, Stream } from "effect";
import { FetchHttpClient, type HttpClient } from "effect/http";
import { PlatformClient } from "./internal/platformClient.ts";

const nullBodyStatus = new Set([101, 103, 204, 205, 304]);

/** A `fetch` whose request the app's Rust sends. */
export const makeFetch = Effect.gen(function* () {
  const client = yield* PlatformClient;
  const context = yield* Effect.context<never>();
  const runFork = Effect.runForkWith(context);
  return (input: RequestInfo | URL, init?: RequestInit): Promise<Response> => {
    const request = new Request(input, init);
    if (request.signal.aborted) return Promise.reject(request.signal.reason);
    return new Promise<Response>((resolve, reject) => {
      let body: ReadableStreamDefaultController<Uint8Array> | undefined;
      const fiber = runFork(
        Effect.gen(function* () {
          const bytes =
            request.body === null
              ? null
              : new Uint8Array(yield* Effect.promise(() => request.arrayBuffer()));
          yield* client["HttpClient.execute"]({
            method: request.method,
            url: request.url,
            headers: [...request.headers],
            body: bytes,
          }).pipe(
            Stream.runForEach((part) =>
              Effect.sync(() => {
                if (part._tag === "Body") return body?.enqueue(part.chunk);
                const stream = nullBodyStatus.has(part.status)
                  ? null
                  : new ReadableStream<Uint8Array>({
                      start: (controller) => {
                        body = controller;
                      },
                      cancel: () => {
                        runFork(Fiber.interrupt(fiber));
                      },
                    });
                resolve(
                  new Response(stream, {
                    status: part.status,
                    headers: part.headers.map(([name, value]) => [name, value]),
                  }),
                );
              }),
            ),
          );
        }),
      );
      const abort = () => runFork(Fiber.interrupt(fiber));
      request.signal.addEventListener("abort", abort, { once: true });
      fiber.addObserver((exit) => {
        request.signal.removeEventListener("abort", abort);
        if (Exit.isSuccess(exit)) return body?.close();
        // Like `fetch`: a failure before the head rejects, a later one errors the body.
        const error = request.signal.aborted
          ? request.signal.reason
          : new TypeError("fetch failed", { cause: Cause.squash(exit.cause) });
        if (body) body.error(error);
        else reject(error);
      });
    });
  };
});

/** Provides `HttpClient` over the plugin, given its client. `TauriServices.layer` brings both. */
export const layer: Layer.Layer<HttpClient.HttpClient, never, PlatformClient> =
  FetchHttpClient.layer.pipe(Layer.provide(Layer.effect(FetchHttpClient.Fetch)(makeFetch)));
