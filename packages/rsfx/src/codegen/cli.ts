#!/usr/bin/env node
// rsfx-codegen: the TypeScript half of `rsfx`.
//
//   rsfx-codegen dump <module.ts> [Name ...]   print the document of a module's schemas
//   rsfx-codegen ts [export.json]               print TypeScript for a document (stdin if omitted)
//   rsfx-codegen import <package dir ...>       describe contract packages for `rsfx::import!`
//   rsfx-codegen serve                          answer one `import` per stdin line (`rsfx watch`)
//   rsfx-codegen roundtrip                      Effect's half of `rsfx::testing::roundtrip`, stdin to stdout

import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { createInterface } from "node:readline";
import { collectSchemas } from "./contracts.ts";
import { toExport, toTypeScript, type ExportJson } from "./document.ts";
import { importPackages } from "./import.ts";
import { loadModule } from "./load.ts";
import { roundtrip, type Request } from "./roundtrip.ts";

const [command, ...args] = process.argv.slice(2);

async function main(): Promise<void> {
  switch (command) {
    case "dump": {
      const [file, ...names] = args;
      if (!file) throw new Error("usage: rsfx-codegen dump <module.ts> [Name ...]");
      const { exports } = await loadModule(resolve(file));
      const schemas = collectSchemas(exports).filter(
        (entry) => names.length === 0 || names.includes(entry.name),
      );
      const missing = names.filter((name) => !schemas.some((entry) => entry.name === name));
      if (missing.length > 0)
        throw new Error(`${file} exports no schema named ${missing.join(", ")}`);
      process.stdout.write(JSON.stringify(toExport(schemas)));
      return;
    }
    case "ts": {
      const text = readFileSync(args[0] ?? 0, "utf8");
      process.stdout.write(toTypeScript(JSON.parse(text) as ExportJson));
      return;
    }
    case "import": {
      if (args.length === 0) throw new Error("usage: rsfx-codegen import <package dir ...>");
      process.stdout.write(JSON.stringify(await importPackages(args)));
      if (process.env.RSFX_STATS) printStats();
      return;
    }
    case "serve": {
      // Each line is a JSON array of package directories; each answer one line of JSON.
      const lines = createInterface({ input: process.stdin });
      for await (const line of lines) {
        try {
          const result = await importPackages(JSON.parse(line) as Array<string>);
          process.stdout.write(`${JSON.stringify({ ok: result })}\n`);
        } catch (error) {
          process.stdout.write(`${JSON.stringify({ error: message(error) })}\n`);
        }
      }
      return;
    }
    case "roundtrip": {
      const request = JSON.parse(readFileSync(0, "utf8")) as Request;
      process.stdout.write(JSON.stringify(await roundtrip(request)));
      return;
    }
    default:
      throw new Error("usage: rsfx-codegen <dump|ts|import|serve|roundtrip> ...");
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
