// Native file and message dialogs, shown by the app's Rust. From a dev browser tab they open on
// the desktop, as they would from the window.
import { Context, Effect, Layer } from "effect";
import { dieOnTransport, PlatformClient } from "./internal/platformClient.ts";

export interface DialogFilter {
  readonly name: string;
  readonly extensions: ReadonlyArray<string>;
}

export interface OpenOptions {
  readonly title?: string | undefined;
  readonly defaultPath?: string | undefined;
  readonly filters?: ReadonlyArray<DialogFilter> | undefined;
}

export interface MessageOptions {
  readonly title?: string | undefined;
  readonly kind?: "info" | "warning" | "error" | undefined;
}

export class Dialog extends Context.Service<
  Dialog,
  {
    /** Picks one file, or `undefined` when the user cancels. */
    readonly openFile: (options?: OpenOptions) => Effect.Effect<string | undefined>;
    /** Picks files; empty when the user cancels. */
    readonly openFiles: (options?: OpenOptions) => Effect.Effect<ReadonlyArray<string>>;
    /** Picks one folder, or `undefined` when the user cancels. */
    readonly openDirectory: (options?: OpenOptions) => Effect.Effect<string | undefined>;
    /** Picks where to save, or `undefined` when the user cancels. */
    readonly save: (options?: OpenOptions) => Effect.Effect<string | undefined>;
    readonly message: (message: string, options?: MessageOptions) => Effect.Effect<void>;
    /** Asks OK or Cancel: true for OK. */
    readonly confirm: (message: string, options?: MessageOptions) => Effect.Effect<boolean>;
    /** Asks Yes or No: true for Yes. */
    readonly ask: (message: string, options?: MessageOptions) => Effect.Effect<boolean>;
  }
>()("@rsfx/platform-tauri/Dialog") {}

export const make = Effect.gen(function* () {
  const client = yield* PlatformClient;
  const open = (directory: boolean, multiple: boolean, options?: OpenOptions) =>
    client["Dialog.open"]({
      title: options?.title,
      defaultPath: options?.defaultPath,
      directory,
      multiple,
      filters: options?.filters ?? [],
    }).pipe(
      dieOnTransport,
      Effect.map((paths) => paths ?? []),
    );
  const message =
    (buttons: "ok" | "okCancel" | "yesNo") => (message: string, options?: MessageOptions) =>
      client["Dialog.message"]({
        message,
        title: options?.title,
        kind: options?.kind ?? "info",
        buttons,
      }).pipe(dieOnTransport);
  return Dialog.of({
    openFile: (options) => Effect.map(open(false, false, options), (paths) => paths[0]),
    openFiles: (options) => open(false, true, options),
    openDirectory: (options) => Effect.map(open(true, false, options), (paths) => paths[0]),
    save: (options) =>
      client["Dialog.save"]({
        title: options?.title,
        defaultPath: options?.defaultPath,
        filters: options?.filters ?? [],
      }).pipe(
        dieOnTransport,
        Effect.map((path) => path ?? undefined),
      ),
    message: (text, options) => Effect.asVoid(message("ok")(text, options)),
    confirm: message("okCancel"),
    ask: message("yesNo"),
  });
});

export const layer: Layer.Layer<Dialog, never, PlatformClient> = Layer.effect(Dialog)(make);
