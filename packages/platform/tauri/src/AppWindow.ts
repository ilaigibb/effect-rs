// The window the page runs in. In a dev browser tab, the tab stands in for it: what a tab cannot
// do (minimize, decorations) does nothing.
import { Context, Effect, Layer, Queue, Stream } from "effect";
import { dieOnTransport, PlatformClient } from "./internal/platformClient.ts";
import { CurrentCarrier } from "./TauriRpcClient.ts";
import type { WindowEvent, WindowState } from "./internal/tauriRpcs.ts";

export type AppWindowState = typeof WindowState.Type;
export type AppWindowEvent = typeof WindowEvent.Type;

export class AppWindow extends Context.Service<
  AppWindow,
  {
    readonly minimize: Effect.Effect<void>;
    readonly toggleMaximize: Effect.Effect<void>;
    readonly close: Effect.Effect<void>;
    readonly show: Effect.Effect<void>;
    readonly setFocus: Effect.Effect<void>;
    readonly setTitle: (title: string) => Effect.Effect<void>;
    readonly setDecorations: (decorations: boolean) => Effect.Effect<void>;
    readonly state: Effect.Effect<AppWindowState>;
    /** Focus changes, resizes and close requests, from when it is run. */
    readonly events: Stream.Stream<AppWindowEvent>;
  }
>()("@rsfx/platform-tauri/AppWindow") {}

const makeNative = Effect.gen(function* () {
  const client = yield* PlatformClient;
  return AppWindow.of({
    minimize: dieOnTransport(client["Window.minimize"]({})).pipe(Effect.orDie),
    toggleMaximize: dieOnTransport(client["Window.toggleMaximize"]({})).pipe(Effect.orDie),
    close: dieOnTransport(client["Window.close"]({})).pipe(Effect.orDie),
    show: dieOnTransport(client["Window.show"]({})).pipe(Effect.orDie),
    setFocus: dieOnTransport(client["Window.setFocus"]({})).pipe(Effect.orDie),
    setTitle: (title) => dieOnTransport(client["Window.setTitle"]({ title })).pipe(Effect.orDie),
    setDecorations: (decorations) =>
      dieOnTransport(client["Window.setDecorations"]({ decorations })).pipe(Effect.orDie),
    state: dieOnTransport(client["Window.state"]()).pipe(Effect.orDie),
    events: client["Window.events"]().pipe(Stream.orDie),
  });
});

const tabState = (): AppWindowState => ({
  label: "browser",
  maximized: false,
  minimized: document.hidden,
  fullscreen: document.fullscreenElement !== null,
  focused: document.hasFocus(),
  visible: !document.hidden,
});

const tab = AppWindow.of({
  minimize: Effect.void,
  toggleMaximize: Effect.void,
  close: Effect.sync(() => window.close()),
  show: Effect.void,
  setFocus: Effect.sync(() => window.focus()),
  setTitle: (title) =>
    Effect.sync(() => {
      document.title = title;
    }),
  setDecorations: () => Effect.void,
  state: Effect.sync(tabState),
  events: Stream.callback<AppWindowEvent>((queue) =>
    Effect.acquireRelease(
      Effect.sync(() => {
        const listeners: Array<[string, () => void]> = [
          ["focus", () => Queue.offerUnsafe(queue, { _tag: "Focused", focused: true })],
          ["blur", () => Queue.offerUnsafe(queue, { _tag: "Focused", focused: false })],
          ["resize", () => Queue.offerUnsafe(queue, { _tag: "Resized" })],
          ["beforeunload", () => Queue.offerUnsafe(queue, { _tag: "CloseRequested" })],
        ];
        for (const [name, listener] of listeners) window.addEventListener(name, listener);
        return listeners;
      }),
      (listeners) =>
        Effect.sync(() => {
          for (const [name, listener] of listeners) window.removeEventListener(name, listener);
        }),
    ),
  ),
});

export const layer: Layer.Layer<AppWindow, never, PlatformClient | CurrentCarrier> = Layer.effect(
  AppWindow,
)(
  Effect.gen(function* () {
    const carrier = yield* CurrentCarrier;
    return carrier._tag === "Ipc" ? yield* makeNative : tab;
  }),
);
