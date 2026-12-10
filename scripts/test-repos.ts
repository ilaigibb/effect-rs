#!/usr/bin/env node
// Clones the test repos rsfx is evaluated against into `.test-repos/<id>` (gitignored).
//
//   vp run test-repos            clone every repo that is missing
//   vp run test-repos t3code     clone only the named repos
//
// Test repos are subjects, never references: we never patch or upgrade them. The held-out
// repo is deliberately absent from this list and must never be fetched by an agent.

import { execFileSync } from "node:child_process";
import { existsSync, mkdirSync, rmSync } from "node:fs";
import { join } from "node:path";

const root = join(import.meta.dirname, "..");
const reposDir = join(root, ".test-repos");

const repos = {
  t3code: "https://github.com/pingdotgg/t3code.git",
  opencode: "https://github.com/anomalyco/opencode.git",
  hazel: "https://github.com/MapleTechLabs/hazel.git",
} satisfies Record<string, string>;

type RepoId = keyof typeof repos;
const isRepoId = (id: string): id is RepoId => id in repos;

const requested = process.argv.slice(2);
const unknown = requested.filter((id) => !isRepoId(id));
if (unknown.length > 0) {
  console.error(
    `Unknown test repo: ${unknown.join(", ")}. Expected one of: ${Object.keys(repos).join(", ")}.`,
  );
  process.exit(1);
}

mkdirSync(reposDir, { recursive: true });
for (const id of requested.length > 0
  ? requested.filter(isRepoId)
  : Object.keys(repos).filter(isRepoId)) {
  const target = join(reposDir, id);
  if (existsSync(join(target, ".git", "HEAD")) && existsSync(join(target, "package.json"))) {
    console.log(`${id}: present`);
    continue;
  }
  console.log(`${id}: cloning`);
  rmSync(target, { recursive: true, force: true });
  execFileSync("git", ["clone", "--quiet", "--depth=1", repos[id], target], { stdio: "inherit" });
}
