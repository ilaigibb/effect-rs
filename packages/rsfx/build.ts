// Builds what the npm package ships: Node strips TypeScript types, but never inside `node_modules`,
// so the published entry points are JavaScript, with declarations for the subpaths users import.
// `effect` (a peer dependency) and `esbuild` stay imports.

import { execFileSync } from "node:child_process";
import { readdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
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

const tsc = fileURLToPath(new URL("bin/tsc", import.meta.resolve("typescript/package.json")));
const types = join(root, "dist", "testing");
const flags =
  "--declaration --emitDeclarationOnly --strict --rewriteRelativeImportExtensions --module nodenext --target es2022 --skipLibCheck";
execFileSync(
  process.execPath,
  [tsc, "src/testing/index.ts", ...flags.split(" "), "--types", "", "--outDir", types],
  { cwd: root, stdio: "inherit" },
);
// Declarations keep the source's `.ts` specifiers, which name files the package does not ship.
for (const file of readdirSync(types).filter((name) => name.endsWith(".d.ts"))) {
  const path = join(types, file);
  writeFileSync(path, readFileSync(path, "utf8").replace(/(from "\.\/[^"]+)\.ts"/g, '$1.js"'));
}
