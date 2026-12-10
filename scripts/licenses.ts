#!/usr/bin/env node
// Every published package ships the license texts, so each crate and npm package holds a copy
// of the root files. Copies, not symlinks, which Windows checkouts break.
//
//   node scripts/licenses.ts           fail if a copy differs from the root file
//   node scripts/licenses.ts --write   copy the root files everywhere

import { existsSync, readdirSync, readFileSync, writeFileSync } from "node:fs";
import { join, relative } from "node:path";

const root = join(import.meta.dirname, "..");
const FILES = ["LICENSE-MIT", "LICENSE-APACHE"];
// Every folder under `packages/` with a Cargo.toml or package.json, except the samples.
const findPackages = (dir: string): string[] => [
  ...(["Cargo.toml", "package.json"].some((file) => existsSync(join(dir, file))) ? [dir] : []),
  ...readdirSync(dir, { withFileTypes: true })
    .filter((entry) => entry.isDirectory() && !SKIPPED.includes(entry.name))
    .flatMap((entry) => findPackages(join(dir, entry.name))),
];
const SKIPPED = ["node_modules", "target", "dist", "sample", "src", "test", "tests"];
const packages = findPackages(join(root, "packages"));
const write = process.argv.includes("--write");

const stale = packages.flatMap((dir) =>
  FILES.flatMap((file) => {
    const text = readFileSync(join(root, file));
    const copy = join(dir, file);
    if (existsSync(copy) && readFileSync(copy).equals(text)) return [];
    if (write) writeFileSync(copy, text);
    return [relative(root, copy)];
  }),
);

if (write) console.log(`licenses: wrote ${stale.length} copies`);
else if (stale.length > 0) {
  console.error(
    `licenses: ${stale.join(", ")} do not match the root files. Fix: node scripts/licenses.ts --write`,
  );
  process.exit(1);
}
