/**
 * Runs a Rust program built with rsfx for a TypeScript test, and hands real `effect/rpc` clients a
 * `Protocol` to it: what `RpcTest` does for handlers in the same process, over a real process.
 *
 * The program runs with `RSFX_TEST=1`. In that mode rsfx prints a line once a server listens,
 * which `make` waits for, and `rsfx::shutdown_signal()` resolves when stdin closes, which is how
 * `stop` asks the program to stop on every platform.
 */
import {
  Clock,
  Data,
  Deferred,
  Duration,
  Effect,
  Exit,
  Fiber,
  Layer,
  Option,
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
}

export interface RustProgram {
  /** The command's file name, which every error names. */
  readonly name: string;
  /** Where it listens, such as `127.0.0.1:52100`. A `start` after `stop` moves it. */
  readonly address: Effect.Effect<string>;
  /**
   * A real Effect client for `group`, connected for the life of the current scope, as
   * `RpcTest.makeClient` is. A `stop` drops its connection as any server going down does; after
   * `start` it reconnects on Effect's own retry schedule, so make a new client to call at once.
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
  /**
   * The `Protocol` that `client` uses, for an app whose client service is a Layer. Provide it to
   * that Layer, not to `RpcClient.make` alone: `Effect.provide` closes the connection once the
   * effect it wraps ends.
   */
  readonly protocol: Layer.Layer<RpcClient.Protocol>;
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
  let running: Running | undefined;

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
      const listening = yield* Deferred.make<string>();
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
              ? Deferred.succeed(listening, announced.value.address)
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
        address = outcome.at;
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

  const start = Effect.suspend(() =>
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

  yield* start;
  yield* Effect.addFinalizer(() => Effect.orDie(stop));

  const protocol = onRealTime(
    RpcClient.layerProtocolSocket().pipe(
      Layer.provide(Socket.layerWebSocket(Effect.sync(() => `ws://${address}${path}`))),
      Layer.provide(Socket.layerWebSocketConstructorGlobal),
      Layer.provide(options.serialization ?? RpcSerialization.layerJson),
    ),
  );
  const program: RustProgram = {
    name,
    address: Effect.sync(() => address),
    client: (group, clientOptions) =>
      Effect.flatMap(Layer.build(protocol), (context) =>
        Effect.provide(RpcClient.make(group, clientOptions), context),
      ),
    protocol,
    stop,
    start,
    output: Effect.sync(() => lines.join("\n")),
  };
  return program;
});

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
    Schema.Struct({ rsfx: Schema.Literal("listening"), address: Schema.String }),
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

/** A process starts and stops in real time, which a `TestClock` must not hold back. */
const realSleep = (input: Duration.Input) =>
  Effect.callback<void>((resume) => {
    const timer = setTimeout(() => resume(Effect.void), Duration.toMillis(input));
    return Effect.sync(() => clearTimeout(timer));
  });
