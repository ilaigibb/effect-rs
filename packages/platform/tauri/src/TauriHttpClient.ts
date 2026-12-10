// Effect's `HttpClient` in the Tauri window, sent by the app's Rust, so CORS never applies.
// It is Effect's own `FetchHttpClient` over a `fetch` that goes through the plugin, so requests,
// responses and errors behave exactly as with `fetch`.
import { Cause, Effect, Exit, Fiber, Layer, Stream } from "effect";
import { FetchHttpClient, type HttpClient } from "effect/http";
import { PlatformClient } from "./internal/platformClient.ts";

const nullBodyStatus = new Set([101, 103, 204, 205, 304]);

/**
 * A `fetch` whose request the app's Rust sends. Unlike a browser's, it sends and returns every
 * header, `Cookie` and `Set-Cookie` included, as Node's does: `Request` and `Response` drop those,
 * so headers go around them.
 */
export const makeFetch = Effect.gen(function* () {
  const client = yield* PlatformClient;
  const context = yield* Effect.context<never>();
  const runFork = Effect.runForkWith(context);
  return (input: RequestInfo | URL, init: RequestInit = {}): Promise<Response> => {
    const signal = init.signal ?? (input instanceof Request ? input.signal : undefined);
    if (signal?.aborted) return Promise.reject(signal.reason);
    const url = input instanceof Request ? input.url : String(input);
    const method = init.method ?? (input instanceof Request ? input.method : "GET");
    const headers = new Headers(init.headers ?? (input instanceof Request ? input.headers : {}));
    // `Response` reads any body `fetch` takes, and names a form's content type with its boundary.
    const body = init.body === undefined || init.body === null ? null : new Response(init.body);
    const contentType = body?.headers.get("content-type");
    if (contentType && !headers.has("content-type")) headers.set("content-type", contentType);
    return new Promise<Response>((resolve, reject) => {
      let controller: ReadableStreamDefaultController<Uint8Array> | undefined;
      let room: (() => void) | undefined;
      /** Waits until the reader wants more, so a slow reader slows the download as in Node. */
      const waitForRoom = Effect.callback<void>((resume) => {
        if ((controller?.desiredSize ?? 1) > 0) return resume(Effect.void);
        room = () => resume(Effect.void);
      });
      const fiber = runFork(
        Effect.gen(function* () {
          const bytes =
            body === null ? null : new Uint8Array(yield* Effect.promise(() => body.arrayBuffer()));
          yield* client["HttpClient.execute"]({
            method,
            url,
            headers: [...headers],
            body: bytes,
          }).pipe(
            Stream.runForEach((part) => {
              if (part._tag === "Body") {
                controller?.enqueue(part.chunk);
                return waitForRoom;
              }
              return Effect.sync(() => {
                const stream = nullBodyStatus.has(part.status)
                  ? null
                  : new ReadableStream<Uint8Array>({
                      start: (start) => {
                        controller = start;
                      },
                      // `resume` can run the next chunk at once, which may set a new `room`.
                      pull: () => {
                        const resume = room;
                        room = undefined;
                        resume?.();
                      },
                      cancel: () => {
                        runFork(Fiber.interrupt(fiber));
                      },
                    });
                const all = new Headers();
                for (const [name, value] of part.headers) all.append(name, value);
                const response = new Response(stream, { status: part.status, headers: all });
                // `Response` drops `Set-Cookie`; a `Headers` of its own keeps it.
                Object.defineProperty(response, "headers", { value: all });
                resolve(response);
              });
            }),
          );
        }),
      );
      const abort = () => runFork(Fiber.interrupt(fiber));
      signal?.addEventListener("abort", abort, { once: true });
      fiber.addObserver((exit) => {
        signal?.removeEventListener("abort", abort);
        if (Exit.isSuccess(exit)) return controller?.close();
        // Like `fetch`: a failure before the head rejects, a later one errors the body.
        const error = signal?.aborted
          ? signal.reason
          : new TypeError("fetch failed", { cause: Cause.squash(exit.cause) });
        if (controller) controller.error(error);
        else reject(error);
      });
    });
  };
});

/** Provides `HttpClient` over the plugin, given its client. `TauriServices.layer` brings both. */
export const layer: Layer.Layer<HttpClient.HttpClient, never, PlatformClient> =
  FetchHttpClient.layer.pipe(Layer.provide(Layer.effect(FetchHttpClient.Fetch)(makeFetch)));
