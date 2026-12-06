// `rsfx::import!` in a user's workspace (this folder): Rust types imported from TypeScript must
// encode and decode exactly as real Effect does, every import that cannot cross must fail at its
// import line with a fix, and cargo must leave the cache crate alone unless TypeScript changed.

import { execFileSync, spawnSync } from "node:child_process";
import { readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { Schema } from "effect";
import { beforeAll, describe, expect, it } from "vite-plus/test";
import { TodoId } from "./contracts/src/ids.ts";
import { Todo, TodoEvent, TodoNotFound, TodoPriority } from "./contracts/src/todos.ts";

const workspace = import.meta.dirname;
const exe = process.platform === "win32" ? ".exe" : "";
const env = { ...process.env, CARGO_BUILD_JOBS: process.env.CARGO_BUILD_JOBS ?? "2" };

const cargo = (args: ReadonlyArray<string>) =>
  spawnSync("cargo", args, { cwd: workspace, env, encoding: "utf8" });

beforeAll(() => {
  const build = cargo(["build"]);
  if (build.status !== 0) throw new Error(build.stderr);
}, 900_000);

/** Sends each value through the Rust copy of its type: decode, then encode again. */
function throughRust(requests: ReadonlyArray<{ type: string; value: unknown }>) {
  const output = execFileSync(join(workspace, "target", "debug", `todo-api${exe}`), {
    input: requests.map((request) => JSON.stringify(request)).join("\n") + "\n",
    encoding: "utf8",
  });
  return output
    .trim()
    .split("\n")
    .map((line) => JSON.parse(line) as { ok?: unknown; error?: string });
}

const id = "0f8fad5b-d9cb-469f-a165-70867728950e";
const todo = (fields: Partial<ConstructorParameters<typeof Todo>[0]> = {}) =>
  new Todo({
    id: TodoId.make(id),
    title: "Ship rsfx",
    completed: false,
    priority: "high",
    assignee: null,
    tags: [],
    ...fields,
  });

describe("imported types round-trip with real Effect", () => {
  const schemas = { Todo, TodoEvent, TodoNotFound, TodoId, TodoPriority } as const;
  const cases: ReadonlyArray<{ type: keyof typeof schemas; value: unknown }> = [
    { type: "Todo", value: todo() },
    {
      type: "Todo",
      value: todo({
        notes: "after the demo",
        dueAt: new Date("2026-12-24T18:00:00.000Z") as never,
        assignee: "ilai" as never,
        tags: ["rust", "effect"],
      }),
    },
    { type: "TodoEvent", value: { type: "created", todo: todo() } },
    { type: "TodoEvent", value: { type: "completed", id, at: new Date("2026-01-01T00:00:00.000Z") } },
    { type: "TodoEvent", value: { type: "deleted", id } },
    { type: "TodoNotFound", value: new TodoNotFound({ id: TodoId.make(id) }) },
    { type: "TodoId", value: id },
    { type: "TodoPriority", value: "low" },
  ];

  it("Rust decodes what Effect encodes and sends back the same JSON", () => {
    const encoded = cases.map(({ type, value }) => ({
      type,
      value: Schema.encodeUnknownSync(schemas[type] as Schema.Top)(value),
    }));
    const answers = throughRust(encoded);
    expect(answers).toEqual(encoded.map(({ value }) => ({ ok: value })));
    for (const [index, { type }] of encoded.entries())
      expect(() =>
        Schema.decodeUnknownSync(schemas[type] as Schema.Top)(answers[index]!.ok),
      ).not.toThrow();
  });

  it("Rust rejects what Effect rejects", () => {
    const valid = Schema.encodeUnknownSync(Todo)(todo()) as Record<string, unknown>;
    const invalid = [
      { ...valid, title: "x".repeat(121) },
      { ...valid, title: "" },
      { ...valid, id: "not-a-uuid" },
      { ...valid, priority: "urgent" },
      { ...valid, tags: Array.from({ length: 9 }, (_, i) => `t${i}`) },
    ];
    for (const value of invalid) expect(() => Schema.decodeUnknownSync(Todo)(value)).toThrow();
    const answers = throughRust(invalid.map((value) => ({ type: "Todo", value })));
    expect(answers.map((answer) => answer.error === undefined)).toEqual(invalid.map(() => false));
  });
});

describe("imports that cannot cross fail at the import line", () => {
  const source = readFileSync(join(workspace, "crates/import-errors/src/lib.rs"), "utf8");
  const lineOf = (feature: string) =>
    source.split("\n").findIndex((line) => line.includes(`feature = "${feature}"`)) + 2;
  const cases: ReadonlyArray<readonly [string, string]> = [
    ["unknown_name", "`Todos` is not exported by `@acme/contracts/todos`; its exports are"],
    ["filter", "`NonBlank` uses a JavaScript filter function; Rust cannot run it. Fix:"],
    ["function", "`slugify` is a function; functions never cross to Rust. Fix:"],
    ["rpc_group", "`TodoRpcs` is an RPC group; RPC groups are not generated yet. Fix:"],
    ["unknown_subpath", "`@acme/contracts` has no export `./users`; its exports are ., ./ids, ./todos. Fix:"],
    ["not_configured", "`effect` is not configured for generation; rsfx generates `@acme/contracts`"],
    ["unresolvable", "cannot resolve `@acme/nope`: no such package is installed or configured. Fix:"],
    ["missing_file", "cannot find `../../contracts/src/nope.ts` from"],
    ["not_reached", "`scratch.ts` is not reached by any export of `@acme/contracts`"],
  ];
  it.each(cases)("%s", (feature, message) => {
    const check = cargo([
      "check",
      "-p",
      "import-errors",
      "--features",
      feature,
      "--message-format",
      "short",
    ]);
    expect(check.status).not.toBe(0);
    const errors = check.stderr.split("\n").filter((line) => line.includes(": error: "));
    expect(errors).toHaveLength(1);
    expect(errors[0]).toMatch(new RegExp(`import-errors[\\\\/]src[\\\\/]lib\\.rs:${lineOf(feature)}:`));
    expect(errors[0]).toContain(message);
  }, 300_000);
});

describe("cargo rebuilds the cache crate only when TypeScript changes", () => {
  const verbose = () => {
    const build = cargo(["build", "-v"]);
    expect(build.status).toBe(0);
    return build.stderr;
  };
  const edit = (path: string, change: (text: string) => string, run: () => void) => {
    const file = join(workspace, path);
    const original = readFileSync(file, "utf8");
    writeFileSync(file, change(original));
    try {
      run();
    } finally {
      writeFileSync(file, original);
      cargo(["build"]);
    }
  };

  it("is Fresh on a no-op build", () => {
    expect(verbose()).toMatch(/Fresh rsfx-ts/);
  }, 300_000);

  it("is Fresh after an edit to unrelated Rust", () => {
    edit("crates/todo-store/src/lib.rs", (text) => `${text}\n// an unrelated edit\n`, () => {
      const log = verbose();
      expect(log).toMatch(/Fresh rsfx-ts/);
      expect(log).toMatch(/Compiling todo-store/);
    });
  }, 300_000);

  it("regenerates when the imported TypeScript changes", () => {
    const generated = join(workspace, "target/rsfx/@acme/contracts/src/ids.rs");
    edit(
      "contracts/src/ids.ts",
      (text) => `${text}\nexport const ProjectId = Schema.String.pipe(Schema.brand("ProjectId"));\n`,
      () => {
        expect(verbose()).toMatch(/Compiling rsfx-ts/);
        expect(readFileSync(generated, "utf8")).toContain("pub struct ProjectId(");
      },
    );
    expect(readFileSync(generated, "utf8")).not.toContain("ProjectId");
  }, 300_000);
});
