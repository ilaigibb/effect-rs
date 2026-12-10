import { rsfxTauri } from "@rsfx/platform-tauri/vite";
import { defineConfig } from "vite-plus";

export default defineConfig({
  plugins: [rsfxTauri()],
  // tauri.conf.json's devUrl.
  server: { port: 1420, strictPort: true },
});
