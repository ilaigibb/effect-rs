// The eval: how many of the test repos' real contracts survive the trip to Rust and back.
//
//   vp run eval                  every test repo (clone them first with `vp run test-repos`)
//   vp run eval t3code hazel     only these
//   vp run eval --reuse          keep the modules already loaded; for Rust-side changes
//
// For each repo: find modules that export schemas or contracts, load them with our pinned Effect,
// dump each schema's document, generate Rust, compile it, then let real Effect judge the Rust side:
// Effect-made samples must decode in Rust and come back as the same JSON (or a value Effect calls
// equivalent), Rust must accept and reject the same mutated values Effect does, and the document the
// Rust type describes must read back in Effect as the same schema. Writes `.data/eval/report.md`.

import { execFileSync, spawn } from "node:child_process";
import {
  existsSync,
  mkdirSync,
  readdirSync,
  readFileSync,
  rmSync,
  statSync,
  symlinkSync,
  writeFileSync,
} from "node:fs";
import { cpus } from "node:os";
import { basename, dirname, join, relative, resolve } from "node:path";
import { Exit, Schema, SchemaRepresentation } from "effect";
import { revivers, toTypeScript, type ExportJson } from "../src/document.ts";
import { canonical, deepEqual, firstDifference, hasLoneSurrogate, type Json } from "./values.ts";

const root = resolve(import.meta.dirname, "../../..");
const reposDir = join(root, ".test-repos");
const outDir = join(root, ".data", "eval");
const targetDir = join(outDir, "target");
const ALL_REPOS = ["t3code", "opencode", "hazel"];

// ---------------------------------------------------------------- discovery

const SKIP_DIRS = new Set([
  "node_modules",
  ".git",
  ".repos",
  ".context",
  "dist",
  "build",
  "out",
  "coverage",
  ".turbo",
  ".next",
  "test",
  "tests",
  "__tests__",
  "e2e",
  "fixtures",
]);
const CONTRACT =
  /export\s+(?:const|class)\s+\w+[^\n]*(?:\bSchema\.\w+|RpcGroup\.make|HttpApi(?:Group)?\.make|HttpApiEndpoint\.\w+)/;
const IMPORTS_EFFECT = /from\s+["']effect(?:\/[\w-]+)*["']/;

export function discover(directory: string, out: Array<string> = []): Array<string> {
  for (const name of readdirSync(directory)) {
    const path = join(directory, name);
    const stat = statSync(path, { throwIfNoEntry: false });
    if (!stat) continue;
    if (stat.isDirectory()) {
      if (!SKIP_DIRS.has(name) && !name.startsWith(".")) discover(path, out);
    } else if (/\.tsx?$/.test(name) && !/\.(test|spec|d|stories)\.tsx?$/.test(name)) {
      const text = readFileSync(path, "utf8");
      if (IMPORTS_EFFECT.test(text) && CONTRACT.test(text)) out.push(path);
    }
  }
  return out;
}

/**
 * Links every package of the repo's workspace into `<into>/node_modules`, so imports between
 * them resolve to source without installing the repo. Returns that folder.
 */
function linkWorkspace(directory: string, into: string): string {
  const nodeModules = join(into, "node_modules");
  const walk = (dir: string) => {
    for (const name of readdirSync(dir)) {
      const path = join(dir, name);
      if (name === "package.json") {
        const pkg = JSON.parse(readFileSync(path, "utf8")) as { name?: unknown };
        const link = typeof pkg.name === "string" ? join(nodeModules, pkg.name) : undefined;
        if (link && !existsSync(link)) {
          mkdirSync(dirname(link), { recursive: true });
          symlinkSync(dir, link, "junction");
        }
      } else if (
        !SKIP_DIRS.has(name) &&
        !name.startsWith(".") &&
        statSync(path, { throwIfNoEntry: false })?.isDirectory()
      ) {
        walk(path);
      }
    }
  };
  walk(directory);
  return nodeModules;
}

// ---------------------------------------------------------------- child processes

let childNodePath = "";

function runChild(args: ReadonlyArray<string>, timeoutMs: number): Promise<void> {
  return new Promise((done) => {
    const child = spawn(process.execPath, args, {
      stdio: "ignore",
      env: { ...process.env, RSFX_NODE_PATH: childNodePath },
    });
    const timer = setTimeout(() => child.kill(), timeoutMs);
    child.on("exit", () => {
      clearTimeout(timer);
      done();
    });
  });
}

async function pool<T, R>(
  items: ReadonlyArray<T>,
  size: number,
  work: (item: T, index: number) => Promise<R>,
): Promise<Array<R>> {
  const results: Array<R> = Array.from({ length: items.length });
  let next = 0;
  await Promise.all(
    Array.from({ length: Math.min(size, items.length) }, async () => {
      while (next < items.length) {
        const index = next++;
        results[index] = await work(items[index]!, index);
      }
    }),
  );
  return results;
}

const inspectScript = join(import.meta.dirname, "inspect.ts");

function readJson<T>(path: string): T | undefined {
  return existsSync(path) ? (JSON.parse(readFileSync(path, "utf8")) as T) : undefined;
}

// ---------------------------------------------------------------- types

interface Mutation {
  readonly json: Json;
  readonly effect: boolean;
}
interface InspectedSchema {
  readonly name: string;
  readonly export?: ExportJson;
  readonly documentError?: string;
  readonly sampleError?: string;
  readonly samples?: ReadonlyArray<Json>;
  readonly encodeFailures?: number;
  readonly mutations?: ReadonlyArray<Mutation>;
}
interface Inspected {
  readonly loadError?: string;
  readonly stubbed?: ReadonlyArray<string>;
  readonly schemas?: ReadonlyArray<InspectedSchema>;
  readonly moduleExport?: ExportJson;
}

/** One generated Rust module: a whole TS module (`m<k>`), or one schema of it (`s<id>`). Root `R<id>` is schema `id`. */
interface Unit {
  readonly name: string;
  readonly ids: ReadonlyArray<number>;
  readonly export: ExportJson;
}

interface SchemaResult {
  readonly id: number;
  readonly module: string;
  readonly name: string;
  stage: "document" | "sample" | "generate" | "compile" | "run" | "done";
  failure?: { readonly category: string; readonly detail: string };
  roundTrip?: {
    identical: number;
    equivalent: number;
    failed: number;
    loneSurrogate: number;
    nonFinite: number;
    beyondChrono: number;
    undefinedDropped: number;
    total: number;
  };
  invalid?: {
    agree: number;
    rustLenient: number;
    rustStrict: number;
    nonFinite: number;
    informalDate: number;
    beyondChrono: number;
    total: number;
  };
  document?: {
    effectReads: boolean;
    equivalent: boolean;
    acceptsSamples: boolean;
    typescript: boolean;
    difference?: string;
  };
}

// ---------------------------------------------------------------- categorizing

/** A message with its specifics removed, so equal causes count together. */
function bucket(message: string): string {
  return message
    .replace(/`[^`]*`/g, "`_`")
    .replace(/"[^"]*"/g, '"_"')
    .replace(/\b\d+(\.\d+)?\b/g, "N")
    .replace(/\s+at .*$/s, "")
    .slice(0, 160);
}

function fail(result: SchemaResult, category: string, detail: string) {
  result.failure ??= { category, detail: detail.slice(0, 400) };
}

// ---------------------------------------------------------------- documents

function documentCategory(difference: string): string {
  // `$.types.0.checks` -> the last structural keys, which say what kind of thing differs.
  const keys = difference
    .split(":")[0]!
    .split(".")
    .filter((key) => !/^\d+$/.test(key) && key !== "$");
  return keys.slice(-2).join(".") || "root";
}

function checkDocument(
  original: ExportJson,
  rustExport: ExportJson,
  samples: ReadonlyArray<Json>,
): NonNullable<SchemaResult["document"]> {
  let effectReads = false;
  let acceptsSamples = false;
  let typescript = false;
  let rustDocument: SchemaRepresentation.MultiDocument | undefined;
  try {
    rustDocument = SchemaRepresentation.fromJsonMultiDocument({
      representations: rustExport.representations,
      references: rustExport.references,
    } as Schema.Json);
    effectReads = true;
  } catch {
    // reported as effectReads: false
  }
  if (rustDocument) {
    try {
      const schema = SchemaRepresentation.fromRepresentation(
        { representation: rustDocument.representations[0], references: rustDocument.references },
        { revivers },
      );
      const decode = Schema.decodeUnknownExit(Schema.toCodecJson(schema));
      acceptsSamples = samples.every((sample) => Exit.isSuccess(decode(sample)));
    } catch {
      acceptsSamples = false;
    }
    try {
      toTypeScript(rustExport);
      typescript = true;
    } catch {
      typescript = false;
    }
  }
  const left = canonical(original.representations[0], original.references);
  const right = canonical(rustExport.representations[0], rustExport.references);
  const difference = firstDifference(left, right);
  return {
    effectReads,
    equivalent: difference === undefined,
    acceptsSamples,
    typescript,
    ...(difference ? { difference } : {}),
  };
}

// ---------------------------------------------------------------- rust

function cargo(args: ReadonlyArray<string>, cwd: string): string {
  try {
    return execFileSync("cargo", args, {
      cwd,
      encoding: "utf8",
      maxBuffer: 1 << 30,
      env: { ...process.env, CARGO_TARGET_DIR: targetDir },
      stdio: ["ignore", "pipe", "pipe"],
    });
  } catch (error) {
    return String((error as { stdout?: string }).stdout ?? "");
  }
}

// Small shards keep each compiler process small and let cargo build them in parallel. Their
// package names carry the repo: cargo hashes path packages by relative path, so `shards/s0` of
// two repos would share one artifact in the shared target folder.
const SHARDS = 16;

/** Leaves the file alone when its text is unchanged, so cargo does not rebuild that shard. */
function writeIfChanged(path: string, text: string) {
  if (!existsSync(path) || readFileSync(path, "utf8") !== text) writeFileSync(path, text);
}

/**
 * Writes the runner: shard libraries that cargo builds in parallel, each holding some units and a
 * plain `dispatch` (so serde's code is generated inside the shard), and a binary that answers
 * requests on stdin.
 */
function writeCrate(
  repo: string,
  crate: string,
  units: ReadonlyArray<Unit>,
  shardOf: Map<string, number>,
) {
  const dependencies = `rs-effx = { path = ${JSON.stringify(join(root, "packages", "effect").replaceAll("\\", "/"))}, default-features = false, features = ["derive"] }
serde = { version = "1", features = ["derive"] }
serde_json = "1"
`;
  const shards = Array.from({ length: SHARDS }, (_, shard) =>
    units.filter((unit) => shardOf.get(unit.name) === shard),
  );
  shards.forEach((shardUnits, shard) => {
    const dir = join(crate, "shards", `s${shard}`);
    mkdirSync(join(dir, "src"), { recursive: true });
    writeIfChanged(
      join(dir, "Cargo.toml"),
      `[package]
name = "${crateName(repo)}-shard-${shard}"
version = "0.0.0"
edition = "2024"
publish = false

[dependencies]
${dependencies}`,
    );
    const modules = shardUnits
      .map((unit) => `#[path = "../../../units/${unit.name}.rs"]\nmod ${unit.name};`)
      .join("\n");
    const arms = shardUnits
      .flatMap((unit) =>
        unit.ids.map((id) => `        ${id} => run::<${unit.name}::R${id}>(op, text),`),
      )
      .join("\n");
    writeIfChanged(
      join(dir, "src", "lib.rs"),
      `${modules}

fn run<T: rsfx::schema::Schema + serde::Serialize + serde::de::DeserializeOwned + 'static>(op: &str, text: &str) -> Result<String, String> {
    match op {
        "document" => Ok(rsfx::schema::Export::new().schema::<T>("Root").to_json().to_string()),
        _ => {
            let value: T = rsfx::schema::decode_str(text).map_err(|error| error.to_string())?;
            rsfx::schema::encode(&value).map(|json| json.to_string()).map_err(|error| error.to_string())
        }
    }
}

pub fn dispatch(id: u64, op: &str, text: &str) -> Option<Result<String, String>> {
    Some(match id {
${arms}
        _ => return None,
    })
}
`,
    );
  });
  const members = shards.map((_, shard) => `"shards/s${shard}"`).join(", ");
  const shardDependencies = shards
    .map((_, shard) => `${crateName(repo)}-shard-${shard} = { path = "shards/s${shard}" }`)
    .join("\n");
  writeIfChanged(
    join(crate, "Cargo.toml"),
    `[package]
name = "${crateName(repo)}"
version = "0.0.0"
edition = "2024"
publish = false

[workspace]
members = [${members}]

[dependencies]
${dependencies}${shardDependencies}
`,
  );
  const shardCalls = shards.map(
    (_, shard) =>
      `        .or_else(|| ${crateName(repo).replaceAll("-", "_")}_shard_${shard}::dispatch(id, op, text))`,
  );
  mkdirSync(join(crate, "src"), { recursive: true });
  writeIfChanged(
    join(crate, "src", "main.rs"),
    `use std::io::{BufRead, Write};

fn dispatch(id: u64, op: &str, text: &str) -> Result<String, String> {
    None
${shardCalls.join("\n")}
        .unwrap_or_else(|| Err("unknown schema".into()))
}

fn main() {
    std::panic::set_hook(Box::new(|_| {}));
    let stdout = std::io::stdout();
    let mut out = std::io::BufWriter::new(stdout.lock());
    for line in std::io::stdin().lock().lines() {
        let request: serde_json::Value = serde_json::from_str(&line.unwrap()).unwrap();
        let (id, op, text) = (request["id"].as_u64().unwrap(), request["op"].as_str().unwrap().to_string(), request["json"].as_str().unwrap_or("null").to_string());
        let result = std::panic::catch_unwind(|| dispatch(id, &op, &text)).unwrap_or_else(|panic| {
            Err(format!("panic: {}", panic.downcast_ref::<String>().cloned().or_else(|| panic.downcast_ref::<&str>().map(|s| s.to_string())).unwrap_or_default()))
        });
        let response = match result {
            Ok(json) => serde_json::json!({ "ok": json }),
            Err(error) => serde_json::json!({ "error": error }),
        };
        writeln!(out, "{response}").unwrap();
    }
}
`,
  );
}

/** Spreads units over the shards by generated size, largest first. */
function assignShards(crate: string, units: ReadonlyArray<Unit>, shardOf: Map<string, number>) {
  const size = (unit: Unit) => statSync(join(crate, "units", `${unit.name}.rs`)).size;
  const load: Array<number> = Array.from({ length: SHARDS }, () => 0);
  for (const unit of [...units].sort((a, b) => size(b) - size(a))) {
    const shard = load.indexOf(Math.min(...load));
    shardOf.set(unit.name, shard);
    load[shard]! += size(unit);
  }
}

/**
 * Generates each unit. Roots that fail are recorded and left out; returns the units that still
 * have roots, with their exports trimmed to match.
 */
function generateUnits(
  work: string,
  crate: string,
  units: ReadonlyArray<Unit>,
  results: Map<number, SchemaResult>,
): Array<Unit> {
  if (units.length === 0) return [];
  const input = join(work, "generate.json");
  writeFileSync(
    input,
    JSON.stringify(units.map((unit) => ({ unit: unit.name, export: unit.export }))),
  );
  const output = cargo(
    [
      "run",
      "--quiet",
      "-p",
      "rsfx-build",
      "--example",
      "eval_codegen",
      "--",
      input,
      join(crate, "units"),
    ],
    root,
  );
  const report = JSON.parse(output.trim() || "[]") as Array<{
    unit: string;
    failed: Array<{ index: number; errors: Array<string> }>;
  }>;
  const failedRoots = new Map(report.map(({ unit, failed }) => [unit, failed]));
  return units.flatMap((unit) => {
    const failed = failedRoots.get(unit.name) ?? [];
    for (const { index, errors } of failed) {
      const result = results.get(unit.ids[index]!)!;
      result.stage = "generate";
      fail(result, `generate: ${bucket(errors[0]!.replace(/^[^:]*: /, ""))}`, errors[0]!);
    }
    const keep = unit.ids
      .map((_, index) => index)
      .filter((index) => !failed.some((root) => root.index === index));
    return keep.length === 0 ? [] : [subUnit(unit, unit.name, keep)];
  });
}

/** The unit with only the roots at `indexes`; the references stay shared. */
function subUnit(unit: Unit, name: string, indexes: ReadonlyArray<number>): Unit {
  return {
    name,
    ids: indexes.map((index) => unit.ids[index]!),
    export: {
      names: indexes.map((index) => unit.export.names[index]!),
      representations: indexes.map((index) => unit.export.representations[index]!),
      references: unit.export.references,
    },
  };
}

function halve(unit: Unit): [Unit, Unit] {
  const indexes = unit.ids.map((_, index) => index);
  const middle = Math.ceil(indexes.length / 2);
  return [
    subUnit(unit, `${unit.name}_0`, indexes.slice(0, middle)),
    subUnit(unit, `${unit.name}_1`, indexes.slice(middle)),
  ];
}

/** Generated Rust above this many bytes per unit takes rustc past ~1 GB. */
const MAX_UNIT_BYTES = 600_000;

/**
 * Halves units whose generated Rust is too big to compile within the eval's memory budget. A
 * single schema still too big is reported, not compiled.
 */
function shrink(
  work: string,
  crate: string,
  units: ReadonlyArray<Unit>,
  results: Map<number, SchemaResult>,
): Array<Unit> {
  const size = (unit: Unit) => statSync(join(crate, "units", `${unit.name}.rs`)).size;
  const fit: Array<Unit> = [];
  let pending = [...units];
  while (pending.length > 0) {
    const halves: Array<Unit> = [];
    for (const unit of pending) {
      const bytes = size(unit);
      if (bytes <= MAX_UNIT_BYTES) fit.push(unit);
      else if (unit.ids.length > 1) halves.push(...halve(unit));
      else {
        const result = results.get(unit.ids[0]!)!;
        result.stage = "compile";
        fail(
          result,
          "compile: generated Rust too large for the eval's memory budget",
          `${bytes} bytes`,
        );
      }
    }
    pending = generateUnits(work, crate, halves, results);
  }
  return fit;
}

/**
 * Builds the runner. A unit that fails to compile is cut in half until the failing schema is
 * alone, then dropped; halving keeps the generated code from multiplying. Returns the binary and
 * the units it holds.
 */
function compile(
  repo: string,
  work: string,
  crate: string,
  units: Array<Unit>,
  results: Map<number, SchemaResult>,
): { readonly binary: string; readonly units: ReadonlyArray<Unit> } | undefined {
  units = shrink(work, crate, units, results);
  const shardOf = new Map<string, number>();
  assignShards(crate, units, shardOf);
  for (let round = 0; round < 64 && units.length > 0; round++) {
    writeCrate(repo, crate, units, shardOf);
    const output = cargo(["build", "--quiet", "--message-format=json"], crate);
    const failing = new Map<string, string>();
    let otherError: string | undefined;
    for (const line of output.split("\n")) {
      if (!line.startsWith("{")) continue;
      const message = JSON.parse(line) as {
        reason: string;
        message?: {
          level: string;
          message: string;
          spans: Array<{ file_name: string; text: Array<{ text: string }> }>;
        };
      };
      if (message.reason !== "compiler-message" || message.message?.level !== "error") continue;
      const span = message.message.spans[0];
      const file = span?.file_name.match(/\b([ms]\d+(?:_\d+)*)\.rs$/);
      const fromShard = span?.text
        .map((text) => text.text.match(/\b([ms]\d+(?:_\d+)*)::/))
        .find(Boolean);
      const unit = file?.[1] ?? fromShard?.[1];
      if (unit === undefined) otherError ??= message.message.message;
      else if (!failing.has(unit)) failing.set(unit, message.message.message);
    }
    if (failing.size === 0) {
      if (otherError !== undefined)
        return (console.error(`  compile error outside schemas: ${otherError}`), undefined);
      return {
        binary: join(
          targetDir,
          "debug",
          `${crateName(repo)}${process.platform === "win32" ? ".exe" : ""}`,
        ),
        units,
      };
    }
    const halves: Array<Unit> = [];
    for (const [name, message] of failing) {
      const unit = units.find((candidate) => candidate.name === name)!;
      if (unit.ids.length === 1) {
        const result = results.get(unit.ids[0]!)!;
        result.stage = "compile";
        fail(result, `compile: ${bucket(message)}`, message);
        continue;
      }
      for (const half of halve(unit)) {
        // A half stays in its unit's shard, so the other shards stay built.
        shardOf.set(half.name, shardOf.get(unit.name)!);
        halves.push(half);
      }
    }
    units = [
      ...units.filter((unit) => !failing.has(unit.name)),
      ...generateUnits(work, crate, halves, results),
    ];
  }
  console.error(`  ${repo}: the runner did not build; no schema was run`);
  return undefined;
}

function crateName(repo: string): string {
  return `rsfx-eval-${repo.replaceAll(/[^\w-]/g, "-")}`;
}

const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;

/** `json` with every UUID-shaped string and key in lowercase, as `uuid::Uuid` writes them. */
function lowercaseUuids(json: Json): Json {
  const lower = (text: string) => (UUID.test(text) ? text.toLowerCase() : text);
  if (typeof json === "string") return lower(json);
  if (Array.isArray(json)) return json.map(lowercaseUuids);
  if (json === null || typeof json !== "object") return json;
  return Object.fromEntries(
    Object.entries(json).map(([key, value]) => [lower(key), lowercaseUuids(value)]),
  );
}

/** `original` without the null-valued keys that `rust` does not have, at any depth. */
function withoutNullKeysMissingIn(original: Json, rust: Json): Json {
  if (Array.isArray(original) && Array.isArray(rust))
    return original.map((item, index) => withoutNullKeysMissingIn(item, rust[index] ?? null));
  if (
    original === null ||
    typeof original !== "object" ||
    Array.isArray(original) ||
    rust === null ||
    typeof rust !== "object" ||
    Array.isArray(rust)
  )
    return original;
  const out: Record<string, Json> = {};
  for (const [key, value] of Object.entries(original)) {
    if (value === null && !(key in rust)) continue;
    out[key] = withoutNullKeysMissingIn(value, (rust as Record<string, Json>)[key] ?? null);
  }
  return out;
}

/** Serde reading Effect's "NaN"/"Infinity" into an `f64` that `rsfx::schema::number` does not cover. */
const NON_FINITE = /string "(NaN|-?Infinity)", expected f64/;
/** JavaScript's `Date` reaches years ±275760, chrono's `DateTime<Utc>` only ±262143. */
const BEYOND_CHRONO = /Expected a date between the years -262143 and 262142/;
/** Rust reads dates as ISO 8601 only; Effect also takes whatever `new Date(text)` guesses in local time. */
const INFORMAL_DATE = /Expected a valid date string/;

// ---------------------------------------------------------------- one repo

/** `reuse` keeps the modules already loaded for this repo, for when only the Rust side changed. */
export async function evalRepo(target: string, options: { readonly reuse?: boolean } = {}) {
  // A test repo name, or any directory (handy for a small fixture).
  const repoDir = existsSync(target) ? resolve(target) : join(reposDir, target);
  const repo = basename(repoDir);
  if (!existsSync(repoDir))
    throw new Error(`${repoDir} is missing; run \`vp run test-repos\` first`);
  const work = join(outDir, repo);
  const files = discover(repoDir);
  const manifest = join(work, "files.json");
  const reuse =
    options.reuse === true && JSON.stringify(readJson(manifest)) === JSON.stringify(files);
  // Reuse keeps the crate too: unchanged files keep cargo's build, and unused ones are never compiled.
  if (!reuse) rmSync(work, { recursive: true, force: true });
  mkdirSync(join(work, "inspect"), { recursive: true });
  writeFileSync(manifest, JSON.stringify(files));
  childNodePath = linkWorkspace(repoDir, work);
  console.log(
    `${repo}: ${files.length} candidate modules${reuse ? " (reusing loaded modules)" : ""}`,
  );
  const inspected = await pool(
    files,
    Math.min(4, Math.max(2, Math.floor(cpus().length / 2))),
    async (file, index) => {
      const out = join(work, "inspect", `${index}.json`);
      if (reuse && existsSync(out)) return readJson<Inspected>(out)!;
      await runChild([inspectScript, "inspect", file, out], 120_000);
      return readJson<Inspected>(out) ?? { loadError: "timed out or crashed while loading" };
    },
  );

  const loadFailures = new Map<string, Array<string>>();
  const stubbed = new Map<string, number>();
  const results = new Map<number, SchemaResult>();
  const schemaData = new Map<number, InspectedSchema & { file: string }>();
  const moduleExports: Array<{
    readonly name: string;
    readonly ids: Map<string, number>;
    readonly export: ExportJson;
  }> = [];
  let nextId = 0;
  inspected.forEach((module, index) => {
    const file = relative(repoDir, files[index]!).replaceAll("\\", "/");
    if (module.loadError) {
      const key = bucket(module.loadError);
      loadFailures.set(key, [...(loadFailures.get(key) ?? []), file]);
      return;
    }
    for (const name of module.stubbed ?? []) stubbed.set(name, (stubbed.get(name) ?? 0) + 1);
    const ids = new Map<string, number>();
    if (module.moduleExport)
      moduleExports.push({ name: `m${index}`, ids, export: module.moduleExport });
    for (const schema of module.schemas ?? []) {
      const id = nextId++;
      ids.set(schema.name, id);
      const result: SchemaResult = { id, module: file, name: schema.name, stage: "done" };
      results.set(id, result);
      schemaData.set(id, { ...schema, file: files[index]! });
      if (schema.documentError) {
        result.stage = "document";
        fail(result, `document: ${bucket(schema.documentError)}`, schema.documentError);
      } else if (schema.sampleError) {
        result.stage = "sample";
        fail(result, `sample: ${bucket(schema.sampleError)}`, schema.sampleError);
      }
    }
  });
  const loaded = inspected.filter((module) => !module.loadError).length;
  console.log(`${repo}: ${loaded}/${files.length} modules loaded, ${results.size} schemas`);

  // Generate Rust, one module per TS module so its schemas share their types.
  const crate = join(work, "crate");
  mkdirSync(join(crate, "units"), { recursive: true });
  const done = (id: number) => results.get(id)!.stage === "done";
  const moduleUnits = moduleExports.flatMap(({ name, ids, export: exported }): Array<Unit> => {
    const unit: Unit = {
      name,
      ids: exported.names.map((schemaName) => ids.get(schemaName)!),
      export: exported,
    };
    const keep = unit.ids.map((_, index) => index).filter((index) => done(unit.ids[index]!));
    return keep.length === 0 ? [] : [subUnit(unit, name, keep)];
  });
  const covered = new Set(moduleUnits.flatMap((unit) => unit.ids));
  // Schemas whose module could not be documented as a whole stand alone.
  const lone = [...schemaData.keys()]
    .filter((id) => done(id) && !covered.has(id))
    .map((id): Unit => ({ name: `s${id}`, ids: [id], export: schemaData.get(id)!.export! }));
  const units = generateUnits(
    work,
    crate,
    [...moduleUnits, ...lone].map((unit) => ({
      ...unit,
      export: { ...unit.export, names: unit.ids.map((id) => `R${id}`) },
    })),
    results,
  );
  const compiled = new Set(units.flatMap((unit) => unit.ids));
  if (!existsSync(join(crate, "Cargo.lock")))
    writeFileSync(join(crate, "Cargo.lock"), readFileSync(join(root, "Cargo.lock")));
  console.log(`${repo}: compiling ${compiled.size} generated schemas`);
  const built = compiled.size > 0 ? compile(repo, work, crate, units, results) : undefined;
  const binary = built?.binary;
  compiled.clear();
  for (const unit of built?.units ?? []) for (const id of unit.ids) compiled.add(id);

  // Ask the Rust side about every sample and mutation, and for its own document.
  const requests: Array<{ id: number; op: string; json?: string; kind: string; index: number }> =
    [];
  for (const id of binary ? compiled : []) {
    const data = schemaData.get(id)!;
    requests.push({ id, op: "document", kind: "document", index: 0 });
    (data.samples ?? []).forEach((sample, index) =>
      requests.push({ id, op: "roundtrip", json: JSON.stringify(sample), kind: "sample", index }),
    );
    (data.mutations ?? []).forEach((mutation, index) =>
      requests.push({
        id,
        op: "roundtrip",
        json: JSON.stringify(mutation.json),
        kind: "mutation",
        index,
      }),
    );
  }
  const responses: Array<{ ok?: string; error?: string }> = [];
  if (binary && requests.length > 0) {
    const input = join(work, "requests.jsonl");
    writeFileSync(
      input,
      requests.map(({ id, op, json }) => JSON.stringify({ id, op, json })).join("\n") + "\n",
    );
    const output = execFileSync(binary, {
      input: readFileSync(input),
      maxBuffer: 1 << 30,
      encoding: "utf8",
    });
    for (const line of output.split("\n")) if (line.trim()) responses.push(JSON.parse(line));
  }

  const judgeCases = new Map<
    string,
    Array<{ id: number; name: string; original: Json; rust: Json }>
  >();
  requests.forEach((request, index) => {
    const response = responses[index];
    const result = results.get(request.id)!;
    const data = schemaData.get(request.id)!;
    if (!response) {
      result.stage = "run";
      fail(result, "run: the Rust runner stopped", "no response");
      return;
    }
    if (request.kind === "document") {
      if (response.error)
        return fail(result, `rust-document: ${bucket(response.error)}`, response.error);
      result.document = checkDocument(
        data.export!,
        JSON.parse(response.ok!) as ExportJson,
        data.samples ?? [],
      );
      return;
    }
    if (request.kind === "sample") {
      const round = (result.roundTrip ??= {
        identical: 0,
        equivalent: 0,
        failed: 0,
        loneSurrogate: 0,
        nonFinite: 0,
        beyondChrono: 0,
        undefinedDropped: 0,
        total: 0,
      });
      round.total++;
      const original = data.samples![request.index]!;
      if (hasLoneSurrogate(original)) {
        round.loneSurrogate++;
        return;
      }
      if (response.error && NON_FINITE.test(response.error)) {
        round.nonFinite++;
        return;
      }
      if (response.error && BEYOND_CHRONO.test(response.error)) {
        round.beyondChrono++;
        return;
      }
      if (response.error) {
        round.failed++;
        return fail(
          result,
          `rust-rejects-effect-value: ${bucket(response.error)}`,
          `${response.error}\n  value: ${JSON.stringify(original).slice(0, 300)}`,
        );
      }
      const rust = JSON.parse(response.ok!) as Json;
      if (deepEqual(rust, original)) round.identical++;
      else if (deepEqual(rust, withoutNullKeysMissingIn(original, rust))) {
        // Effect sent an optional key as undefined (JSON null); Rust's Option<T> drops it.
        round.undefinedDropped++;
        fail(
          result,
          "optional key: undefined comes back missing",
          `effect: ${JSON.stringify(original).slice(0, 200)}
  rust:   ${JSON.stringify(rust).slice(0, 200)}`,
        );
      } else if (deepEqual(lowercaseUuids(rust), lowercaseUuids(original))) {
        // A known gap: `uuid::Uuid` writes the UUID Effect sent in uppercase in lowercase.
        round.equivalent++;
      } else {
        const cases = judgeCases.get(data.file) ?? [];
        cases.push({ id: request.id, name: data.name, original, rust });
        judgeCases.set(data.file, cases);
      }
      return;
    }
    const mutation = data.mutations![request.index]!;
    const invalid = (result.invalid ??= {
      agree: 0,
      rustLenient: 0,
      rustStrict: 0,
      nonFinite: 0,
      informalDate: 0,
      beyondChrono: 0,
      total: 0,
    });
    if (hasLoneSurrogate(mutation.json)) return;
    invalid.total++;
    const rustAccepts = response.ok !== undefined;
    if (!rustAccepts && mutation.effect && NON_FINITE.test(response.error ?? "")) {
      invalid.total--;
      invalid.nonFinite++;
      return;
    }
    if (!rustAccepts && mutation.effect && INFORMAL_DATE.test(response.error ?? "")) {
      invalid.total--;
      invalid.informalDate++;
      return;
    }
    if (!rustAccepts && mutation.effect && BEYOND_CHRONO.test(response.error ?? "")) {
      invalid.total--;
      invalid.beyondChrono++;
      return;
    }
    if (rustAccepts === mutation.effect) invalid.agree++;
    else if (rustAccepts) {
      invalid.rustLenient++;
      fail(result, "rust-accepts-what-effect-rejects", JSON.stringify(mutation.json).slice(0, 300));
    } else {
      invalid.rustStrict++;
      fail(
        result,
        `rust-rejects-what-effect-accepts: ${bucket(response.error ?? "")}`,
        `${response.error}\n  value: ${JSON.stringify(mutation.json).slice(0, 300)}`,
      );
    }
  });

  // Rust wrote different JSON: Effect decides whether it still means the same value.
  await pool([...judgeCases], 4, async ([file, cases], index) => {
    const input = join(work, `judge-${index}.json`);
    const output = join(work, `judge-${index}.out.json`);
    writeFileSync(input, JSON.stringify(cases));
    await runChild([inspectScript, "judge", file, input, output], 120_000);
    const verdicts = readJson<Array<{ verdict: string }>>(output);
    cases.forEach((entry, caseIndex) => {
      const result = results.get(entry.id)!;
      const verdict = Array.isArray(verdicts)
        ? (verdicts[caseIndex]?.verdict ?? "no-verdict")
        : "judge-failed";
      if (verdict === "equivalent") result.roundTrip!.equivalent++;
      else {
        result.roundTrip!.failed++;
        fail(
          result,
          `round-trip: ${verdict}`,
          `effect: ${JSON.stringify(entry.original).slice(0, 200)}\n  rust:   ${JSON.stringify(entry.rust).slice(0, 200)}`,
        );
      }
    });
  });

  return {
    repo,
    files: files.length,
    loaded,
    loadFailures,
    stubbed,
    results: [...results.values()],
  };
}

// ---------------------------------------------------------------- report

export type RepoReport = Awaited<ReturnType<typeof evalRepo>>;

export function score(report: RepoReport) {
  const all = report.results;
  const generated = all.filter(
    (result) => !["document", "sample", "generate"].includes(result.stage),
  );
  const compiled = generated.filter((result) => result.stage !== "compile");
  const ran = compiled.filter((result) => result.roundTrip);
  const roundTrippedLoose = ran.filter((result) => result.roundTrip!.failed === 0);
  const roundTripped = roundTrippedLoose.filter(
    (result) => result.roundTrip!.undefinedDropped === 0,
  );
  const strictRoundTripped = roundTripped.filter((result) => result.roundTrip!.equivalent === 0);
  const withInvalid = ran.filter((result) => result.invalid && result.invalid.total > 0);
  const invalidAgree = withInvalid.filter(
    (result) => result.invalid!.agree === result.invalid!.total,
  );
  const documents = compiled.filter((result) => result.document);
  return {
    modules: `${report.loaded}/${report.files}`,
    schemas: all.length,
    documented: all.filter((result) => result.stage !== "document").length,
    generated: generated.length,
    compiled: compiled.length,
    roundTripped: roundTripped.length,
    roundTrippedLoose: roundTrippedLoose.length,
    roundTrippedIdentical: strictRoundTripped.length,
    invalidAgree: `${invalidAgree.length}/${withInvalid.length}`,
    documentReadByEffect: documents.filter((result) => result.document!.effectReads).length,
    documentEquivalent: documents.filter((result) => result.document!.equivalent).length,
    documentAcceptsSamples: documents.filter((result) => result.document!.acceptsSamples).length,
    typescriptFromRust: documents.filter((result) => result.document!.typescript).length,
    samples: ran.reduce((sum, result) => sum + result.roundTrip!.total, 0),
    loneSurrogateSamples: ran.reduce((sum, result) => sum + result.roundTrip!.loneSurrogate, 0),
    nonFiniteSamples: ran.reduce((sum, result) => sum + result.roundTrip!.nonFinite, 0),
    beyondChronoSamples: ran.reduce((sum, result) => sum + result.roundTrip!.beyondChrono, 0),
    informalDates: ran.reduce((sum, result) => sum + (result.invalid?.informalDate ?? 0), 0),
    beyondChronoMutations: ran.reduce(
      (sum, result) => sum + (result.invalid?.beyondChrono ?? 0),
      0,
    ),
  };
}

function render(reports: ReadonlyArray<RepoReport>): string {
  const lines = [
    "# rsfx eval",
    "",
    `Effect ${readJson<{ version: string }>(join(import.meta.dirname, "..", "node_modules", "effect", "package.json"))?.version}. Generated ${new Date().toISOString()}.`,
    "",
  ];
  lines.push(
    "| repo | modules loaded | schemas | documented | Rust generated | compiled | round-tripped (all samples) | of which byte-identical | + if undefined optional keys may come back missing | invalid values agree | Rust doc read by Effect | Rust doc equivalent | Rust doc accepts samples | TS from Rust doc |",
  );
  lines.push("|---|---|---|---|---|---|---|---|---|---|---|---|---|---|");
  for (const report of reports) {
    const s = score(report);
    lines.push(
      `| ${report.repo} | ${s.modules} | ${s.schemas} | ${s.documented} | ${s.generated} | ${s.compiled} | ${s.roundTripped} | ${s.roundTrippedIdentical} | ${s.roundTrippedLoose} | ${s.invalidAgree} | ${s.documentReadByEffect} | ${s.documentEquivalent} | ${s.documentAcceptsSamples} | ${s.typescriptFromRust} |`,
    );
  }
  lines.push(
    "",
    'Samples skipped as known gaps: lone UTF-16 surrogates (no Rust `String` holds them), "NaN"/"Infinity" where `rsfx::schema::number` does not reach (tuples mixing numbers with other types, `optional(NullOr(Number))`), and dates past the years -262143 to 262142 that chrono holds:',
    "",
  );
  for (const report of reports)
    lines.push(
      `- ${report.repo}: ${score(report).loneSurrogateSamples} lone-surrogate, ${score(report).nonFiniteSamples} non-finite and ${score(report).beyondChronoSamples} beyond-chrono of ${score(report).samples} samples`,
    );
  lines.push(
    "",
    "Mutated values skipped as known gaps: non-ISO date strings, which Effect reads with `new Date(text)` in the local time zone and Rust rejects, and dates past the years chrono holds:",
    "",
  );
  for (const report of reports)
    lines.push(
      `- ${report.repo}: ${score(report).informalDates} informal and ${score(report).beyondChronoMutations} beyond-chrono`,
    );
  for (const report of reports) {
    lines.push("", `## ${report.repo}`, "");
    const categories = new Map<string, Array<SchemaResult>>();
    for (const result of report.results) {
      if (!result.failure) continue;
      categories.set(result.failure.category, [
        ...(categories.get(result.failure.category) ?? []),
        result,
      ]);
    }
    lines.push("### Schema failures (first failure per schema)", "");
    for (const [category, results] of [...categories].sort((a, b) => b[1].length - a[1].length)) {
      lines.push(`- **${results.length}** ${category}`);
      const example = results[0]!;
      lines.push(
        `  - e.g. \`${example.module}\` ${example.name}: ${example.failure!.detail.replaceAll("\n", " ").slice(0, 300)}`,
      );
    }
    const documentDifferences = new Map<string, Array<SchemaResult>>();
    for (const result of report.results) {
      if (!result.document?.difference) continue;
      const key = documentCategory(result.document.difference);
      documentDifferences.set(key, [...(documentDifferences.get(key) ?? []), result]);
    }
    lines.push(
      "",
      "### Document round trip differences (TS document vs the generated Rust type's document)",
      "",
    );
    for (const [key, results] of [...documentDifferences].sort(
      (a, b) => b[1].length - a[1].length,
    )) {
      lines.push(
        `- **${results.length}** at \`${key}\`, e.g. ${results[0]!.name}: ${results[0]!.document!.difference}`,
      );
    }
    lines.push("", "### Modules that did not load", "");
    for (const [key, modules] of [...report.loadFailures].sort(
      (a, b) => b[1].length - a[1].length,
    )) {
      lines.push(`- **${modules.length}** ${key} (e.g. \`${modules[0]}\`)`);
    }
    lines.push(
      "",
      "### Packages stubbed while loading (not installed; imports replaced by inert values)",
      "",
    );
    lines.push(
      [...report.stubbed]
        .sort((a, b) => b[1] - a[1])
        .slice(0, 30)
        .map(([name, count]) => `\`${name}\` (${count})`)
        .join(", ") || "none",
    );
  }
  return lines.join("\n") + "\n";
}

if (import.meta.main) {
  const args = process.argv.slice(2);
  const reuse = args.includes("--reuse");
  const requested = args.filter((arg) => arg !== "--reuse");
  const repos = requested.length > 0 ? requested : ALL_REPOS;
  mkdirSync(outDir, { recursive: true });
  const reports = [];
  for (const repo of repos) reports.push(await evalRepo(repo, { reuse }));
  const markdown = render(reports);
  writeFileSync(join(outDir, "report.md"), markdown);
  writeFileSync(
    join(outDir, "report.json"),
    JSON.stringify(
      reports.map((report) => ({
        ...report,
        loadFailures: [...report.loadFailures],
        stubbed: [...report.stubbed],
        score: score(report),
      })),
      null,
      1,
    ),
  );
  console.log(markdown.split("\n").slice(0, 12).join("\n"));
  console.log(`\nFull report: ${join(outDir, "report.md")}`);
}
