#!/usr/bin/env node
// Node strips TypeScript types only outside `node_modules`, so an installed copy runs its build
// and a checkout of the repo runs the source.
import { existsSync } from "node:fs";

const source = new URL("../src/cli.ts", import.meta.url);
const installed = import.meta.filename.split(/[\\/]/).includes("node_modules");
await import(installed || !existsSync(source) ? "../dist/cli.js" : source.href);
