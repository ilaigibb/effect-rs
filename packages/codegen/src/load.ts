// Loads a TypeScript module the way its own toolchain would, with `effect` left out of the bundle
// and imported from the one copy this package runs (the app's, as a peer dependency), so its
// schemas are values of the very Effect that reads them.

import { build, type BuildOptions } from "esbuild";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { createRequire } from "node:module";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { pathToFileURL } from "node:url";

const require = createRequire(import.meta.url);
// Run from a checkout of rsfx, the codegen reads rsfx's own packages from source, as its bin does.
// Installed, they ship only their build, so the condition would name files that are not there.
const conditions = import.meta.filename.split(/[\\/]/).includes("node_modules")
  ? ["source", "bun", "import", "module", "default"]
  : ["rsfx-source", "source", "bun", "import", "module", "default"];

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
    ...buildOptions(options, stubbed),
    entryPoints: [file],
  });
  const exports = await importBundle(result.outputFiles[0]!.text, file);
  return { exports, stubbed: [...stubbed] };
}

/**
 * Loads several modules in one bundle, so a value one module re-exports from another is the same
 * object in both. Returns each module's exports, in order, and the import graph of every file read.
 */
export async function loadModules(
  files: ReadonlyArray<string>,
  options: LoadOptions = {},
): Promise<{
  readonly modules: ReadonlyArray<Record<string, unknown>>;
  /** Every file the bundle read, with the files it imports. Absolute paths. */
  readonly graph: ReadonlyMap<string, ReadonlyArray<string>>;
}> {
  const resolveDir = process.cwd();
  const result = await build({
    ...buildOptions(options, new Set()),
    metafile: true,
    stdin: {
      contents: files
        .map((file, i) => `export * as m${i} from ${JSON.stringify(file)};`)
        .join("\n"),
      resolveDir,
      sourcefile: "rsfx-modules.ts",
      loader: "ts",
    },
  });
  const graph = new Map<string, Array<string>>();
  for (const [input, { imports }] of Object.entries(result.metafile.inputs)) {
    if (input === "rsfx-modules.ts") continue;
    graph.set(
      resolve(resolveDir, input),
      imports.filter((entry) => !entry.external).map((entry) => resolve(resolveDir, entry.path)),
    );
  }
  const namespace = await importBundle(result.outputFiles[0]!.text, join(resolveDir, "rsfx.ts"));
  return { modules: files.map((_, i) => namespace[`m${i}`] as Record<string, unknown>), graph };
}

function buildOptions(options: LoadOptions, stubbed: Set<string>) {
  return {
    bundle: true,
    write: false,
    format: "esm",
    platform: "node",
    target: "node22",
    logLevel: "silent",
    conditions,
    nodePaths: [...(options.nodePaths ?? [])],
    plugins: [
      {
        name: "rsfx-resolve",
        setup(builder) {
          builder.onResolve({ filter: /^effect(\/.*)?$/ }, (args) => ({
            path: pathToFileURL(require.resolve(args.path)).href,
            external: true,
          }));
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
  } satisfies BuildOptions;
}

/** Imports bundled code as if it lived at `file`, so its `require` resolves from there. */
async function importBundle(code: string, file: string): Promise<Record<string, unknown>> {
  const directory = mkdtempSync(join(tmpdir(), "rsfx-load-"));
  const out = join(directory, "module.mjs");
  try {
    const banner = `import { createRequire as __rsfxCreateRequire } from "node:module"; const require = __rsfxCreateRequire(${JSON.stringify(pathToFileURL(file).href)});\n`;
    // A shebang must be the first line, and nothing runs this file as a script.
    writeFileSync(out, banner + code.replace(/^#!.*/, ""));
    return (await import(pathToFileURL(out).href)) as Record<string, unknown>;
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
