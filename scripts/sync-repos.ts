#!/usr/bin/env node
// Downloads read-only copies of upstream sources into `.repos/<id>`, pinned to the
// versions this repo actually uses. Agents read them instead of guessing or using `gh`.
//
//   vp run sync:repos             sync every repo that is missing or stale
//   vp run sync:repos effect      sync only the named repos
//
// `.repos/` is committed, so a checkout already has it. Run this after a pinned
// version changes, then commit the result. A repo is skipped when its `.rsfx-ref`
// marker already matches the pinned version.

import { execFileSync } from "node:child_process";
import { existsSync, mkdirSync, readFileSync, renameSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";

const root = join(import.meta.dirname, "..");
const reposDir = join(root, ".repos");
const markerName = ".rsfx-ref";

interface ReferenceRepo {
  readonly url: string;
  /** Resolves the git tag to check out from the version this repo is pinned to. */
  readonly ref: () => string;
  /** Check out only these top-level folders. Omit to check out everything. */
  readonly sparse?: ReadonlyArray<string>;
}

/** Reads the first capture group of `pattern` from a file, or fails loudly. */
function pinnedVersion(file: string, pattern: RegExp): string {
  const version = pattern.exec(readFileSync(join(root, file), "utf8"))?.[1];
  if (!version) throw new Error(`No version matching ${pattern} found in ${file}`);
  return version;
}

const repos = {
  effect: {
    url: "https://github.com/Effect-TS/effect.git",
    ref: () => `effect@${pinnedVersion("conformance/package.json", /"effect":\s*"([^"]+)"/)}`,
  },
  tokio: {
    url: "https://github.com/tokio-rs/tokio.git",
    ref: () => `tokio-${pinnedVersion("Cargo.lock", /name = "tokio"\r?\nversion = "([^"]+)"/)}`,
  },
  // Only the standard library: the compiler source is huge and not useful here.
  rust: {
    url: "https://github.com/rust-lang/rust.git",
    ref: () => pinnedVersion("rust-toolchain.toml", /channel\s*=\s*"([^"]+)"/),
    sparse: ["library"],
  },
} satisfies Record<string, ReferenceRepo>;

type RepoId = keyof typeof repos;
const isRepoId = (id: string): id is RepoId => id in repos;

function git(cwd: string, ...args: ReadonlyArray<string>): void {
  execFileSync("git", args, { cwd, stdio: ["ignore", "ignore", "inherit"] });
}

function sync(id: RepoId): void {
  const repo: ReferenceRepo = repos[id];
  const ref = repo.ref();
  const target = join(reposDir, id);
  const marker = join(target, markerName);

  if (existsSync(marker) && readFileSync(marker, "utf8").trim() === ref) {
    console.log(`${id}: already at ${ref}`);
    return;
  }

  console.log(`${id}: fetching ${ref}`);
  // Clone next to the target, then swap, so a failed clone never leaves a half-written repo.
  const staging = join(reposDir, `.sync-${id}`);
  rmSync(staging, { recursive: true, force: true });
  const clone = [
    "clone",
    "--quiet",
    "--depth=1",
    "--no-tags",
    "--single-branch",
    `--branch=${ref}`,
  ];
  if (repo.sparse) clone.push("--filter=blob:none", "--sparse");
  git(reposDir, "-c", "advice.detachedHead=false", ...clone, repo.url, staging);
  if (repo.sparse) git(staging, "sparse-checkout", "set", ...repo.sparse);

  // Plain files only: a nested `.git` would make tools treat it as a separate repository.
  rmSync(join(staging, ".git"), { recursive: true, force: true });
  writeFileSync(join(staging, markerName), `${ref}\n`);
  rmSync(target, { recursive: true, force: true });
  renameSync(staging, target);
}

const requested = process.argv.slice(2);
const unknown = requested.filter((id) => !isRepoId(id));
if (unknown.length > 0) {
  console.error(
    `Unknown repo: ${unknown.join(", ")}. Expected one of: ${Object.keys(repos).join(", ")}.`,
  );
  process.exit(1);
}

mkdirSync(reposDir, { recursive: true });
for (const id of requested.length > 0
  ? requested.filter(isRepoId)
  : Object.keys(repos).filter(isRepoId)) {
  sync(id);
}
