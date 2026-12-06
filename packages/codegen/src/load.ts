// Loads a TypeScript module the way its own toolchain would, with `effect` resolved to the copy
// this package runs, so its schemas are live values our Effect can read.

import { build } from "esbuild";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { createRequire } from "node:module";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { pathToFileURL } from "node:url";

const require = createRequire(import.meta.url);
const effectRoot = dirname(require.resolve("effect/package.json"));

export interface LoadOptions {
  /** Packages that cannot be resolved are replaced by inert stubs instead of failing the load. */
  readonly stubUnresolved?: boolean;
  /** Extra `node_modules` folders to resolve bare imports from, e.g. a repo's linked workspace packages. */
  readonly nodePaths?: ReadonlyArray<string>;
}

/**
 * Bundles `file` and its first-party imports into one module and imports it. Bare imports that do
 * not resolve become stubs when `stubUnresolved` is set, so a contract module that merely touches
 * an uninstalled package can still be read. Returns the module's exports and the stubbed packages.
 */
export async function loadModule(
  file: string,
  options: LoadOptions = {},
): Promise<{ readonly exports: Record<string, unknown>; readonly stubbed: ReadonlyArray<string> }> {
  const stubbed = new Set<string>();
  const result = await build({
    entryPoints: [file],
    bundle: true,
    write: false,
    format: "esm",
    platform: "node",
    target: "node22",
    logLevel: "silent",
    conditions: ["source", "bun", "import", "module", "default"],
    alias: { effect: effectRoot },
    nodePaths: [...(options.nodePaths ?? [])],
    plugins: [
      {
        name: "rsfx-resolve",
        setup(builder) {
          builder.onResolve({ filter: /^effect(\/.*)?$/ }, (args) => {
            const subpath = args.path.slice("effect".length);
            return { path: require.resolve(`effect${subpath}`) };
          });
          if (!options.stubUnresolved) return;
          builder.onResolve({ filter: /^[^./]/ }, async (args) => {
            if (args.path.startsWith("node:") || args.pluginData === "stub-probe") return undefined;
            const resolved = await builder.resolve(args.path, {
              kind: args.kind,
              resolveDir: args.resolveDir,
              pluginData: "stub-probe",
            });
            if (resolved.errors.length === 0) return undefined;
            stubbed.add(args.path);
            return { path: args.path, namespace: "rsfx-stub" };
          });
          builder.onLoad({ filter: /.*/, namespace: "rsfx-stub" }, () => ({
            contents: STUB_MODULE,
            loader: "js",
          }));
        },
      },
    ],
  });
  const directory = mkdtempSync(join(tmpdir(), "rsfx-load-"));
  const out = join(directory, "module.mjs");
  try {
    const banner = `import { createRequire as __rsfxCreateRequire } from "node:module"; const require = __rsfxCreateRequire(${JSON.stringify(pathToFileURL(file).href)});\n`;
    // A shebang must be the first line, and nothing runs this file as a script.
    writeFileSync(out, banner + result.outputFiles[0]!.text.replace(/^#!.*/, ""));
    const exports = (await import(pathToFileURL(out).href)) as Record<string, unknown>;
    return { exports, stubbed: [...stubbed] };
  } finally {
    rmSync(directory, { recursive: true, force: true });
  }
}

// Any property access, call or construction on the stub yields another stub. esbuild copies a CJS
// module into a fresh object that inherits the module's prototype, so named imports find the stub
// through `getPrototypeOf`.
const STUB_MODULE = `
const named = new Proxy({}, { get: (_, key) => (key === "then" ? undefined : stub) });
const handler = {
  getPrototypeOf() { return named; },
  get(target, key) {
    if (key === Symbol.toPrimitive) return () => "";
    if (key === "then") return undefined;
    if (key === "__esModule") return true;
    return stub;
  },
  apply() { return stub; },
  construct() { return stub; },
};
const stub = new Proxy(function () {}, handler);
module.exports = stub;
`;
