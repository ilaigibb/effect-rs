// TypeScript imports a Rust crate as it imports any package: `import { IconConfig } from
// "@modrinth/content-management"`. `rsfx-codegen rust` finds the crates a project imports, builds
// for each a small program that prints the schema of every type the crate exports with
// `#[derive(Schema)]`, and writes each crate as a package under `.rsfx/`, linked into
// `node_modules`. tsc, Vite, Node and bundlers then resolve it as they resolve any package.

import { spawn, spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import {
  existsSync,
  lstatSync,
  mkdirSync,
  readdirSync,
  readFileSync,
  readlinkSync,
  realpathSync,
  renameSync,
  rmSync,
  statSync,
  symlinkSync,
  utimesSync,
  watch as watchFiles,
  writeFileSync,
} from "node:fs";
import { homedir } from "node:os";
import { dirname, isAbsolute, join, relative, resolve, sep } from "node:path";
import { identifier, toTypeScript, type ExportJson } from "./document.ts";

/** A crate TypeScript can import: a workspace member that depends on `rs-effx`. */
interface Crate {
  readonly name: string;
  /** The package name TypeScript imports it by. */
  readonly packageName: string;
  readonly manifest: string;
  readonly root: string;
  /** The features the workspace builds it with. */
  readonly features: ReadonlyArray<string>;
  /** The folders of the crate and the local crates it depends on, whose sources make its schemas. */
  readonly sources: ReadonlyArray<string>;
  readonly rsfx: Source;
}

/** Where a dependency comes from, as cargo's metadata says. */
type Source =
  | { readonly path: string }
  | { readonly git: string; readonly rev: string }
  | { readonly version: string };

interface Workspace {
  readonly root: string;
  readonly target: string;
  readonly crates: ReadonlyArray<Crate>;
}

/**
 * What the crate's program prints: its schemas, the names each public module exports, and the
 * module files its scan read.
 */
interface Printed {
  readonly export: ExportJson;
  readonly modules: Record<string, Record<string, string>>;
  readonly files: ReadonlyArray<string>;
}

/**
 * The package name of a crate: `modrinth-content-management` is `@modrinth/content-management`, a
 * name without a `-` is itself.
 */
export function packageName(crate: string): string {
  const dash = crate.indexOf("-");
  return dash === -1 ? crate : `@${crate.slice(0, dash)}/${crate.slice(dash + 1)}`;
}

/**
 * Writes a package for every crate `project`'s sources import, building each crate's program
 * only when its Rust sources changed. Returns the package names written.
 */
export async function generate(directory: string): Promise<ReadonlyArray<string>> {
  const project = resolve(directory);
  const workspace = cargoWorkspace(project);
  const imported = importedCrates(project, workspace.crates);
  for (const crate of imported) await writePackage(project, workspace, crate);
  return imported.map((crate) => crate.packageName);
}

/**
 * `generate`, then again whenever a source of the project or of an imported crate changes. A
 * failure is logged and the watch goes on. Runs until the process ends.
 */
export async function watch(directory: string, log: (line: string) => void): Promise<void> {
  const project = resolve(directory);
  let manifests: string | undefined;
  let queue: Promise<void> = Promise.resolve();
  let timer: ReturnType<typeof setTimeout> | undefined;
  let folders = new Set<string>();
  let watchers: Array<ReturnType<typeof watchFiles>> = [];
  const later = () => {
    clearTimeout(timer);
    timer = setTimeout(run, 100);
  };
  const run = () => {
    queue = queue.then(async () => {
      try {
        const workspace = cargoWorkspace(project);
        manifests = workspace.root;
        const crates = importedCrates(project, workspace.crates);
        folders = new Set(
          crates.flatMap((crate) => [
            ...crate.sources,
            ...outsideFiles(workspace, crate).map((file) => dirname(file)),
          ]),
        );
        for (const crate of crates) await writePackage(project, workspace, crate);
        log(`rsfx: ${crates.length === 0 ? "no crates imported" : names(crates)}`);
      } catch (error) {
        log(`rsfx: ${error instanceof Error ? error.message : String(error)}`);
      }
      for (const watcher of watchers) watcher.close();
      const rust = (file: string | null) =>
        file !== null && /\.rs$|Cargo\.(toml|lock)$/.test(file) && !skipped(file);
      const folder = (
        path: string,
        recursive: boolean,
        wanted: (file: string | null) => boolean,
      ) => {
        try {
          return [watchFiles(path, { recursive }, (_, file) => wanted(file) && later())];
        } catch (error) {
          log(`rsfx: cannot watch ${path}: ${error instanceof Error ? error.message : error}`);
          return [];
        }
      };
      watchers = [
        ...folder(project, true, (file) => file !== null && isSource(file) && !skipped(file)),
        ...(manifests === undefined ? [] : folder(manifests, false, rust)),
        ...[...folders].flatMap((path) => folder(path, true, rust)),
      ];
    });
  };
  run();
  await new Promise<never>(() => {});
}

function names(crates: ReadonlyArray<Crate>): string {
  return crates.map((crate) => crate.packageName).join(", ");
}

/**
 * The workspace's crates. Resolving them makes cargo download every dependency, so the answer is
 * kept until a manifest or the lockfile changes, and shared as programs' output is.
 */
function cargoWorkspace(project: string): Workspace {
  const members = cargo(["metadata", "--no-deps", "--format-version", "1"], project) as Metadata;
  const root = members.workspace_root;
  const inside = members.packages.map((pkg) => pkg.manifest_path);
  const hashOf = (files: ReadonlyArray<string>) => {
    const hash = createHash("sha256").update(GENERATOR_VERSION);
    for (const file of files) hash.update(`${relative(root, file)}\0${read(file) ?? ""}\0`);
    return hash.digest("hex");
  };
  const roots = ["Cargo.lock", "Cargo.toml", ".cargo/config.toml"].map((file) => join(root, file));
  // Cargo finds a library by its file, so a crate can gain one with no manifest edited.
  const libraries = members.packages.flatMap((pkg) => library(pkg)?.src_path ?? []);
  const entry = () => {
    const names = libraries.map((file) => relative(root, file));
    const hash = createHash("sha256").update(hashOf([...roots, ...inside]) + JSON.stringify(names));
    return join(sharedFolder(), `workspace-${hash.digest("hex")}.json`);
  };
  const shared = entry();
  const known = readShared<Resolved>(shared);
  if (known !== undefined) {
    const outside = known.outside.map((file) => resolve(root, file));
    if (hashOf(outside) === known.outsideHash) {
      const crates = known.crates.map((crate) => moveCrate(crate, (path) => resolve(root, path)));
      return { root, target: members.target_directory, crates };
    }
  }
  const started = Date.now();
  const metadata = cargo(["metadata", "--format-version", "1"], project) as Metadata;
  const crates = resolveCrates(metadata);
  const outside = metadata.packages
    .filter((pkg) => pkg.source === null && !inside.includes(pkg.manifest_path))
    .map((pkg) => pkg.manifest_path);
  // A file edited while cargo ran, or a lockfile it wrote, may not be what this answer came from.
  const edited = outside.some((file) => statSync(file).mtimeMs >= started);
  if (entry() === shared && !edited) {
    writeShared(shared, {
      outside: outside.map((file) => relative(root, file)),
      outsideHash: hashOf(outside),
      crates: crates.map((crate) => moveCrate(crate, (path) => relative(root, path))),
    } satisfies Resolved);
  }
  return { root, target: metadata.target_directory, crates };
}

/** What checkouts share of a workspace, its paths relative to the workspace. */
interface Resolved {
  /** The manifests of local crates that are not members, which the entry's name leaves out. */
  readonly outside: ReadonlyArray<string>;
  readonly outsideHash: string;
  readonly crates: ReadonlyArray<Crate>;
}

function moveCrate(crate: Crate, move: (path: string) => string): Crate {
  return {
    ...crate,
    manifest: move(crate.manifest),
    root: move(crate.root),
    sources: crate.sources.map(move),
    rsfx: "path" in crate.rsfx ? { path: move(crate.rsfx.path) } : crate.rsfx,
  };
}

function resolveCrates(metadata: Metadata): Array<Crate> {
  const byId = new Map(metadata.packages.map((pkg) => [pkg.id, pkg]));
  const deps = new Map(metadata.resolve.nodes.map((node) => [node.id, node.deps]));
  const features = new Map(metadata.resolve.nodes.map((node) => [node.id, node.features]));
  return metadata.workspace_members.flatMap((id): Array<Crate> => {
    const pkg = byId.get(id)!;
    const rsfx = deps.get(id)?.find((dep) => byId.get(dep.pkg)?.name === "rs-effx");
    const lib = library(pkg);
    if (rsfx === undefined || lib === undefined) return [];
    return [
      {
        name: pkg.name,
        packageName: packageName(pkg.name),
        manifest: pkg.manifest_path,
        root: lib.src_path,
        features: features.get(id) ?? [],
        sources: localClosure(id, byId, deps),
        rsfx: source(byId.get(rsfx.pkg)!),
      },
    ];
  });
}

/** The target Rust code links to: a `lib`, or one built as `rlib` or `dylib` too. */
function library(pkg: Package) {
  return pkg.targets.find((target) =>
    target.kind.some((kind) => kind === "lib" || kind === "rlib" || kind === "dylib"),
  );
}

/**
 * The folders of `id` and of every crate it depends on that has no registry or git source, and
 * of each one's library root where it sits outside its folder.
 */
function localClosure(
  id: string,
  byId: Map<string, Package>,
  deps: Map<string, ReadonlyArray<{ readonly pkg: string }>>,
): Array<string> {
  const seen = new Set([id]);
  const queue = [id];
  for (let next = queue.pop(); next !== undefined; next = queue.pop()) {
    for (const dep of deps.get(next) ?? []) {
      if (byId.get(dep.pkg)?.source === null && !seen.has(dep.pkg)) {
        seen.add(dep.pkg);
        queue.push(dep.pkg);
      }
    }
  }
  const folders = [...seen].flatMap((id) => {
    const pkg = byId.get(id)!;
    const folder = dirname(pkg.manifest_path);
    const root = library(pkg)?.src_path;
    return root === undefined || isInside(root, folder) ? [folder] : [folder, dirname(root)];
  });
  return [...new Set(folders)].sort();
}

function source(pkg: Package): Source {
  if (pkg.source === null) return { path: dirname(pkg.manifest_path) };
  const git = /^git\+([^?#]+)(?:\?[^#]*)?#(.+)$/.exec(pkg.source);
  if (git) return { git: git[1]!, rev: git[2]! };
  return { version: `=${pkg.version}` };
}

/** The crates the project's sources import, by `from`, `import` or `require`. */
function importedCrates(project: string, crates: ReadonlyArray<Crate>): Array<Crate> {
  const texts = sourceFiles(project).map((file) => readFileSync(file, "utf8"));
  return crates.filter((crate) => {
    const specifier = new RegExp(
      String.raw`(?:\bfrom|\bimport|\brequire)\s*\(?\s*["']${escape(crate.packageName)}(?:/[^"']*)?["']`,
    );
    return texts.some((text) => specifier.test(text));
  });
}

const SOURCE = /\.(?:[cm]?[jt]sx?|vue|svelte|astro)$/;

function isSource(file: string): boolean {
  return SOURCE.test(file);
}

/** Folders no project source lives in: installs, builds, and dot-folders such as `.rsfx`. */
function skipped(file: string): boolean {
  return file
    .split(/[\\/]/)
    .some(
      (part) =>
        part === "node_modules" || part === "target" || part === "dist" || part.startsWith("."),
    );
}

function sourceFiles(directory: string): Array<string> {
  return readdirSync(directory, { withFileTypes: true }).flatMap((entry) => {
    const path = join(directory, entry.name);
    if (skipped(entry.name)) return [];
    if (entry.isDirectory()) return sourceFiles(path);
    return isSource(entry.name) ? [path] : [];
  });
}

/**
 * Builds and runs the crate's program unless its sources are unchanged, here or in another
 * checkout on this machine, then writes its package.
 */
async function writePackage(project: string, workspace: Workspace, crate: Crate): Promise<void> {
  const cache = join(workspace.target, "rsfx-typescript", crate.name);
  const build = buildCrate(crate.rsfx);
  const outside = outsideFiles(workspace, crate);
  const hash = sourceHash(workspace, crate, build.folders, outside);
  const printedFile = join(cache, "printed.json");
  const stamp = join(cache, "hash");
  const shared = join(sharedFolder(), `${hash}.json`);
  const move = (from: Printed, path: (file: string) => string): Printed => ({
    ...from,
    files: from.files.map(path),
  });
  let printed: Printed;
  if (existsSync(printedFile) && read(stamp) === hash) {
    printed = JSON.parse(readFileSync(printedFile, "utf8")) as Printed;
  } else {
    const known = readShared<Printed>(shared);
    printed =
      known === undefined
        ? await runProgram(workspace, crate, build.source, cache)
        : move(known, (file) => resolve(workspace.root, file));
    writeIfChanged(printedFile, JSON.stringify(printed));
    // A module file that moved outside the hashed folders was not hashed: build again next time.
    const same = JSON.stringify(outsideFiles(workspace, crate)) === JSON.stringify(outside);
    if (same) writeIfChanged(stamp, hash);
    else rmSync(stamp, { force: true });
  }
  // A module outside the crate's folders is hashed by its absolute path, so no other checkout
  // reads output that has one.
  const inside = printed.files.every((file) => crate.sources.some((dir) => isInside(file, dir)));
  if (inside && !existsSync(shared)) {
    writeShared(
      shared,
      move(printed, (file) => relative(workspace.root, file)),
    );
  }
  const folder = join(project, ".rsfx", ...crate.packageName.split("/"));
  for (const [file, content] of packageFiles(crate, printed)) {
    writeIfChanged(join(folder, file), content);
  }
  writeIfChanged(join(project, ".rsfx", ".gitignore"), "*\n");
  link(join(project, "node_modules", ...crate.packageName.split("/")), folder, crate);
}

/** The files of the crate's package: its schemas, and a module per public Rust module. */
function packageFiles(crate: Crate, printed: Printed): Map<string, string> {
  const header = `// Generated by rsfx from the Rust crate \`${crate.name}\`. Do not edit: \`rsfx-codegen rust\` writes it.\n`;
  const files = new Map<string, string>();
  const exports: Record<string, string> = { ".": "./index.ts" };
  files.set("index.ts", header + moduleSource(root(crate, printed.modules)));
  // Under `modules/`, so a Rust module named `index` or `schemas` keeps a file of its own.
  for (const [path, names] of Object.entries(printed.modules)) {
    if (path === "") continue;
    exports[`./${path}`] = `./modules/${path}.ts`;
    files.set(`modules/${path}.ts`, header + moduleSource(new Map(Object.entries(names))));
  }
  if (printed.export.names.length > 0) {
    files.set("schemas.ts", toTypeScript(printed.export, crate.name));
  }
  const pkg = {
    name: crate.packageName,
    private: true,
    type: "module",
    exports,
    imports: { "#schemas": "./schemas.ts" },
  };
  files.set("package.json", `${JSON.stringify(pkg, null, 2)}\n`);
  return files;
}

/**
 * The package root exports every type: the crate root's names, then each module's, except a name
 * two types share, which only their modules export.
 */
function root(crate: Crate, modules: Printed["modules"]): Map<string, string> {
  const top = new Map(Object.entries(modules[""] ?? {}));
  const names = new Map(top);
  const shared = new Map<string, string>();
  for (const [path, entries] of Object.entries(modules)) {
    for (const [name, key] of Object.entries(entries)) {
      if (top.has(name)) continue;
      if (!names.has(name)) names.set(name, key);
      else if (names.get(name) !== key) shared.set(name, path);
    }
  }
  for (const [name, path] of shared) {
    names.delete(name);
    console.error(
      `rsfx: \`${name}\` is more than one type in the crate \`${crate.name}\`, so "${crate.packageName}" leaves it out. Fix: import it from its module, such as "${crate.packageName}/${path}"`,
    );
  }
  return names;
}

function moduleSource(names: ReadonlyMap<string, string>): string {
  const entries = [...names].sort(([a], [b]) => a.localeCompare(b));
  if (entries.length === 0) return "export default {};\n";
  const bindings = entries.map(([name, key]) =>
    identifier(key) === name ? name : `${identifier(key)} as ${name}`,
  );
  const list = entries.map(([name]) => name).join(", ");
  return `import { ${bindings.join(", ")} } from "#schemas";\n\nexport { ${list} };\n\nexport default { ${list} };\n`;
}

/** Links `node_modules/<package>` to the generated folder, refusing to replace a real package. */
function link(path: string, target: string, crate: Crate): void {
  const stat = lstatSafe(path);
  // A link into some `.rsfx` folder is one of ours, perhaps from a checkout since moved.
  const ours = (link: string) => link.split(/[\\/]/).includes(".rsfx");
  if (stat?.isSymbolicLink() && ours(resolve(dirname(path), readlinkSync(path)))) {
    if (realpathSafe(path) === realpathSafe(target)) return;
    rmSync(path);
  } else if (stat !== undefined) {
    throw new Error(
      `${path} is already a package, so the crate \`${crate.name}\` cannot be "${crate.packageName}". Fix: rename the crate or remove that package`,
    );
  }
  mkdirSync(dirname(path), { recursive: true });
  symlinkSync(target, path, "junction");
}

/**
 * The folder checkouts on this machine share what cargo made in, by the hash of what it came from,
 * with paths relative to the workspace. Each entry is a few KB and goes after 30 days unused.
 */
function sharedFolder(): string {
  const home = homedir();
  if (process.platform === "win32") {
    return join(process.env.LOCALAPPDATA ?? join(home, "AppData", "Local"), "rsfx", "printed");
  }
  if (process.platform === "darwin") return join(home, "Library", "Caches", "rsfx", "printed");
  return join(process.env.XDG_CACHE_HOME ?? join(home, ".cache"), "rsfx", "printed");
}

const UNUSED_MS = 30 * 24 * 60 * 60 * 1000;

function readShared<A>(file: string): A | undefined {
  try {
    const entry = JSON.parse(readFileSync(file, "utf8")) as A;
    const now = new Date();
    utimesSync(file, now, now);
    return entry;
  } catch {
    return undefined;
  }
}

/** Shares `entry`, and drops entries long unused. */
function writeShared(file: string, entry: unknown): void {
  try {
    mkdirSync(dirname(file), { recursive: true });
    // Renamed into place, so a checkout reading at the same time never sees half a file.
    const partial = `${file}.${process.pid}.partial`;
    writeFileSync(partial, JSON.stringify(entry));
    renameSync(partial, file);
    const folder = dirname(file);
    for (const name of readdirSync(folder)) {
      const path = join(folder, name);
      if (Date.now() - statSync(path).mtimeMs > UNUSED_MS) rmSync(path, { force: true });
    }
  } catch {
    // The cache only saves time: a checkout that cannot share builds its own.
  }
}

/** Builds and runs the crate's program, in a target folder of its own beside cargo's. */
async function runProgram(
  workspace: Workspace,
  crate: Crate,
  build: Source,
  cache: string,
): Promise<Printed> {
  const files: Record<string, string> = {
    "Cargo.toml": `# Generated by rsfx-codegen: prints the schemas of \`${crate.name}\` for TypeScript.
[package]
name = "rsfx-typescript-${crate.name}"
version = "0.0.0"
edition = "2024"
publish = false

[workspace]

[dependencies]
krate = { package = ${toml(crate.name)}, path = ${toml(dirname(crate.manifest))}, default-features = false, features = ${JSON.stringify(crate.features)} }
rs-effx = { ${dependency(crate.rsfx)}, default-features = false }

[build-dependencies]
rsfx-build = { ${dependency(build)}, features = ["typescript"] }
`,
    "build.rs": `fn main() {\n    rsfx_build::typescript::generator_script(${toml(crate.root)}, "krate", &${JSON.stringify(crate.features)});\n}\n`,
    "src/main.rs": `include!(concat!(env!("OUT_DIR"), "/main.rs"));\n`,
  };
  for (const [file, content] of Object.entries(files)) writeIfChanged(join(cache, file), content);
  const lock = join(workspace.root, "Cargo.lock");
  if (existsSync(lock)) writeFileSync(join(cache, "Cargo.lock"), readFileSync(lock));
  const target = join(workspace.target, "rsfx-typescript", "target");
  const stdout = await new Promise<string>((done, fail) => {
    const child = spawn(
      "cargo",
      ["run", "--quiet", "--manifest-path", join(cache, "Cargo.toml"), "--target-dir", target],
      {
        stdio: ["ignore", "pipe", "inherit"],
        // The program is small and built rarely, so debug info and incremental state only cost.
        env: { ...process.env, CARGO_PROFILE_DEV_DEBUG: "0", CARGO_INCREMENTAL: "0" },
      },
    );
    let out = "";
    child.stdout.setEncoding("utf8").on("data", (chunk: string) => (out += chunk));
    child.on("error", fail);
    child.on("close", (code) =>
      code === 0
        ? done(out)
        : fail(
            new Error(
              `cannot build the schemas of the crate \`${crate.name}\`; cargo said why above`,
            ),
          ),
    );
  });
  const [exportLine, modulesLine, filesLine] = stdout.trim().split(/\r?\n/);
  return {
    export: JSON.parse(exportLine!) as ExportJson,
    modules: JSON.parse(modulesLine!) as Printed["modules"],
    files: JSON.parse(filesLine!) as Printed["files"],
  };
}

/**
 * `rsfx-build` from wherever `rsfx` comes: the same git commit, version, or checkout. From a
 * checkout, also the folders of it and the local crates it depends on, since its scan makes the
 * program's output.
 */
function buildCrate(rsfx: Source): { source: Source; folders: ReadonlyArray<string> } {
  if (!("path" in rsfx)) return { source: rsfx, folders: [] };
  const metadata = cargo(
    [
      "metadata",
      "--no-deps",
      "--format-version",
      "1",
      "--manifest-path",
      join(rsfx.path, "Cargo.toml"),
    ],
    rsfx.path,
  ) as Metadata;
  const build = metadata.packages.find((pkg) => pkg.name === "rsfx-build");
  if (build === undefined) throw new Error(`no rsfx-build in the workspace of ${rsfx.path}`);
  const byFolder = new Map(metadata.packages.map((pkg) => [dirname(pkg.manifest_path), pkg]));
  const folders = new Set([dirname(build.manifest_path)]);
  for (const folder of folders) {
    for (const dep of byFolder.get(folder)?.dependencies ?? []) {
      if (dep.path !== undefined) folders.add(resolve(dep.path));
    }
  }
  return { source: { path: dirname(build.manifest_path) }, folders: [...folders] };
}

function dependency(source: Source): string {
  if ("path" in source) return `path = ${toml(source.path)}`;
  if ("git" in source) return `git = ${toml(source.git)}, rev = ${toml(source.rev)}`;
  return `version = ${toml(source.version)}`;
}

function toml(text: string): string {
  return JSON.stringify(text.split(sep).join("/"));
}

/**
 * The module files the crate's last scan read outside its folders, through `#[path]`. A new one
 * appears only when a file already hashed changes to name it.
 */
function outsideFiles(workspace: Workspace, crate: Crate): Array<string> {
  const printed = read(join(workspace.target, "rsfx-typescript", crate.name, "printed.json"));
  if (printed === undefined) return [];
  const { files = [] } = JSON.parse(printed) as Partial<Printed>;
  return files
    .filter((file) => !crate.sources.some((folder) => isInside(file, folder)))
    .sort();
}

/**
 * A hash of every file the crate's schemas come from, and of this generator. It names files
 * relative to the workspace, so checkouts of the same sources share it.
 */
function sourceHash(
  workspace: Workspace,
  crate: Crate,
  build: ReadonlyArray<string>,
  outside: ReadonlyArray<string>,
): string {
  const hash = createHash("sha256");
  hash.update(GENERATOR_VERSION);
  hash.update(JSON.stringify(crate.features));
  for (const folder of [...new Set([...crate.sources, ...build])].sort()) {
    for (const file of rustFiles(folder)) {
      hash.update(relative(workspace.root, file));
      hash.update(readFileSync(file));
    }
  }
  for (const file of outside) {
    hash.update(file);
    hash.update(read(file) ?? "");
  }
  const lock = join(workspace.root, "Cargo.lock");
  if (existsSync(lock)) hash.update(readFileSync(lock));
  return hash.digest("hex");
}

/** Changes whenever the program, the package it writes, or what is saved of a workspace does. */
const GENERATOR_VERSION = "3";

function rustFiles(directory: string): Array<string> {
  return readdirSync(directory, { withFileTypes: true })
    .sort((a, b) => a.name.localeCompare(b.name))
    .flatMap((entry) => {
      const path = join(directory, entry.name);
      if (skipped(entry.name)) return [];
      if (entry.isDirectory()) return rustFiles(path);
      return /\.rs$|^Cargo\.toml$/.test(entry.name) ? [path] : [];
    });
}

function cargo(args: ReadonlyArray<string>, cwd: string): unknown {
  const result = spawnSync("cargo", args, { cwd, encoding: "utf8", maxBuffer: 1 << 28 });
  if (result.error) throw new Error(`cannot run cargo: ${result.error.message}`);
  if (result.status !== 0) throw new Error(`cargo ${args[0]} failed in ${cwd}:\n${result.stderr}`);
  return JSON.parse(result.stdout);
}

function writeIfChanged(path: string, content: string): void {
  if (read(path) === content) return;
  mkdirSync(dirname(path), { recursive: true });
  writeFileSync(path, content);
}

function read(path: string): string | undefined {
  try {
    return readFileSync(path, "utf8");
  } catch {
    return undefined;
  }
}

function lstatSafe(path: string) {
  try {
    return lstatSync(path);
  } catch {
    return undefined;
  }
}

function realpathSafe(path: string): string | undefined {
  try {
    return realpathSync(path);
  } catch {
    return undefined;
  }
}

function isInside(path: string, folder: string): boolean {
  const rest = relative(folder, path);
  return rest !== "" && !rest.startsWith("..") && !isAbsolute(rest);
}

function escape(text: string): string {
  return text.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
}

interface Package {
  readonly id: string;
  readonly name: string;
  readonly version: string;
  readonly source: string | null;
  readonly manifest_path: string;
  /** With `--no-deps`, a path dependency names its folder. */
  readonly dependencies?: ReadonlyArray<{ readonly path?: string }>;
  readonly targets: ReadonlyArray<{
    readonly kind: ReadonlyArray<string>;
    readonly src_path: string;
  }>;
}

interface Metadata {
  readonly packages: ReadonlyArray<Package>;
  readonly workspace_members: ReadonlyArray<string>;
  readonly workspace_root: string;
  readonly target_directory: string;
  readonly resolve: {
    readonly nodes: ReadonlyArray<{
      readonly id: string;
      readonly deps: ReadonlyArray<{ readonly pkg: string }>;
      readonly features: ReadonlyArray<string>;
    }>;
  };
}
