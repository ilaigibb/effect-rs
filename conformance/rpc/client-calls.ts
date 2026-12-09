// What the real Effect RpcClient must see from a conformance server, over any transport. Each
// assertion must hold for the Effect server and the Rust one, and for Tauri's IPC
// (packages/platform-tauri): the Rust server passes only if Effect's own client cannot tell.
import { Cause, Effect, Exit, Fiber, Option, Schedule, Stream } from "effect";
import { RpcClient, type RpcClientError } from "effect/rpc";
import { expect, it } from "vite-plus/test";
import { ConformanceRpcs, TestError, Unauthorized } from "./contract.ts";

export type Call = <A, E>(
  body: (
    client: RpcClient.FromGroup<typeof ConformanceRpcs, RpcClientError.RpcClientError>,
  ) => Effect.Effect<A, E>,
) => Promise<Exit.Exit<A, unknown>>;

/** Each assertion, run once per server, serialization and transport. */
export const describeCalls = (transport: string, call: Call, key: () => string) => {
  it("answers unary calls", async () => {
    const exit = await call((client) =>
      Effect.all([client.Echo({ message: "hi" }), client.Add({ a: 0.1, b: 0.2 }), client.Void()]),
    );
    expect(exit).toEqual(Exit.succeed([{ message: "hi" }, 0.30000000000000004, undefined]));
  });

  it("fails with the typed error", async () => {
    const exit = await call((client) => Effect.flip(client.Fail({ message: "bad" })));
    expect(Exit.isSuccess(exit) && exit.value).toBeInstanceOf(TestError);
    expect(Exit.isSuccess(exit) && exit.value.message).toBe("bad");
  });

  it("dies with the handler's defect", async () => {
    const exit = await call((client) => client.Die());
    expect(Exit.isFailure(exit) && Cause.squash(exit.cause)).toBe("boom");
  });

  it("streams every value, then the failure", async () => {
    const exit = await call((client) =>
      Effect.all([
        Stream.runCollect(client.StreamCount({ count: 3 })),
        Stream.runCollect(client.StreamEach({ count: 3 })),
        Stream.runCollect(client.StreamEmpty()),
        client.StreamFail({ count: 2 }).pipe(
          Stream.runFold(
            () => [] as Array<number>,
            (all, n) => [...all, n],
          ),
          Effect.flip,
        ),
      ]),
    );
    expect(Exit.isSuccess(exit)).toBe(true);
    if (!Exit.isSuccess(exit)) return;
    const [count, each, empty, failure] = exit.value;
    expect([count, each, empty]).toEqual([[0, 1, 2], [0, 1, 2], []]);
    expect(failure).toBeInstanceOf(TestError);
  });

  it("sends headers, and middleware reads them", async () => {
    const exit = await call((client) =>
      Effect.all([
        RpcClient.withHeaders(client.Headers(), { "x-a": "1" }),
        RpcClient.withHeaders(client.WhoAmI(), { "x-user": "ann" }),
        Effect.flip(client.WhoAmI()),
      ]),
    );
    expect(Exit.isSuccess(exit)).toBe(true);
    if (!Exit.isSuccess(exit)) return;
    const [headers, name, unauthorized] = exit.value;
    expect(headers).toContainEqual(["x-a", "1"]);
    expect(name).toBe("ann");
    expect(unauthorized).toBeInstanceOf(Unauthorized);
  });

  it("parents the handler span on the client's", async () => {
    const exit = await call((client) =>
      Effect.gen(function* () {
        const span = yield* client.Span();
        const parent = yield* Effect.currentParentSpan;
        return { span, traceId: parent.traceId };
      }).pipe(Effect.withSpan("caller")),
    );
    expect(Exit.isSuccess(exit)).toBe(true);
    if (!Exit.isSuccess(exit)) return;
    const { span, traceId } = exit.value;
    expect(span.traceId).toBe(traceId);
    expect(span.parentSpanId).not.toBeNull();
  });

  it.runIf(transport !== "http")("interrupts a call and runs its finalizer", async () => {
    const k = key();
    const exit = await call((client) =>
      Effect.gen(function* () {
        const fiber = yield* Effect.forkChild(client.SlowEnsuring({ key: k }));
        yield* client.Wait({ key: `${k}:started` });
        yield* Fiber.interrupt(fiber);
        yield* client.Release({ key: `${k}:release` });
        // The client does not wait for the server's Exit, so poll the log the finalizer writes.
        return yield* client.GetLog({ key: k }).pipe(
          Effect.repeat({
            until: (log) => log.length > 0,
            schedule: Schedule.spaced("5 millis"),
          }),
          Effect.timeoutOption("5 seconds"),
        );
      }),
    );
    expect(exit).toEqual(Exit.succeed(Option.some(["finalized"])));
  });
};
