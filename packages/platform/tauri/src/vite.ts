// The Vite plugin that lets a dev browser tab reach the app's Rust: the plugin's dev server
// writes its port and a secret made fresh each run to a file named by the dev URL's host, and
// this gives each page the one for the host it was asked for, so only pages from this dev
// server can connect, and apps with their own dev hosts can share it. Dev only: it does nothing
// in a build.
import { readFileSync } from "node:fs";
import type { AddressInfo } from "node:net";
import { tmpdir } from "node:os";
import { join } from "node:path";

/** The parts of Vite's dev server, and of a request to it, the plugin uses. */
interface DevServer {
  readonly httpServer: { address(): AddressInfo | string | null } | null;
  readonly middlewares: {
    use(
      path: string,
      handle: (
        request: { readonly headers: { readonly host?: string | undefined } },
        response: { setHeader(name: string, value: string): unknown; end(body: string): unknown },
      ) => void,
    ): unknown;
  };
}

/**
 * Where `rsfx_platform_tauri` hands the secret for the dev pages on `host` and `port`, in a
 * per-user folder.
 */
export const handoffFile = (host: string, port: number) =>
  join(
    (process.platform !== "win32" && process.env.XDG_RUNTIME_DIR) || tmpdir(),
    "rsfx-dev",
    `${port}`,
    // As the Rust side spells it: an IPv6 host's colons cannot be in a Windows file name.
    `${host.replace(/[^a-z0-9.-]/g, "_")}.json`,
  );

/** What the page runs first: the handoff of the app whose dev URL has the request's host. */
export const devScript = "/@rsfx/dev.js";

/** Add to `plugins` in vite.config. */
export const rsfxTauri = () => ({
  name: "rsfx-platform-tauri",
  apply: "serve" as const,
  configureServer: (server: DevServer) => {
    server.middlewares.use(devScript, (request, response) => {
      const address = server.httpServer?.address();
      let script = "";
      if (typeof address === "object" && address !== null && request.headers.host) {
        try {
          const { hostname } = new URL(`http://${request.headers.host}`);
          // Read on each page load: the app may have restarted with a new secret.
          const handoff = readFileSync(handoffFile(hostname, address.port), "utf8");
          script = `globalThis.__RSFX_DEV__ = ${JSON.stringify(JSON.parse(handoff))};`;
        } catch {
          // No app has this host: the page fails, naming the plugin.
        }
      }
      response.setHeader("content-type", "text/javascript");
      response.setHeader("cache-control", "no-store");
      // Holds this host's secret: a page on another `*.localhost` host may not load it.
      response.setHeader("cross-origin-resource-policy", "same-origin");
      response.end(script);
    });
  },
  // A classic script: it runs before the page's modules, which read what it sets.
  transformIndexHtml: () => [
    { tag: "script", attrs: { src: devScript }, injectTo: "head-prepend" as const },
  ],
});
