// Stands in for rsfx-codegen in testing.test.ts. It answers `roundtrip` as the real one does, then
// gives each `Todo` Effect made a field the Rust `Todo` lacks, as a contract whose change Rust
// missed would.

import { execFileSync } from "node:child_process";
import { readFileSync } from "node:fs";
import { join } from "node:path";

const codegen = join(
  import.meta.dirname,
  "..",
  "..",
  "packages",
  "codegen",
  "bin",
  "rsfx-codegen.js",
);
// Cargo's build script runs it too, for `import`, which it passes on untouched.
if (process.argv[2] !== "roundtrip") {
  execFileSync(process.execPath, [codegen, ...process.argv.slice(2)], { stdio: "inherit" });
  process.exit(0);
}
const request = readFileSync(0, "utf8");
const { types } = JSON.parse(request) as { types: Array<{ name: string }> };
const answer = JSON.parse(
  execFileSync(process.execPath, [codegen, ...process.argv.slice(2)], {
    input: request,
    encoding: "utf8",
  }),
) as { types: Array<{ effect: Array<Record<string, unknown>> }> };
answer.types.forEach((type, index) => {
  if (types[index]?.name === "Todo") {
    for (const value of type.effect) value.archivedAt = "2026-01-01T00:00:00.000Z";
  }
});
process.stdout.write(JSON.stringify(answer));
