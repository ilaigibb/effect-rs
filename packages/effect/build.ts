// Builds what the npm package ships: Node strips TypeScript types, but never inside `node_modules`,
// so the published entry point is JavaScript, with declarations. `effect` stays an import.

import { execFileSync } from "node:child_process";
import { readdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { build } from "esbuild";

const root = import.meta.dirname;
const dist = join(root, "dist");
rmSync(dist, { recursive: true, force: true });
await build({
  entryPoints: ["src/index.ts"],
  absWorkingDir: root,
  outdir: "dist",
  bundle: true,
  packages: "external",
  platform: "node",
  format: "esm",
  target: "node22",
  logLevel: "warning",
});

const tsc = fileURLToPath(new URL("bin/tsc", import.meta.resolve("typescript/package.json")));
const flags =
  "--declaration --emitDeclarationOnly --strict --rewriteRelativeImportExtensions --module nodenext --target es2022 --skipLibCheck --ignoreConfig";
execFileSync(
  process.execPath,
  [tsc, "src/index.ts", ...flags.split(" "), "--types", "", "--outDir", dist],
  { cwd: root, stdio: "inherit" },
);
// Declarations keep the source's `.ts` specifiers, which name files the package does not ship.
for (const file of readdirSync(dist).filter((name) => name.endsWith(".d.ts"))) {
  const path = join(dist, file);
  writeFileSync(path, readFileSync(path, "utf8").replace(/(from "\.\/[^"]+)\.ts"/g, '$1.js"'));
}
