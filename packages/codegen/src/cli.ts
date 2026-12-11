#!/usr/bin/env node
// rsfx-codegen: the TypeScript half of `rsfx`.
//
//   rsfx-codegen import <package dir ...>       describe contract packages for `rsfx::import!`
//   rsfx-codegen roundtrip                      Effect's half of `rsfx::testing::roundtrip`, stdin to stdout
//   rsfx-codegen typescript [crate]             TypeScript for a Rust schema export, stdin to stdout

import { readFileSync } from "node:fs";
import { toTypeScript, type ExportJson } from "./document.ts";
import { importPackages } from "./import.ts";
import { roundtrip, type Request } from "./roundtrip.ts";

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
    case "typescript": {
      const json = JSON.parse(readFileSync(0, "utf8")) as ExportJson;
      process.stdout.write(toTypeScript(json, args[0]));
      return;
    }
    default:
      throw new Error("usage: rsfx-codegen <import|roundtrip|typescript> ...");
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
