// Builds what the npm package ships: Node strips TypeScript types, but never inside `node_modules`,
// so the published entry points are JavaScript. `effect` (a peer dependency) and `esbuild` stay
// imports.

import { rmSync } from "node:fs";
import { join } from "node:path";
import { build } from "esbuild";

const root = import.meta.dirname;
rmSync(join(root, "dist"), { recursive: true, force: true });
await build({
  entryPoints: ["src/cli.ts", "src/index.ts"],
  absWorkingDir: root,
  outdir: "dist",
  bundle: true,
  splitting: true,
  packages: "external",
  platform: "node",
  format: "esm",
  target: "node22",
  logLevel: "warning",
});
