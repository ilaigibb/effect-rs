/**
 * Runs a Rust program built with rsfx for a TypeScript test, and hands real `effect/rpc` clients a
 * `Protocol` to it: what `RpcTest` does for handlers in the same process, over a real process.
 *
 * The program runs with `RSFX_TEST=1`. In that mode rsfx prints a line once a server listens,
 * which `make` waits for, and `rsfx::shutdown_signal()` resolves when stdin closes, which is how
 * `stop` asks the program to stop on every platform.
 *
 * Built with rsfx's `testing` feature, the program also follows the test's clock: a sleep on
 * `rsfx::clock` is a sleep on the test's `Clock`, so `TestClock.adjust` wakes it, in timestamp
 * order with the test's own sleeps. And `settle` (or `TestHost.settle`) waits until the program
 * is idle. Both ride the connection the clients use, as frames tagged `Rsfx...`.
 */
import {
  Cause,
  Clock,
  Context,
  Data,
  Deferred,
  Duration,
  Effect,
  Exit,
  Fiber,
  Latch,
  Layer,
  Option,
  Schedule,
  Schema,
  Scope,
  Stream,
} from "effect";
import { ChildProcess, ChildProcessSpawner } from "effect/process";
import {
  type Rpc,
  RpcClient,
  type RpcClientError,
  type RpcGroup,
  RpcSerialization,
} from "effect/rpc";
import { Socket } from "effect/socket";
import type { TestClock } from "effect/testing";
import { TestHost } from "effect/ui/testing";

export interface Options {
  /** The program, such as `target/debug/my-server`. */
  readonly command: string;
  readonly args?: ReadonlyArray<string> | undefined;
  /** Added to this process's environment, along with `RSFX_TEST=1`. */
  readonly env?: Readonly<Record<string, string>> | undefined;
  readonly cwd?: string | undefined;
  /** The route its RPC server answers WebSockets on. Defaults to `/rpc`. */
  readonly path?: string | undefined;
  /** How its RPC server encodes messages. Defaults to `RpcSerialization.layerJson`. */
  readonly serialization?: Layer.Layer<RpcSerialization.RpcSerialization> | undefined;
  /** Real time to wait for it to listen. Defaults to 30 seconds. */
  readonly startTimeout?: Duration.Input | undefined;
  /** Real time to wait for it to exit once its stdin closes. Defaults to 10 seconds. */
  readonly stopTimeout?: Duration.Input | undefined;
  /** Real time to wait for it to become idle in `settle`. Defaults to 30 seconds. */
  readonly settleTimeout?: Duration.Input | undefined;
}

export interface RustProgram {
  /** The command's file name, which every error names. */
  readonly name: string;
  /** Where it listens, such as `127.0.0.1:52100`. A `start` after `stop` moves it. */
  readonly address: Effect.Effect<string>;
  /**
   * A real Effect client for `group`, for the life of the current scope, as `RpcTest.makeClient`
   * is. Every client shares the program's one connection. A `stop` fails the calls in flight, as
   * any server going down does, and the clients carry on once `start` returns.
   */
  readonly client: <Rpcs extends Rpc.Any, const Flatten extends boolean = false>(
    group: RpcGroup.RpcGroup<Rpcs>,
    options?: { readonly flatten?: Flatten | undefined } | undefined,
  ) => Effect.Effect<
    Flatten extends true
      ? RpcClient.RpcClient.Flat<Rpcs, RpcClientError.RpcClientError>
      : RpcClient.RpcClient<Rpcs, RpcClientError.RpcClientError>,
    never,
    Scope.Scope | Rpc.MiddlewareClient<Rpcs>
  >;
  /** The `Protocol` that `client` uses, for an app whose client service is a Layer. */
  readonly protocol: Layer.Layer<RpcClient.Protocol>;
  /**
   * Waits until the program is idle and everything that work sent has arrived: no request in
   * flight, no fiber running, nothing woken. A request sleeping on `rsfx::clock` counts as idle,
   * so settle, then `TestClock.adjust`. Under `TestHost`, `TestHost.settle` waits for it too.
   *
   * Fails at once for a program built without rsfx's `testing` feature, which cannot answer.
   */
  readonly settle: Effect.Effect<void, RustProgramError>;
  /**
   * Closes its stdin and waits for it to exit. Fails when it doesn't exit in time (it is then
   * killed), exits with an error, or had already exited on its own.
   */
  readonly stop: Effect.Effect<void, RustProgramError>;
  /** Starts it again with the same command, after `stop`. */
  readonly start: Effect.Effect<void, RustProgramError>;
  /** The last lines it wrote to stdout and stderr. */
  readonly output: Effect.Effect<string>;
}

export class RustProgramError extends Data.TaggedError("RustProgramError")<{
  readonly program: string;
  readonly message: string;
}> {}

/**
 * Starts `options.command` and waits until it listens. Closing the scope stops it as `stop` does,
 * and a failure then (including an exit the test never asked for) fails the scope as a defect.
 */
export const make = Effect.fnUntraced(function* (options: Options) {
  const spawner = yield* ChildProcessSpawner.ChildProcessSpawner;
  const name = options.command
    .split(/[\\/]/)
    .pop()!
    .replace(/\.exe$/i, "");
  const path = options.path ?? "/rpc";
  const startTimeout = options.startTimeout ?? "30 seconds";
  const stopTimeout = options.stopTimeout ?? "10 seconds";
  const settleTimeout = Duration.toMillis(options.settleTimeout ?? "30 seconds");
  // The test's clock, which the program follows, before `onRealTime` swaps it for the live one.
  const clock = yield* Effect.withFiber((fiber) => Effect.succeed(fiber.getRef(Clock.Clock)));
  const testHost = yield* Effect.serviceOption(TestHost.TestHost);
  const programScope = yield* Effect.scope;

  const lines: Array<string> = [];
  const fail = (reason: string) =>
    new RustProgramError({
      program: name,
      message:
        lines.length === 0
          ? `${name} ${reason}.`
          : `${name} ${reason}. Its last output:\n${lines.join("\n")}`,
    });
  const remember = (line: string) => {
    lines.push(line);
    if (lines.length > OUTPUT_LINES) lines.shift();
  };

  let address = "";
  // Whether the running program takes `Rsfx` frames. One that doesn't answers them with a defect.
  let frames = false;
  let running: Running | undefined;
  // What `TestHost.settle` reports as this program's crash.
  let problem: RustProgramError | undefined;

  const launch = Effect.gen(function* () {
    lines.length = 0;
    const scope = yield* Scope.make();
    // Whatever stops a start halfway, a test timeout included, stops the process too.
    return yield* Effect.onExit(launchIn(scope), (exit) =>
      Exit.isFailure(exit) ? Scope.close(scope, Exit.void) : Effect.void,
    );
  });

  const launchIn = (scope: Scope.Closeable) =>
    Effect.gen(function* () {
      const closeStdin = yield* Deferred.make<void>();
      const listening = yield* Deferred.make<{
        readonly address: string;
        readonly frames?: boolean;
      }>();
      const exited = yield* Deferred.make<ChildProcessSpawner.ExitStatus, unknown>();
      const command = ChildProcess.make(options.command, options.args ?? [], {
        cwd: options.cwd,
        env: { ...options.env, RSFX_TEST: "1" },
        extendEnv: true,
        stdin: Stream.fromEffectDrain(Deferred.await(closeStdin)),
      });
      const handle = yield* spawner.spawn(command).pipe(
        Scope.provide(scope),
        Effect.mapError((error) => fail(`could not start: ${error.message}`)),
      );
      const read = (output: Stream.Stream<Uint8Array, unknown>) =>
        output.pipe(
          Stream.decodeText(),
          Stream.splitLines,
          Stream.runForEach((line) => {
            remember(line);
            const announced = decodeListening(line);
            return Option.isSome(announced)
              ? Deferred.succeed(listening, announced.value)
              : Effect.void;
          }),
          Effect.ignore,
        );
      const output = yield* Effect.forkIn(
        Effect.all([read(handle.stdout), read(handle.stderr)], {
          concurrency: "unbounded",
          discard: true,
        }),
        scope,
      );
      const run: Running = { scope, closeStdin, exited, output, exit: undefined };
      yield* Effect.forkIn(
        Effect.flatMap(Effect.exit(handle.exitStatus), (exit) => {
          run.exit = exit;
          if (running === run)
            problem = fail(`exited with ${describe(run)} before the test stopped it`);
          return Deferred.done(exited, exit);
        }),
        scope,
      );

      const outcome = yield* Effect.raceFirst(
        Effect.map(Deferred.await(listening), (at) => ({ _tag: "Listening", at }) as const),
        Effect.raceFirst(
          Effect.as(Effect.exit(Deferred.await(exited)), { _tag: "Exited" } as const),
          Effect.as(realSleep(startTimeout), { _tag: "TimedOut" } as const),
        ),
      );
      if (outcome._tag === "Listening") {
        address = outcome.at.address;
        frames = outcome.at.frames === true;
        running = run;
        return;
      }
      yield* drainOutput(run);
      return yield* Effect.fail(
        outcome._tag === "Exited"
          ? fail(`exited with ${describe(run)} before it listened`)
          : fail(
              `did not say where it listens within ${seconds(startTimeout)}. In test mode rsfx's HttpServer says so; another server calls rsfx::testing::listening`,
            ),
      );
    });

  const launchOnce = Effect.suspend(() =>
    running === undefined ? launch : Effect.fail(fail("is already running")),
  );
  const stop = Effect.suspend(() => {
    const run = running;
    if (run === undefined) return Effect.void;
    running = undefined;
    // Bounded by `stopTimeout`, and never interrupted halfway, which would leave the process up.
    return Effect.uninterruptible(
      Effect.gen(function* () {
        const onItsOwn = run.exit !== undefined;
        yield* Deferred.succeed(run.closeStdin, undefined);
        const exitedInTime = yield* Effect.raceFirst(
          Effect.as(Effect.exit(Deferred.await(run.exited)), true),
          Effect.as(realSleep(stopTimeout), false),
        );
        if (exitedInTime) yield* drainOutput(run);
        // Kills the process if it is still running, and waits for it.
        yield* Scope.close(run.scope, Exit.void);
        if (!exitedInTime) {
          return yield* Effect.fail(
            fail(
              `did not exit within ${seconds(stopTimeout)} of its stdin closing, so it was killed. Does it stop on rsfx::shutdown_signal()?`,
            ),
          );
        }
        // Node can report the exit after the test already saw the connection drop, so a crash
        // that came first is told apart only when Node had reported it.
        const before = onItsOwn ? " before the test stopped it" : "";
        if (!exitedCleanly(run) || onItsOwn) {
          return yield* Effect.fail(fail(`exited with ${describe(run)}${before}`));
        }
      }),
    );
  });

  yield* launchOnce;
  yield* Effect.addFinalizer(() => Effect.orDie(stop));

  const serialization = yield* Layer.build(
    options.serialization ?? RpcSerialization.layerJson,
  ).pipe(Effect.map(Context.get(RpcSerialization.RpcSerialization)));
  if (frames && !carriesFrames(serialization)) {
    return yield* Effect.fail(
      fail(
        "is built with rsfx's `testing` feature, whose `Rsfx` frames its serialization drops. " +
          "Use `RpcSerialization.layerJson` or `layerNdjson`, or turn the feature off",
      ),
    );
  }

  // The test's side of rsfx::testing: `RsfxNow` before anything the program could read the time
  // for, a sleep on the test's clock for each `RsfxSleep`, and `RsfxSettle` rounds.
  let sentNow: number | undefined;
  let nextSettle = 0;
  // Traffic since the last settle round began.
  let touched = false;
  const settles = new Map<number, () => void>();
  const sleeps = new Map<number, Fiber.Fiber<void>>();
  const connected = Latch.makeUnsafe(false);
  const kick = Latch.makeUnsafe(false);
  const touch = () => {
    touched = true;
    kick.openUnsafe();
  };

  const hooks = RpcClient.ConnectionHooks.of({
    onConnect: Effect.asVoid(connected.open),
    onDisconnect: Effect.suspend(() => {
      connected.closeUnsafe();
      sentNow = undefined;
      // The program is gone, and its sleeps and settles with it.
      for (const done of settles.values()) done();
      const proxies = [...sleeps.values()];
      sleeps.clear();
      return Fiber.interruptAll(proxies);
    }),
  });
  const inner = yield* Layer.build(
    onRealTime(
      // Reconnects at once after `start`, as a test expects; the program is local.
      RpcClient.layerProtocolSocket({ retryPolicy: Schedule.spaced("20 millis") }).pipe(
        Layer.provide(Socket.layerWebSocket(Effect.sync(() => `ws://${address}${path}`))),
        Layer.provide(Socket.layerWebSocketConstructorGlobal),
        Layer.provide(Layer.succeed(RpcSerialization.RpcSerialization, serialization)),
        Layer.provide(Layer.succeed(RpcClient.ConnectionHooks, hooks)),
      ),
    ),
  ).pipe(Effect.map(Context.get(RpcClient.Protocol)));

  // Rust's RPC server takes these beside Effect's own messages; they are no `FromClientEncoded`.
  const write = (frame: Outgoing) =>
    frames ? Effect.ignore(inner.send(CONTROL, frame as never)) : Effect.void;
  const syncNow = Effect.suspend(() => {
    const now = clock.currentTimeMillisUnsafe();
    if (now === sentNow) return Effect.void;
    sentNow = now;
    return write({ _tag: "RsfxNow", now });
  });
  const send = (frame: Outgoing) => Effect.andThen(syncNow, write(frame));

  /**
   * One round: the program answers once idle. With `spin`, waits by yielding, which keeps a
   * `TestClock.adjust` that woke the program waiting too, as it waits for what a wake runs here.
   */
  const settleOnce = (spin: boolean) =>
    Effect.suspend(() => {
      if (running === undefined) return Effect.void;
      if (!frames) {
        return Effect.fail(
          fail("cannot settle: it is not built with rsfx's `testing` feature. Turn it on"),
        );
      }
      const id = nextSettle++;
      const deadline = Date.now() + settleTimeout;
      const answered = Deferred.makeUnsafe<void>();
      let done = false;
      settles.set(id, () => {
        done = true;
        Deferred.doneUnsafe(answered, Exit.void);
      });
      const wait = spin
        ? Effect.whileLoop({
            while: () => !done && Date.now() < deadline,
            body: () => Effect.yieldNow,
            step: () => {},
          })
        : Effect.raceFirst(Deferred.await(answered), realSleep(settleTimeout));
      return send({ _tag: "RsfxSettle", id }).pipe(
        Effect.andThen(wait),
        Effect.andThen(() =>
          done
            ? Effect.void
            : Effect.fail(
                fail(
                  `did not settle within ${seconds(settleTimeout)}. A request it is handling may be waiting on something that never comes`,
                ),
              ),
        ),
        Effect.ensuring(Effect.sync(() => settles.delete(id))),
      );
    });

  const settle = Effect.gen(function* () {
    // Lets fibers the test just forked send their calls first, as `TestClock.adjust` does.
    yield* Fiber.await(yield* Effect.forkChild(Effect.yieldNow));
    do {
      touched = false;
      yield* settleOnce(false);
    } while (touched);
  });

  const proxySleep = (id: number, until: number) =>
    Effect.gen(function* () {
      yield* Effect.sleep(Math.max(0, until - clock.currentTimeMillisUnsafe()));
      sleeps.delete(id);
      touch();
      yield* send({ _tag: "RsfxWake", id });
      if (isTestClock(clock)) yield* Effect.ignore(settleOnce(true));
    }).pipe(Effect.provideService(Clock.Clock, clock));

  const onFrame = (message: unknown): Effect.Effect<void> => {
    const frame = decodeIncoming(message);
    if (Option.isNone(frame)) return Effect.void;
    switch (frame.value._tag) {
      case "RsfxSettled":
        settles.get(frame.value.id)?.();
        return Effect.void;
      case "RsfxSleep": {
        const { id, until } = frame.value;
        touch();
        // Started at once, so the sleep is on the clock before anything after this frame runs.
        return Effect.forkIn(proxySleep(id, until), programScope, { startImmediately: true }).pipe(
          Effect.map((fiber) => {
            if (fiber.pollUnsafe() === undefined) sleeps.set(id, fiber);
          }),
        );
      }
      case "RsfxCancel": {
        touch();
        const fiber = sleeps.get(frame.value.id);
        sleeps.delete(frame.value.id);
        return fiber === undefined ? Effect.void : Fiber.interrupt(fiber);
      }
    }
  };
  yield* Effect.forkIn(inner.run(CONTROL, onFrame), programScope);

  const protocol = RpcClient.Protocol.of({
    ...inner,
    run: (clientId, f) =>
      inner.run(clientId, (message) => {
        if (message._tag.startsWith("Rsfx")) return Effect.void;
        if (message._tag !== "ClientProtocolError") touch();
        return f(message);
      }),
    // Touched once written, so a settle round it starts asks after it.
    send: (clientId, request, transferables) =>
      Effect.andThen(syncNow, inner.send(clientId, request, transferables)).pipe(
        Effect.ensuring(Effect.sync(touch)),
      ),
  });

  /** Waits for the connection, then tells the program the time, which also gives it the sleeps. */
  const connect = Effect.raceFirst(
    Effect.andThen(connected.await, syncNow),
    Effect.andThen(
      realSleep(startTimeout),
      Effect.fail(fail(`did not take the test's connection within ${seconds(startTimeout)}`)),
    ),
  );
  yield* connect;

  if (Option.isSome(testHost)) {
    let settling = false;
    yield* Effect.forkIn(
      Effect.forever(
        Effect.gen(function* () {
          yield* kick.await;
          kick.closeUnsafe();
          settling = true;
          yield* settle.pipe(
            Effect.catch((error) =>
              Effect.sync(() => {
                touched = false;
                problem = error;
              }),
            ),
          );
          settling = false;
        }),
      ),
      programScope,
    );
    const treePath = `/rsfx/${name}`;
    const unregister = testHost.value.register({
      path: treePath,
      // `settle` waits on a pending Load for as long as it stays pending.
      pending: (): ReadonlyArray<TestHost.Pending> =>
        touched || settling ? [{ _tag: "Load", path: treePath, name: "settle" }] : [],
      crashed: () => (problem === undefined ? undefined : Cause.fail(problem)),
    });
    yield* Effect.addFinalizer(() => Effect.sync(unregister));
  }

  const program: RustProgram = {
    name,
    address: Effect.sync(() => address),
    client: (group, clientOptions) =>
      Effect.provideService(RpcClient.make(group, clientOptions), RpcClient.Protocol, protocol),
    protocol: Layer.succeed(RpcClient.Protocol, protocol),
    settle,
    stop,
    start: Effect.andThen(launchOnce, connect),
    output: Effect.sync(() => lines.join("\n")),
  };
  return program;
});

/** The client id of the frames' own client, which no `RpcClient` takes: theirs count from 0. */
const CONTROL = -1;

type Outgoing =
  | { readonly _tag: "RsfxNow"; readonly now: number }
  | { readonly _tag: "RsfxWake"; readonly id: number }
  | { readonly _tag: "RsfxSettle"; readonly id: number };

const decodeIncoming = Schema.decodeUnknownOption(
  Schema.Union([
    Schema.TaggedStruct("RsfxSleep", { id: Schema.Number, until: Schema.Number }),
    Schema.TaggedStruct("RsfxCancel", { id: Schema.Number }),
    Schema.TaggedStruct("RsfxSettled", { id: Schema.Number }),
  ]),
);

const OUTPUT_LINES = 60;

interface Running {
  readonly scope: Scope.Closeable;
  readonly closeStdin: Deferred.Deferred<void>;
  readonly exited: Deferred.Deferred<ChildProcessSpawner.ExitStatus, unknown>;
  readonly output: Fiber.Fiber<void>;
  exit: Exit.Exit<ChildProcessSpawner.ExitStatus, unknown> | undefined;
}

const decodeListening = Schema.decodeUnknownOption(
  Schema.fromJsonString(
    Schema.Struct({
      rsfx: Schema.Literal("listening"),
      address: Schema.String,
      // Whether it is built with rsfx's `testing` feature, and so takes `Rsfx` frames.
      frames: Schema.optionalKey(Schema.Boolean),
    }),
  ),
);

/** Reads what it wrote before exiting. A child it left running can hold the pipes, hence the bound. */
const drainOutput = (run: Running) =>
  Effect.raceFirst(Fiber.await(run.output), realSleep("1 second"));

const exitStatus = ({ exit }: Running) =>
  exit !== undefined && Exit.isSuccess(exit) ? exit.value : undefined;

const exitedCleanly = (run: Running) => {
  const status = exitStatus(run);
  return status?._tag === "Exited" && status.code === 0;
};

const describe = (run: Running) => {
  const status = exitStatus(run);
  if (status === undefined) return "an exit Node could not read";
  return status._tag === "Exited" ? `code ${status.code}` : `signal ${status.signal}`;
};

const seconds = (input: Duration.Input) => `${Duration.toMillis(input) / 1000} seconds`;

/**
 * Builds `layer` on the live clock when the test runs on a `TestClock`, so the socket's pings and
 * reconnects keep real time, as the process on the other end does.
 */
const onRealTime = <A, E, R>(layer: Layer.Layer<A, E, R>): Layer.Layer<A, E, R> =>
  Layer.effectContext(
    Effect.withFiber((fiber) => {
      const clock = fiber.getRef(Clock.Clock);
      const build = Layer.build(layer);
      return isTestClock(clock) ? clock.withLive(build) : build;
    }),
  );

const isTestClock = (clock: Clock.Clock): clock is TestClock.TestClock => "withLive" in clock;

/** Whether a frame survives `serialization`. Effect's JSON-RPC ones drop a message they don't know. */
const carriesFrames = (serialization: RpcSerialization.RpcSerialization["Service"]) => {
  const encoded = serialization.makeUnsafe().encode({ _tag: "RsfxNow", now: 0 });
  if (encoded === undefined) return false;
  return serialization
    .makeUnsafe()
    .decode(encoded)
    .some((message) => (message as { readonly _tag?: unknown })._tag === "RsfxNow");
};

/** A process starts and stops in real time, which a `TestClock` must not hold back. */
const realSleep = (input: Duration.Input) =>
  Effect.callback<void>((resume) => {
    const timer = setTimeout(() => resume(Effect.void), Duration.toMillis(input));
    return Effect.sync(() => clearTimeout(timer));
  });
