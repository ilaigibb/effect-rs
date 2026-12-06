// The TypeScript half of `rsfx::import!`: loads every module of the configured contract packages
// in one bundle and describes what each module exports. Rust's `rsfx-build` turns the description
// into the cache crate, one Rust file per TypeScript file.
//
// A value one module re-exports from another is one item with one home, the file that defines it,
// so `Todo` imported from a barrel and from its own file is the same Rust type.

import { existsSync, readdirSync, readFileSync, statSync } from "node:fs";
import { dirname, join, relative, resolve, sep } from "node:path";
import { build } from "esbuild";
import { Schema, SchemaAST, SchemaRepresentation } from "effect";
import { loadModules } from "./load.ts";

export interface ImportJson {
  readonly packages: ReadonlyArray<PackageInfo>;
  readonly files: ReadonlyArray<FileInfo>;
  /** What Rust can generate: schemas and constants, each defined once in its home file. */
  readonly items: ReadonlyArray<Item>;
  /** One representation per schema item, sharing `references`. */
  readonly representations: ReadonlyArray<unknown>;
  readonly references: Record<string, unknown>;
  /** Every file the load read, outside `effect`: the cache is stale when one changes. */
  readonly inputs: ReadonlyArray<string>;
}

export interface PackageInfo {
  readonly name: string;
  readonly dir: string;
  /** Export subpath (`.`, `./todos`) to the file it resolves to, relative to `dir`. */
  readonly exports: Record<string, string>;
}

export interface FileInfo {
  readonly package: number;
  /** Relative to the package directory, with `/` separators. */
  readonly file: string;
  readonly exports: ReadonlyArray<ExportInfo>;
}

export type ExportInfo =
  | { readonly name: string; readonly item: number }
  | {
      readonly name: string;
      readonly unsupported: "schema" | "function" | "rpc-group" | "http-api" | "value";
      readonly detail: string;
    };

export type Item = { readonly name: string; readonly home: number } & (
  | { readonly kind: "schema"; readonly representation: number }
  | { readonly kind: "constant"; readonly value: unknown }
);

const SOURCE = /\.(?:ts|tsx|mts|cts)$/;
const NOT_SOURCE = /\.d\.[cm]?ts$|\.(?:test|spec)\.[cm]?tsx?$/;
// Conditions read when an export points at different files: the TypeScript source wins.
const CONDITIONS = new Set(["source", "types", "import", "module", "node", "default"]);

/** Describes the configured packages for the Rust cache crate. */
export async function importPackages(directories: ReadonlyArray<string>): Promise<ImportJson> {
  const packages = directories.map((directory) => readPackage(resolve(directory)));
  const entries = packages.flatMap((pkg) =>
    Object.values(pkg.exports).map((file) => join(pkg.dir, file)),
  );
  if (entries.length === 0) throw new Error("the configured packages export no TypeScript files");
  const sources = await firstPartyFiles(entries, packages);
  const { modules, graph } = await loadModules(sources);

  const packageOf = (path: string) =>
    packages.findIndex((pkg) => path.startsWith(pkg.dir + sep) || path === pkg.dir);
  const reaches = reachability(graph);

  // Group every export by the value it holds; the group's home is the file deepest in the
  // import graph, the one the others re-export from.
  interface Group {
    readonly value: unknown;
    readonly holders: Array<{ readonly file: number; readonly name: string }>;
  }
  const groups = new Map<unknown, Group>();
  const files: Array<{ package: number; file: string; exports: Array<ExportInfo> }> = [];
  const pending: Array<{ readonly file: number; readonly name: string; readonly group: Group }> =
    [];
  sources.forEach((path, index) => {
    const exports: Array<ExportInfo> = [];
    files.push({
      package: packageOf(path),
      file: relative(packages[packageOf(path)]!.dir, path).split(sep).join("/"),
      exports,
    });
    for (const [name, value] of Object.entries(modules[index]!)) {
      const unsupported = classify(value);
      if (unsupported) {
        exports.push({ name, ...unsupported });
        continue;
      }
      const key = isObject(value) ? value : `${name}\0${typeof value}\0${String(value)}`;
      let group = groups.get(key);
      if (!group) groups.set(key, (group = { value, holders: [] }));
      group.holders.push({ file: index, name });
      pending.push({ file: index, name, group });
    }
  });

  const items: Array<Item> = [];
  const itemOf = new Map<Group, number>();
  const unsupported = new Map<Group, string>();
  const schemas: Array<{ readonly name: string; readonly schema: Schema.Top }> = [];
  for (const group of groups.values()) {
    const homes = group.holders.filter(
      (holder) =>
        !group.holders.some(
          (other) =>
            other.file !== holder.file && reaches(sources[holder.file]!, sources[other.file]!),
        ),
    );
    const home = homes[0] ?? group.holders[0]!;
    if (Schema.isSchema(group.value)) {
      const problem = jsonProblem(group.value);
      if (problem !== undefined) {
        unsupported.set(group, problem);
        continue;
      }
      itemOf.set(group, items.length);
      items.push({
        name: home.name,
        home: home.file,
        kind: "schema",
        representation: schemas.length,
      });
      schemas.push({ name: home.name, schema: group.value });
    } else {
      itemOf.set(group, items.length);
      items.push({ name: home.name, home: home.file, kind: "constant", value: group.value });
    }
  }
  for (const { file, name, group } of pending) {
    const item = itemOf.get(group);
    files[file]!.exports.push(
      item === undefined
        ? { name, unsupported: "schema", detail: unsupported.get(group)! }
        : { name, item },
    );
  }

  const document = toDocument(schemas);
  const inputs = new Set<string>(packages.map((pkg) => join(pkg.dir, "package.json")));
  for (const path of graph.keys()) {
    const modulesAt = path.lastIndexOf(`${sep}node_modules${sep}`);
    if (modulesAt === -1) inputs.add(path);
    else inputs.add(join(packageRoot(path), "package.json"));
  }
  return {
    packages,
    files,
    items,
    ...document,
    inputs: [...inputs].sort(),
  };
}

/** Exports Rust never generates, with what they are. Schemas and plain constants return nothing. */
function classify(
  value: unknown,
): Omit<Extract<ExportInfo, { unsupported: string }>, "name"> | undefined {
  if (Schema.isSchema(value)) return undefined;
  if (isObject(value) && value.requests instanceof Map)
    return { unsupported: "rpc-group", detail: "an RpcGroup" };
  if (isObject(value) && (isObject(value.groups) || isObject(value.endpoints)))
    return { unsupported: "http-api", detail: "an HttpApi" };
  if (typeof value === "function") return { unsupported: "function", detail: "a function" };
  if (isConstant(value)) return undefined;
  return { unsupported: "value", detail: describe(value) };
}

function isObject(value: unknown): value is Record<string, unknown> {
  return (typeof value === "object" && value !== null) || typeof value === "function";
}

/** A string, number, boolean or null, or an array or plain object of them. */
function isConstant(value: unknown): boolean {
  switch (typeof value) {
    case "string":
    case "boolean":
      return true;
    case "number":
      return Number.isFinite(value);
    case "object": {
      if (value === null) return true;
      if (Array.isArray(value)) return value.every(isConstant);
      const proto = Object.getPrototypeOf(value);
      return (
        (proto === Object.prototype || proto === null) && Object.values(value).every(isConstant)
      );
    }
    default:
      return false;
  }
}

function describe(value: unknown): string {
  if (typeof value === "number") return `the number ${value}`;
  if (typeof value !== "object" || value === null) return `a ${typeof value}`;
  const name = Object.getPrototypeOf(value)?.constructor?.name;
  return name && name !== "Object"
    ? `a ${name}`
    : "an object holding values that are not constants";
}

/**
 * One document for every schema item. Each exported schema becomes a named reference, so a
 * schema used inside another one points at it instead of being copied.
 */
function toDocument(
  schemas: ReadonlyArray<{ readonly name: string; readonly schema: Schema.Top }>,
): {
  readonly representations: ReadonlyArray<unknown>;
  readonly references: Record<string, unknown>;
} {
  const [first, ...rest] = schemas;
  if (first === undefined) return { representations: [], references: {} };
  const exported = new Map<SchemaAST.AST, string>();
  for (const { name, schema } of schemas)
    if (ownsNode(schema.ast) && !exported.has(schema.ast)) exported.set(schema.ast, name);
  const document = SchemaRepresentation.toRepresentations(
    [first.schema.ast, ...rest.map((entry) => entry.schema.ast)],
    { referencePolicy: ({ ast, identifier }) => identifier ?? exported.get(ast) },
  );
  return SchemaRepresentation.toJsonMultiDocument(document) as {
    representations: Array<unknown>;
    references: Record<string, unknown>;
  };
}

/**
 * Why Effect cannot write a schema's document, if it cannot. A filter made from a JavaScript
 * function has no representation, so neither has any schema that uses it.
 */
function jsonProblem(schema: Schema.Top): string | undefined {
  try {
    SchemaRepresentation.toJsonMultiDocument(SchemaRepresentation.toRepresentations([schema.ast]));
    return undefined;
  } catch (error) {
    const text = error instanceof Error ? error.message : String(error);
    const at = /at (\[.*\])/.exec(text)?.[1] ?? "";
    if (/\["checks"\]\[\d+\]\["representation"\]/.test(at)) {
      const where = [...at.matchAll(/\["([^"]+)"\]/g)]
        .map((match) => match[1]!)
        .filter(
          (key) =>
            ![
              "representations",
              "references",
              "checks",
              "representation",
              "propertySignatures",
              "type",
              "name",
              "value",
            ].includes(key),
        );
      return `uses a JavaScript filter function${where.length > 0 ? ` (in ${where.join(".")})` : ""}`;
    }
    return `has no Effect schema document: ${text.split("\n")[0]}`;
  }
}

// Effect's bare keywords (`Schema.String`, ...) are shared by every schema built on them.
const KEYWORDS = new Set([
  "String",
  "Number",
  "Boolean",
  "BigInt",
  "Symbol",
  "Unknown",
  "Any",
  "Never",
  "Null",
  "Undefined",
  "Void",
  "ObjectKeyword",
]);

/**
 * Whether naming a reference after this export names only it. `toRepresentations` keys references
 * by the encoded end of a schema, which a transformation shares with whatever it decodes from,
 * and a bare keyword shares with every schema.
 */
function ownsNode(ast: SchemaAST.AST): boolean {
  if (ast.encoding !== undefined) return false;
  return !(KEYWORDS.has(ast._tag) && ast.checks === undefined && ast.annotations === undefined);
}

function reachability(graph: ReadonlyMap<string, ReadonlyArray<string>>) {
  const memo = new Map<string, Set<string>>();
  const reachable = (from: string): Set<string> => {
    let seen = memo.get(from);
    if (seen) return seen;
    seen = new Set();
    memo.set(from, seen);
    const stack = [...(graph.get(from) ?? [])];
    while (stack.length > 0) {
      const next = stack.pop()!;
      if (seen.has(next)) continue;
      seen.add(next);
      stack.push(...(graph.get(next) ?? []));
    }
    return seen;
  };
  return (from: string, to: string) => reachable(from).has(to);
}

/**
 * The TypeScript files of the configured packages that their exports reach. Only esbuild runs
 * here; other packages stay external so nothing outside the packages is read.
 */
async function firstPartyFiles(
  entries: ReadonlyArray<string>,
  packages: ReadonlyArray<PackageInfo>,
): Promise<Array<string>> {
  const result = await build({
    entryPoints: [...entries],
    bundle: true,
    write: false,
    metafile: true,
    packages: "external",
    platform: "node",
    format: "esm",
    logLevel: "silent",
    outdir: "rsfx-discover",
    absWorkingDir: process.cwd(),
  });
  const files = new Set(entries);
  for (const input of Object.keys(result.metafile.inputs)) {
    const path = resolve(process.cwd(), input);
    if (SOURCE.test(path) && packages.some((pkg) => path.startsWith(pkg.dir + sep)))
      files.add(path);
  }
  return [...files].sort();
}

function readPackage(dir: string): PackageInfo {
  const path = join(dir, "package.json");
  if (!existsSync(path)) throw new Error(`${dir} has no package.json`);
  const json = JSON.parse(readFileSync(path, "utf8")) as {
    name?: string;
    exports?: unknown;
    main?: string;
  };
  if (!json.name) throw new Error(`${path} has no "name"`);
  const exports: Record<string, string> = {};
  const map = exportMap(json.exports ?? json.main);
  for (const [subpath, target] of Object.entries(map)) {
    const file = pickTarget(target);
    if (file === undefined) continue;
    if (subpath.includes("*")) {
      for (const [match, path] of expandPattern(dir, file))
        exports[subpath.replace("*", match)] = path;
    } else if (SOURCE.test(file) && !NOT_SOURCE.test(file) && existsSync(join(dir, file))) {
      exports[subpath] = normalize(file);
    }
  }
  return { name: json.name, dir, exports };
}

function exportMap(exports: unknown): Record<string, unknown> {
  if (typeof exports === "string" || Array.isArray(exports)) return { ".": exports };
  if (!isObject(exports)) return {};
  return Object.keys(exports).every((key) => key.startsWith(".")) ? exports : { ".": exports };
}

/** The file an export target resolves to, preferring TypeScript sources as `CONDITIONS` reads. */
function pickTarget(target: unknown): string | undefined {
  if (typeof target === "string") return target;
  if (Array.isArray(target)) return target.map(pickTarget).find((file) => file !== undefined);
  if (!isObject(target)) return undefined;
  let fallback: string | undefined;
  for (const [condition, value] of Object.entries(target)) {
    if (!CONDITIONS.has(condition)) continue;
    const file = pickTarget(value);
    if (file === undefined) continue;
    if (SOURCE.test(file) && !NOT_SOURCE.test(file)) return file;
    fallback ??= file;
  }
  return fallback;
}

/** Files an export pattern such as `./src/*.ts` matches, with what `*` stands for. */
function expandPattern(dir: string, pattern: string): Array<readonly [string, string]> {
  const [prefix, suffix] = normalize(pattern).split("*") as [string, string];
  const out: Array<readonly [string, string]> = [];
  const walk = (relativeDir: string) => {
    const absolute = join(dir, relativeDir);
    if (!existsSync(absolute)) return;
    for (const name of readdirSync(absolute)) {
      if (name === "node_modules") continue;
      const path = relativeDir ? `${relativeDir}/${name}` : name;
      if (statSync(join(dir, path)).isDirectory()) walk(path);
      else if (
        path.startsWith(prefix) &&
        path.endsWith(suffix) &&
        SOURCE.test(path) &&
        !NOT_SOURCE.test(path)
      )
        out.push([path.slice(prefix.length, path.length - suffix.length), path]);
    }
  };
  walk(dirname(`${prefix}x`) === "." ? "" : dirname(`${prefix}x`));
  return out;
}

function normalize(file: string): string {
  return file.replace(/^\.\//, "");
}

function packageRoot(file: string): string {
  let dir = dirname(file);
  while (!existsSync(join(dir, "package.json")) && dirname(dir) !== dir) dir = dirname(dir);
  return dir;
}
