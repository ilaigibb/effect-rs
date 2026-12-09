// What happens to the app as a whole, as streams: deep links, and the app opened again while it
// runs (single instance).
import { Context, Effect, Layer, Result, Stream } from "effect";
import { PlatformClient } from "./internal/platformClient.ts";

export interface OpenedAgain {
  readonly args: ReadonlyArray<string>;
  readonly cwd: string;
}

export class AppEvents extends Context.Service<
  AppEvents,
  {
    /** Each deep link the app receives, starting with any it was launched with. */
    readonly deepLinks: Stream.Stream<string>;
    /** Each launch of the app while it already runs, with that launch's arguments. */
    readonly openedAgain: Stream.Stream<OpenedAgain>;
  }
>()("@rsfx/platform-tauri/AppEvents") {}

export const make = Effect.gen(function* () {
  const client = yield* PlatformClient;
  const events = client["App.events"]().pipe(Stream.orDie);
  return AppEvents.of({
    deepLinks: Stream.filterMap(events, (event) =>
      event._tag === "DeepLink" ? Result.succeed(event.url) : Result.failVoid,
    ),
    openedAgain: Stream.filterMap(events, (event) =>
      event._tag === "OpenedAgain" ? Result.succeed(event) : Result.failVoid,
    ),
  });
});

export const layer: Layer.Layer<AppEvents, never, PlatformClient> = Layer.effect(AppEvents)(make);
