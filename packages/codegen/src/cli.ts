#!/usr/bin/env node
// rsfx-codegen: the TypeScript half of `rsfx`.
//
//   rsfx-codegen dump <module.ts> [Name ...]   print the document of a module's schemas
//   rsfx-codegen ts [export.json]               print TypeScript for a document (stdin if omitted)

import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { collectSchemas } from "./contracts.ts";
import { toExport, toTypeScript, type ExportJson } from "./document.ts";
import { loadModule } from "./load.ts";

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
    default:
      throw new Error("usage: rsfx-codegen <dump|ts> ...");
  }
}

main().catch((error: unknown) => {
  console.error(error instanceof Error ? error.message : error);
  process.exit(1);
});
