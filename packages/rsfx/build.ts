// Builds what the npm package ships: Node strips TypeScript types, but never inside `node_modules`,
// so the published entry points are JavaScript. `effect` and `esbuild` stay dependencies.

import { rmSync } from "node:fs";
import { join } from "node:path";
import { build } from "esbuild";

const root = import.meta.dirname;
rmSync(join(root, "dist"), { recursive: true, force: true });
// One build per subpath keeps each in its own folder, which the crate hashes to rerun codegen.
for (const [subpath, entries] of [
  ["codegen", ["cli", "index"]],
  ["testing", ["index"]],
] as const) {
  await build({
    entryPoints: entries.map((entry) => `src/${subpath}/${entry}.ts`),
    absWorkingDir: root,
    outdir: `dist/${subpath}`,
    bundle: true,
    splitting: true,
    packages: "external",
    platform: "node",
    format: "esm",
    target: "node22",
    logLevel: "warning",
  });
}
