// The whole UI side of the sample: plain Effect services, provided once by `TauriServices.layer`.
// The same page works in the Tauri window and, in dev, in a browser tab.
import {
  AppEvents,
  AppWindow,
  Dialog,
  FileUrls,
  Opener,
  TauriServices,
} from "@rsfx/platform-tauri";
import { Effect, FileSystem, Layer, Stream } from "effect";
import { HttpClient } from "effect/http";
import { RpcClient } from "effect/rpc";
import { SampleRpcs } from "./contract.ts";

const element = (id: string) => {
  const found = document.getElementById(id);
  if (found === null) throw new Error(`the page has no #${id}`);
  return found;
};

const log = (line: string) => {
  const box = element("log");
  box.textContent = `${line}\n${box.textContent ?? ""}`;
};

/** Runs `effect` on each click of `#id`, one at a time, for as long as the app runs. */
const onClick = <E, R>(id: string, effect: Effect.Effect<void, E, R>) =>
  Stream.fromEventListener(element(id), "click").pipe(
    Stream.runForEach(() =>
      effect.pipe(Effect.catchCause((cause) => Effect.sync(() => log(`failed: ${cause}`)))),
    ),
    Effect.forkScoped,
  );

const showImage = (img: HTMLImageElement, path: string) =>
  Effect.gen(function* () {
    const urls = yield* FileUrls.FileUrls;
    img.src = urls.url(path);
    img.hidden = false;
  });

const app = Effect.gen(function* () {
  const rust = yield* RpcClient.make(SampleRpcs);
  const fs = yield* FileSystem.FileSystem;
  const dialog = yield* Dialog.Dialog;
  const appWindow = yield* AppWindow.AppWindow;

  element("carrier").textContent =
    "__TAURI_INTERNALS__" in globalThis ? "in the window" : "in a browser tab";
  element("greeting").textContent = yield* rust.Greet({ name: "Effect" });
  yield* showImage(element("logo") as HTMLImageElement, yield* rust.Logo());

  yield* rust.Ticks().pipe(
    Stream.runForEach((tick) => Effect.sync(() => (element("ticks").textContent = `${tick}`))),
    Effect.forkScoped,
  );
  yield* appWindow.events.pipe(
    Stream.runForEach((event) => Effect.sync(() => log(`window: ${event._tag}`))),
    Effect.forkScoped,
  );
  const events = yield* AppEvents.AppEvents;
  yield* events.deepLinks.pipe(
    Stream.runForEach((url) => Effect.sync(() => log(`deep link: ${url}`))),
    Effect.forkScoped,
  );
  yield* events.openedAgain.pipe(
    Stream.runForEach(({ args }) => Effect.sync(() => log(`opened again: ${args.join(" ")}`))),
    Effect.forkScoped,
  );

  yield* onClick(
    "pick",
    Effect.gen(function* () {
      const path = yield* dialog.openFile({
        title: "Show an image",
        filters: [{ name: "Images", extensions: ["png", "jpg", "jpeg", "gif", "webp", "svg"] }],
      });
      if (path !== undefined) yield* showImage(element("picked") as HTMLImageElement, path);
    }),
  );
  yield* onClick(
    "home",
    Effect.gen(function* () {
      const folder = yield* dialog.openDirectory({ title: "List a folder" });
      if (folder === undefined) return;
      const names = yield* fs.readDirectory(folder);
      log(`${folder}: ${names.length} entries\n  ${names.slice(0, 10).join("\n  ")}`);
    }),
  );
  yield* onClick(
    "fetch",
    Effect.gen(function* () {
      // No CORS: Rust makes the request.
      const response = yield* HttpClient.get("https://example.com/");
      const text = yield* response.text;
      log(`example.com: ${response.status}, ${text.length} characters`);
    }),
  );
  yield* onClick(
    "open",
    Effect.flatMap(Opener.Opener, (opener) =>
      opener.openUrl("https://github.com/ilaigibb/rs-effect"),
    ),
  );
  yield* onClick(
    "confirm",
    Effect.gen(function* () {
      const yes = yield* dialog.ask("Is this one language?", { title: "rsfx" });
      log(`you said ${yes ? "yes" : "no"}`);
    }),
  );
  return yield* Effect.never;
});

app.pipe(
  Effect.scoped,
  Effect.provide(Layer.orDie(TauriServices.layer)),
  Effect.tapCause((cause) => Effect.sync(() => log(`the app stopped: ${cause}`))),
  Effect.runFork,
);
