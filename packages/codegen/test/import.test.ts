// What `rsfx::import!` is told each export is: Effect's own type ids decide, not an export's shape.

import { mkdtempSync, mkdirSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterAll, expect, it } from "vite-plus/test";
import { importPackages } from "../src/codegen/import.ts";

const dir = mkdtempSync(join(tmpdir(), "rsfx-import-"));
afterAll(() => rmSync(dir, { recursive: true, force: true }));

it("a constant shaped like an HTTP API is a constant, and an API group is an HTTP API", async () => {
  mkdirSync(join(dir, "src"));
  writeFileSync(
    join(dir, "package.json"),
    JSON.stringify({ name: "@acme/shapes", type: "module", exports: { ".": "./src/index.ts" } }),
  );
  writeFileSync(
    join(dir, "src", "index.ts"),
    [
      'import { HttpApiGroup } from "effect/http-api";',
      'export const LAYOUT = { groups: { inbox: "Inbox" }, endpoints: { list: "/list" } };',
      'export const Users = HttpApiGroup.make("users");',
    ].join("\n"),
  );
  const { files, items } = await importPackages([dir]);
  const exports = Object.fromEntries(files[0]!.exports.map((entry) => [entry.name, entry]));
  const layout = exports.LAYOUT!;
  expect("item" in layout && items[layout.item]!.kind).toBe("constant");
  expect(exports.Users).toMatchObject({ unsupported: "http-api" });
}, 60_000);

it("a wildcard export watches the directory it lists, so a new file there is a new export", async () => {
  const pkg = join(dir, "wildcard");
  mkdirSync(join(pkg, "src"), { recursive: true });
  writeFileSync(
    join(pkg, "package.json"),
    JSON.stringify({ name: "@acme/wildcard", type: "module", exports: { "./*": "./src/*.ts" } }),
  );
  writeFileSync(join(pkg, "src", "todos.ts"), "export const MAX = 5;\n");
  const { inputs } = await importPackages([pkg]);
  expect(inputs).toContain(join(pkg, "src"));
}, 60_000);
