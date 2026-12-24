// What `rsfx::import!` is told each export is: Effect's own type ids decide, not an export's shape.

import { mkdtempSync, mkdirSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterAll, expect, it } from "vite-plus/test";
import { importPackages } from "../src/import.ts";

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

it("an Effect schema exported under two names is two items, unless one module imports the other's", async () => {
  const pkg = join(dir, "built-in");
  mkdirSync(join(pkg, "src"), { recursive: true });
  writeFileSync(
    join(pkg, "package.json"),
    JSON.stringify({ name: "@acme/built-in", type: "module", exports: { "./*": "./src/*.ts" } }),
  );
  writeFileSync(
    join(pkg, "src", "protocol.ts"),
    'import { Schema } from "effect";\nexport const Hash = Schema.String;\n',
  );
  writeFileSync(
    join(pkg, "src", "shared.ts"),
    'import { Schema } from "effect";\nexport const InstanceId = Schema.String;\n',
  );
  writeFileSync(join(pkg, "src", "index.ts"), 'export { Hash } from "./protocol.ts";\n');
  const { files, items } = await importPackages([pkg]);
  const itemOf = (file: string, name: string) => {
    const entry = files
      .find((candidate) => candidate.file === `src/${file}.ts`)!
      .exports.find((candidate) => candidate.name === name)!;
    return "item" in entry ? items[entry.item]! : undefined;
  };
  expect(itemOf("shared", "InstanceId")).toMatchObject({ name: "InstanceId", kind: "schema" });
  expect(itemOf("protocol", "Hash")).toMatchObject({ name: "Hash", kind: "schema" });
  expect(itemOf("index", "Hash")).toBe(itemOf("protocol", "Hash"));
}, 60_000);

it("a workflow is its payload, named after it, with its annotations, and one given an exported payload cannot cross", async () => {
  const pkg = join(dir, "workflows");
  mkdirSync(join(pkg, "src"), { recursive: true });
  writeFileSync(
    join(pkg, "package.json"),
    JSON.stringify({ name: "@acme/workflows", type: "module", exports: { ".": "./src/index.ts" } }),
  );
  writeFileSync(
    join(pkg, "src", "index.ts"),
    [
      'import { Schema } from "effect";',
      'import { Workflow } from "effect/workflow";',
      'import * as Context from "effect/Context";',
      // An annotation Effect has no counterpart for crosses as Effect's own do.
      'const Extra = Context.Reference<boolean>("rsfx/workflow/SuspendOnCompensationFailure", { defaultValue: () => false });',
      "export const Order = Schema.Struct({ id: Schema.String });",
      'export const Ship = Workflow.make("Ship", {',
      "  payload: { id: Schema.String },",
      "  success: Schema.String,",
      "  idempotencyKey: ({ id }) => id,",
      "})",
      "  .annotate(Workflow.SuspendOnFailure, true)",
      "  .annotate(Workflow.CaptureDefects, false)",
      "  .annotate(Extra, true);",
      'export const Charge = Workflow.make("Charge", { payload: Order, idempotencyKey: ({ id }) => id });',
    ].join("\n"),
  );
  const { files, items } = await importPackages([pkg]);
  const exports = Object.fromEntries(files[0]!.exports.map((entry) => [entry.name, entry]));
  const ship = exports.Ship!;
  expect("item" in ship && items[ship.item]).toMatchObject({
    kind: "schema",
    workflow: {
      tag: "Ship",
      error: null,
      annotations: {
        "effect/workflow/Workflow/SuspendOnFailure": true,
        "effect/workflow/Workflow/CaptureDefects": false,
        "rsfx/workflow/SuspendOnCompensationFailure": true,
      },
    },
  });
  expect(exports.Charge).toMatchObject({ unsupported: "schema" });
}, 60_000);

it("a struct with renamed keys is one item where another schema holds it", async () => {
  const pkg = join(dir, "renamed");
  mkdirSync(join(pkg, "src"), { recursive: true });
  writeFileSync(
    join(pkg, "package.json"),
    JSON.stringify({ name: "@acme/renamed", type: "module", exports: { ".": "./src/index.ts" } }),
  );
  writeFileSync(
    join(pkg, "src", "index.ts"),
    [
      'import { Schema } from "effect";',
      "export const File = Schema.Struct({ fileType: Schema.String }).pipe(",
      '  Schema.encodeKeys({ fileType: "file_type" }),',
      ");",
      "export const Version = Schema.Struct({ files: Schema.Array(File) });",
    ].join("\n"),
  );
  const { references } = await importPackages([pkg]);
  expect(Object.keys(references).sort()).toEqual(["File", "Version"]);
}, 60_000);

it("an exported optional copy names its schema, unless that is exported too or is Effect's own", async () => {
  const pkg = join(dir, "optional-copy");
  mkdirSync(join(pkg, "src"), { recursive: true });
  writeFileSync(
    join(pkg, "package.json"),
    JSON.stringify({
      name: "@acme/optional-copy",
      type: "module",
      exports: { ".": "./src/index.ts" },
    }),
  );
  writeFileSync(
    join(pkg, "src", "index.ts"),
    [
      'import { Effect, Schema } from "effect";',
      'const text = Schema.String.pipe(Schema.withDecodingDefaultKey(Effect.succeed("d")));',
      "export const Doc = Schema.optionalKey(Schema.Struct({ y: text }));",
      "export const MaybeUser = Schema.optionalKey(Schema.Struct({ x: text }));",
      "export const User = Schema.Struct({ x: text });",
      "export const CopyOfUser = Schema.optionalKey(User);",
      "export const Page = Schema.Struct({ doc: Doc, user: User });",
      "export const MaybeAge = Schema.optionalKey(Schema.Int);",
      "export const Pos = Schema.Struct({ x: Schema.Int });",
    ].join("\n"),
  );
  const { references } = await importPackages([pkg]);
  expect(Object.keys(references).sort()).toEqual(["Doc", "MaybeUser", "Page", "Pos", "User"]);
}, 60_000);
