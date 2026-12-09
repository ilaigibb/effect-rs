#!/usr/bin/env node
// Every crate and the npm package `rsfx` share one version, released from one tag. The build fails
// when the installed npm package differs from the crate, so the two must never drift.
//
//   node scripts/version.ts            print the version, or fail if the places disagree
//   node scripts/version.ts 0.2.0      set it everywhere
//   node scripts/version.ts v0.2.0     with a tag: fail unless the version is the tag's

import { readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";

const root = join(import.meta.dirname, "..");
const cargoPath = join(root, "Cargo.toml");
const npmPath = join(root, "packages", "rsfx", "package.json");

// `version = "x"` in [workspace.package], and on each `rsfx*` line of [workspace.dependencies].
const CARGO = /^((?:version|rsfx[\w-]* = \{[^}\n]*version) = ")([^"]+)(")/gm;
const NPM = /^(  "version": ")([^"]+)(")/m;

const cargo = readFileSync(cargoPath, "utf8");
const npm = readFileSync(npmPath, "utf8");
const versions = [
  ...[...cargo.matchAll(CARGO)].map((match) => match[2]!),
  NPM.exec(npm)?.[2] ?? "missing",
];
const [argument] = process.argv.slice(2);

if (argument && !argument.startsWith("v")) {
  writeFileSync(cargoPath, cargo.replace(CARGO, `$1${argument}$3`));
  writeFileSync(npmPath, npm.replace(NPM, `$1${argument}$3`));
  console.log(`rsfx is ${argument} in Cargo.toml and packages/rsfx/package.json`);
} else {
  const distinct = [...new Set(versions)];
  if (distinct.length !== 1)
    fail(
      `the crates and the npm package disagree: ${distinct.join(", ")}. Fix: node scripts/version.ts <version>`,
    );
  if (argument && argument !== `v${distinct[0]}`)
    fail(`the tag is ${argument} but rsfx is ${distinct[0]}. Fix: tag v${distinct[0]}`);
  console.log(distinct[0]);
}

function fail(message: string): never {
  console.error(`version: ${message}`);
  process.exit(1);
}
