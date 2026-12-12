#!/usr/bin/env node
// rsfx-codegen: the TypeScript half of `rsfx`.
//
//   rsfx-codegen import <package dir ...>       describe contract packages for `rsfx::import!`
//   rsfx-codegen roundtrip                      Effect's half of `rsfx::testing::roundtrip`, stdin to stdout
//   rsfx-codegen rust [--watch]                 a package for each Rust crate this project imports

import { readFileSync } from "node:fs";
import { importPackages } from "./import.ts";
import { roundtrip, type Request } from "./roundtrip.ts";
import { generate, watch } from "./rust.ts";

const [command, ...args] = process.argv.slice(2);

async function main(): Promise<void> {
  switch (command) {
    case "import": {
      if (args.length === 0) throw new Error("usage: rsfx-codegen import <package dir ...>");
      process.stdout.write(JSON.stringify(await importPackages(args)));
      if (process.env.RSFX_STATS) printStats();
      return;
    }
    case "roundtrip": {
      const request = JSON.parse(readFileSync(0, "utf8")) as Request;
      process.stdout.write(JSON.stringify(await roundtrip(request)));
      return;
    }
    case "rust": {
      if (args.includes("--watch")) return watch(process.cwd(), (line) => console.error(line));
      const names = await generate(process.cwd());
      console.error(`rsfx: ${names.length === 0 ? "no crates imported" : names.join(", ")}`);
      return;
    }
    default:
      throw new Error("usage: rsfx-codegen <import|roundtrip|rust> ...");
  }
}

function message(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

function printStats(): void {
  const ms = Math.round(performance.now());
  const peakMb = Math.round(process.resourceUsage().maxRSS / 1024);
  console.error(`rsfx-codegen: ${ms} ms, peak ${peakMb} MB`);
}

main().catch((error: unknown) => {
  console.error(message(error));
  process.exit(1);
});
