#!/usr/bin/env node
// Every crate and npm package share one version, released from one tag. The build fails
// when the installed `@rsfx/codegen` differs from the crate, so the two must never drift.
//
//   node scripts/version.ts            print the version, or fail if the places disagree
//   node scripts/version.ts 0.2.0      set it everywhere
//   node scripts/version.ts v0.2.0     with a tag: fail unless the version is the tag's

import { readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";

const root = join(import.meta.dirname, "..");

// `version = "x"` in [workspace.package] or [package], and on each `rsfx*` dependency line.
const CARGO = /^((?:version|rsfx[\w-]* = \{[^}\n]*version) = ")([^"]+)(")/gm;
const NPM = /^(  "version": ")([^"]+)(")/gm;
const FILES = [
  { path: "Cargo.toml", pattern: CARGO },
  // Its own workspace, so building rsfx never builds Tauri.
  { path: "packages/platform/tauri/Cargo.toml", pattern: CARGO },
  { path: "packages/codegen/package.json", pattern: NPM },
  { path: "packages/vitest/package.json", pattern: NPM },
  { path: "packages/effect/package.json", pattern: NPM },
  { path: "packages/platform/tauri/package.json", pattern: NPM },
].map(({ path, pattern }) => ({ path, pattern, text: readFileSync(join(root, path), "utf8") }));

const versions = FILES.flatMap(({ path, pattern, text }) => {
  const found = [...text.matchAll(pattern)].map((match) => match[2]!);
  return found.length > 0 ? found : [`missing in ${path}`];
});
const [argument] = process.argv.slice(2);

if (argument && !argument.startsWith("v")) {
  for (const { path, pattern, text } of FILES)
    writeFileSync(join(root, path), text.replace(pattern, `$1${argument}$3`));
  console.log(`rsfx is ${argument} in ${FILES.map(({ path }) => path).join(", ")}`);
} else {
  const distinct = [...new Set(versions)];
  if (distinct.length !== 1)
    fail(
      `the crates and the npm packages disagree: ${distinct.join(", ")}. Fix: node scripts/version.ts <version>`,
    );
  if (argument && argument !== `v${distinct[0]}`)
    fail(`the tag is ${argument} but rsfx is ${distinct[0]}. Fix: tag v${distinct[0]}`);
  console.log(distinct[0]);
}

function fail(message: string): never {
  console.error(`version: ${message}`);
  process.exit(1);
}
