#!/usr/bin/env node
// rsfx is tested against one Effect version, and `effect` and the `@effect/*` packages it uses
// release together. Each place that names the version must agree, or part of rsfx tests another Effect.
//
//   node scripts/effect-version.ts            print the version, or fail naming each place that differs
//   node scripts/effect-version.ts 4.3.0      set it everywhere, then run the steps it prints

import { execFileSync } from "node:child_process";
import { readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";

const root = join(import.meta.dirname, "..");

const NPM = /("(?:effect|@effect\/[\w-]+)": "[~^]?)(\d[^"]*)(")/g;
// A link to Effect's docs, or prose such as `effect@4.2.0` and "at `~4.2.0`".
const DOCS = /(effect%40|effect@|is its peer, at `~)(\d+\.\d+\.\d+)()/g;
const VENDORED = ".repos/effect/packages/effect/package.json";

const files = execFileSync("git", ["ls-files", "*package.json", "*.md", ":!.repos"], {
  cwd: root,
  encoding: "utf8",
})
  .trim()
  .split("\n")
  .map((path) => ({
    path,
    pattern: path.endsWith("package.json") ? NPM : DOCS,
    text: readFileSync(join(root, path), "utf8"),
  }));

const [wanted] = process.argv.slice(2);
if (wanted) {
  if (!/^\d+\.\d+\.\d+$/.test(wanted)) fail(`${wanted} is not a version. Fix: write one, as 4.3.0`);
  for (const { path, pattern, text } of files) {
    const next = text.replace(pattern, `$1${wanted}$3`);
    if (next !== text) writeFileSync(join(root, path), next);
  }
  console.log(
    `Effect is ${wanted}. Now run: pnpm install, then node scripts/sync-repos.ts effect, and commit both`,
  );
} else {
  const { devDependencies } = JSON.parse(
    readFileSync(join(root, "conformance/package.json"), "utf8"),
  ) as { devDependencies: { effect: string } };
  const current = devDependencies.effect;
  const wrong = files.flatMap(({ path, pattern, text }) =>
    [...text.matchAll(pattern)]
      .filter((match) => match[2] !== current)
      .map((match) => {
        const line = text.slice(0, match.index).split("\n").length;
        return `  ${path}:${line} names ${match[2]}`;
      }),
  );
  const vendored = JSON.parse(readFileSync(join(root, VENDORED), "utf8")) as { version: string };
  if (vendored.version !== current) wrong.push(`  ${VENDORED} is ${vendored.version}`);
  if (wrong.length > 0)
    fail(
      `conformance tests Effect ${current}, but\n${wrong.join("\n")}\nFix: node scripts/effect-version.ts ${current}, then node scripts/sync-repos.ts effect`,
    );
  console.log(current);
}

function fail(message: string): never {
  console.error(`effect-version: ${message}`);
  process.exit(1);
}
