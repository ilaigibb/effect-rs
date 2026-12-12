/**
 * @title Running the page in a dev browser tab
 *
 * In debug builds the plugin also serves the same RPC on `127.0.0.1:1430`, so the dev URL
 * works in a browser tab next to the window. The Vite plugin puts each run's secret in the page,
 * so only pages from your dev server can connect. Several apps can share one dev server: give
 * each its own `devUrl` host, such as `http://alice.localhost:1420`, and its own carrier port
 * with `.dev_port(0)` on its `Builder`, then open its tab there.
 * Release builds have none of this.
 */
import { rsfxTauri } from "@rsfx/platform-tauri/vite";
import { defineConfig } from "vite";

export default defineConfig({
  plugins: [rsfxTauri()],
  // `tauri.conf.json`'s `devUrl`.
  server: { port: 1420, strictPort: true },
});
