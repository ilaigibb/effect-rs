/**
 * @title Windows, app events, links and local files
 *
 * `AppWindow` is the calling window, `AppEvents` the app's deep links and second launches, and
 * `Opener` and `FileUrls` hand links and files to the system and the page.
 */
import { AppEvents, AppWindow, FileUrls, Opener, TauriServices } from "@rsfx/platform-tauri";
import { Effect, Stream } from "effect";

export const windowChrome = Effect.gen(function* () {
  const appWindow = yield* AppWindow.AppWindow;
  yield* appWindow.setTitle("Todos");
  // Focus, resize, close and the rest, as a stream of tagged events.
  yield* appWindow.events.pipe(
    Stream.runForEach((event) => Effect.log(`window: ${event._tag}`)),
    Effect.forkScoped,
  );
});

export const appEvents = Effect.gen(function* () {
  const events = yield* AppEvents.AppEvents;
  // URLs of the schemes the app's `plugins.deep-link` config registers.
  yield* events.deepLinks.pipe(
    Stream.runForEach((url) => Effect.log(`deep link: ${url}`)),
    Effect.forkScoped,
  );
  // A second launch hands its arguments here and exits.
  yield* events.openedAgain.pipe(
    Stream.runForEach(({ args }) => Effect.log(`opened again with ${args.join(" ")}`)),
    Effect.forkScoped,
  );
});

export const showPhoto = Effect.fn("showPhoto")(function* (img: HTMLImageElement, path: string) {
  const urls = yield* FileUrls.FileUrls;
  // Served by Rust, with range requests, so `<video>` seeks too.
  img.src = urls.url(path);
});

export const openDocs = Effect.flatMap(Opener.Opener, (opener) =>
  opener.openUrl("https://github.com/ilaigibb/effect-rs"),
);

export const main = Effect.all([windowChrome, appEvents, openDocs]).pipe(
  Effect.scoped,
  Effect.provide(TauriServices.layer),
);
