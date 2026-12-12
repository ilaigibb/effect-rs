// Tauri webviews stood in for by Node, so the real Effect client can run over this package
// against the rsfx plugin in a mock Tauri app (examples/tauri_conformance.rs). Invokes go to the app's stdin; the app prints replies and channel
// messages, and channel messages go through `runCallback` as Tauri's own script does in a webview.
import { mockIPC } from "@tauri-apps/api/mocks";
import { execFileSync, spawn } from "node:child_process";
import { join } from "node:path";
import { createInterface } from "node:readline";
import { root } from "../../../../conformance/rpc/probe.ts";

const crate = join(root, "packages", "platform", "tauri");
const binary = join(
  crate,
  "target",
  "debug",
  "examples",
  process.platform === "win32" ? "tauri_conformance.exe" : "tauri_conformance",
);

type Line =
  | { readonly ready: true }
  | { readonly id: number; readonly ok: unknown }
  | { readonly id: number; readonly err: unknown }
  | { readonly callback: number; readonly index: number; readonly message: unknown }
  | { readonly callback: number; readonly index: number; readonly raw: ReadonlyArray<number> };

interface Internals {
  readonly runCallback: (id: number, data: unknown) => void;
}

/** The windows of the mock app: two show the app's pages, `outside` shows another site. */
export type Webview = "main" | "other" | "outside";

export interface MockApp {
  /** Sends an invoke as if `webview` made it. */
  readonly invoke: (
    webview: Webview,
    cmd: string,
    args: unknown,
    headers?: Record<string, string>,
  ) => Promise<unknown>;
  /**
   * Reads or writes the `Exit` of `GetProject` `key` (an id) through the app's Rust `Persistence`.
   * `getExit` answers `{ value }`, `{ error }` or null, as Rust decoded it.
   */
  readonly persistence: (command: PersistenceCommand) => Promise<unknown>;
  /** Ends every stream the app's `conformance` socket opener opened, from the app's side. */
  readonly cut: () => void;
  readonly stop: () => void;
}

export type PersistenceCommand =
  | { readonly op: "getExit"; readonly store: string; readonly key: string }
  | {
      readonly op: "setExit";
      readonly store: string;
      readonly key: string;
      readonly value?: unknown;
      readonly error?: unknown;
      readonly ttl?: number;
    };

/**
 * Starts the mock app. With `ipc`, this process's Tauri IPC (`invoke`, `Channel`) reaches the
 * app's `main` window; one per process. With `devUrl`, the app runs as under `tauri dev`. `net`
 * is the one `host:port` the app lets `TauriSocket.makeNet` reach.
 */
export const startTauri = async (options: {
  readonly ipc: boolean;
  readonly devUrl?: string | undefined;
  readonly net?: string | undefined;
}): Promise<MockApp> => {
  execFileSync("cargo", ["build", "-q", "--example", "tauri_conformance"], {
    cwd: crate,
    stdio: "inherit",
  });
  // Handlers that crash on purpose log to stderr; keep it out of the report.
  const child = spawn(binary, [], {
    stdio: ["pipe", "pipe", "ignore"],
    env: {
      ...process.env,
      ...(options.devUrl && { RSFX_DEV_URL: options.devUrl }),
      ...(options.net && { RSFX_NET: options.net }),
    },
  });
  const pending = new Map<
    number,
    { resolve: (value: unknown) => void; reject: (error: unknown) => void }
  >();
  let nextId = 0;
  const ready = new Promise<void>((resolve, reject) => {
    child.once("exit", (code) => reject(new Error(`the mock Tauri app exited with ${code}`)));
    createInterface({ input: child.stdout }).on("line", (text) => {
      const line = JSON.parse(text) as Line;
      if ("ready" in line) return resolve();
      if ("callback" in line) {
        const internals = (globalThis as unknown as { __TAURI_INTERNALS__: Internals })
          .__TAURI_INTERNALS__;
        const message = "raw" in line ? new Uint8Array(line.raw).buffer : line.message;
        return internals.runCallback(line.callback, { message, index: line.index });
      }
      const call = pending.get(line.id);
      pending.delete(line.id);
      if ("ok" in line) call?.resolve(line.ok);
      else call?.reject(line.err);
    });
  });
  const request = (line: object) =>
    new Promise((resolve, reject) => {
      const id = nextId++;
      pending.set(id, { resolve, reject });
      child.stdin.write(`${JSON.stringify({ id, ...line })}\n`);
    });
  const invoke = (webview: Webview, cmd: string, args: unknown, headers?: Record<string, string>) =>
    // JSON turns a `Channel` into its `__CHANNEL__:<id>` reference, as Tauri's IPC does.
    request({
      webview,
      cmd,
      headers,
      ...(args instanceof Uint8Array ? { raw: Array.from(args) } : { args }),
    });
  if (options.ipc) {
    Object.assign(globalThis, { window: globalThis });
    mockIPC(() => undefined);
    // `mockIPC` drops an invoke's headers, which carry a socket's id.
    Object.assign((globalThis as unknown as { __TAURI_INTERNALS__: object }).__TAURI_INTERNALS__, {
      invoke: (cmd: string, args: unknown, options?: { headers?: Record<string, string> }) =>
        invoke("main", cmd, args, options?.headers),
    });
  }
  await ready;
  return {
    invoke,
    persistence: (command) => request({ persistence: command }),
    cut: () => child.stdin.write(`${JSON.stringify({ cut: true })}\n`),
    stop: () => child.kill(),
  };
};
