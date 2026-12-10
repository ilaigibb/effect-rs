// The Vite plugin that lets a dev browser tab reach the app's Rust: the plugin's dev server
// writes its port and a secret made fresh each run to a file, and this puts them in each page
// it serves, so only pages from this dev server can connect. Dev only: it does nothing in a build.
import { readFileSync } from "node:fs";
import type { AddressInfo } from "node:net";
import { tmpdir } from "node:os";
import { join } from "node:path";

interface DevServer {
  readonly httpServer: { address(): AddressInfo | string | null } | null;
}

/** Where `rsfx_platform_tauri` hands the secret for the dev page on `port`, in a per-user folder. */
export const handoffFile = (port: number) =>
  join(
    (process.platform !== "win32" && process.env.XDG_RUNTIME_DIR) || tmpdir(),
    "rsfx-dev",
    `${port}.json`,
  );

/** Add to `plugins` in vite.config. */
export const rsfxTauri = () => ({
  name: "rsfx-platform-tauri",
  apply: "serve" as const,
  transformIndexHtml: (_html: string, context: { readonly server?: DevServer | undefined }) => {
    const address = context.server?.httpServer?.address();
    if (address === undefined || address === null || typeof address === "string") return [];
    let handoff: string;
    try {
      // Read on each page load: the app may have restarted with a new secret.
      handoff = readFileSync(handoffFile(address.port), "utf8");
    } catch {
      return [];
    }
    return [
      {
        tag: "script",
        children: `globalThis.__RSFX_DEV__ = ${JSON.stringify(JSON.parse(handoff))};`,
        injectTo: "head-prepend" as const,
      },
    ];
  },
});
