// `rsfx::import!` in a user's workspace (this folder): Rust types imported from TypeScript must
// encode and decode exactly as real Effect does, a name Rust cannot make must import and then fail
// where it is used with a fix, a typo must fail at its import line, and cargo must leave the cache
// crate alone unless TypeScript changed.

import { execFileSync, spawn, spawnSync } from "node:child_process";
import { mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { NodeServices } from "@effect/platform-node";
import { RustProgram } from "@rsfx/vitest";
import { DateTime, Deferred, Effect, Schema, type Scope, Stream } from "effect";
import { RpcClient } from "effect/rpc";
import { afterAll, beforeAll, describe, expect, it } from "vite-plus/test";
import { canonicalWindow, compare, runCase } from "../rpc/probe.ts";
import { TodoId } from "./contracts/src/ids.ts";
import { Todo, TodoEvent, TodoNotFound, TodoPriority } from "./contracts/src/todos.ts";
import { TodoRpcGroup } from "./contracts/src/rpc.ts";
import { calls, LOCKED, runCalls, runMixedCalls, SEEDED, UNKNOWN, type Line } from "./rpc/calls.ts";

const workspace = import.meta.dirname;
const exe = process.platform === "win32" ? ".exe" : "";
// The assertions read cargo's text, which CI colors with CARGO_TERM_COLOR=always, and run what it
// builds from `target`.
const env = {
  ...process.env,
  CARGO_BUILD_JOBS: process.env.CARGO_BUILD_JOBS ?? "2",
  CARGO_TARGET_DIR: join(workspace, "target"),
  CARGO_TERM_COLOR: "never",
};

const cargo = (args: ReadonlyArray<string>) =>
  spawnSync("cargo", args, { cwd: workspace, env, encoding: "utf8" });
// Every fixture crate, built under its own lints. Vitest runs `rust-types.test.ts` beside this
// file, and its `crates/edited_*` is a member that is broken on purpose while it lives.
const fixtures = ["--workspace", "--exclude", "edited_*"];

beforeAll(() => {
  const build = cargo(["build", ...fixtures]);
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
        dueAt: DateTime.makeUnsafe("2026-12-24T18:00:00.000Z"),
        assignee: "ilai" as never,
        tags: ["rust", "effect"],
      }),
    },
    { type: "TodoEvent", value: { type: "created", todo: todo() } },
    {
      type: "TodoEvent",
      value: { type: "completed", id, at: DateTime.makeUnsafe("2026-01-01T00:00:00.000Z") },
    },
    { type: "TodoEvent", value: { type: "deleted", id } },
    { type: "TodoNotFound", value: new TodoNotFound({ id: TodoId.make(id) }) },
    { type: "TodoId", value: id },
    { type: "TodoPriority", value: "low" },
  ];

  it("Rust decodes what Effect encodes and sends back the same JSON", () => {
    const encoded = cases.map(({ type, value }) => ({
      type,
      value: Schema.encodeUnknownSync(Schema.toCodecJson(schemas[type] as Schema.Top))(value),
    }));
    const answers = throughRust(encoded);
    expect(answers).toEqual(encoded.map(({ value }) => ({ ok: value })));
    for (const [index, { type }] of encoded.entries())
      expect(() =>
        Schema.decodeUnknownSync(Schema.toCodecJson(schemas[type] as Schema.Top))(
          answers[index]!.ok,
        ),
      ).not.toThrow();
  });

  it("Rust rejects what Effect rejects", () => {
    const json = Schema.toCodecJson(Todo);
    const valid = Schema.encodeUnknownSync(json)(todo()) as Record<string, unknown>;
    const invalid = [
      { ...valid, title: "x".repeat(121) },
      { ...valid, title: "" },
      { ...valid, id: "not-a-uuid" },
      { ...valid, priority: "urgent" },
      { ...valid, tags: Array.from({ length: 9 }, (_, i) => `t${i}`) },
    ];
    for (const value of invalid) expect(() => Schema.decodeUnknownSync(json)(value)).toThrow();
    const answers = throughRust(invalid.map((value) => ({ type: "Todo", value })));
    expect(answers.map((answer) => answer.error === undefined)).toEqual(invalid.map(() => false));
  });
});

describe("an imported RPC group serves and calls real Effect", () => {
  const rustBinary = join(workspace, "target", "debug", `todo-rpc${exe}`);
  const start = async (command: string, args: ReadonlyArray<string>) => {
    const child = spawn(command, args, { stdio: ["ignore", "pipe", "ignore"] });
    const port = await new Promise<number>((resolve, reject) => {
      child.stdout.once("data", (data) => resolve(JSON.parse(String(data).split("\n")[0]!).port));
      child.once("exit", (code) => reject(new Error(`${command} exited with ${code}`)));
    });
    return { port, stop: () => child.kill() };
  };
  const rustCalls = (port: number, transport: string, serialization: string): Array<Line> =>
    execFileSync(rustBinary, ["call", String(port), transport, serialization], {
      encoding: "utf8",
    })
      .trim()
      .split("\n")
      .map((line) => JSON.parse(line) as Line);

  const user = [["x-user", "ann"]];
  const request = (id: number, tag: string, payload: unknown, headers = user) => ({
    send: { _tag: "Request", id, tag, payload, headers },
  });
  const frameCases = {
    unary: [
      request(1, "todos.get", { id: SEEDED }),
      request(2, "todos.get", { id: UNKNOWN }),
      request(3, "todos.get", { id: SEEDED }, []),
      request(4, "todos.create", { title: "Write docs", tags: ["docs"], notes: "soon" }),
      request(5, "todos.create", { title: "Write docs", tags: [] }),
      request(6, "todos.complete", { id: SEEDED }),
      request(7, "todos.complete", { id: LOCKED }),
      request(8, "todos.list", { type: "tagged", tag: "rust" }),
      request(9, "todos.list", { type: "all" }),
      request(10, "todos.count", null),
      request(11, "todos.ping", null),
      request(12, "server.getConfig", {}),
      request(13, "math.parseNumber", { text: "NaN" }),
      request(14, "math.parseNumber", { text: "Infinity" }),
      request(15, "math.parseNumber", { text: "-Infinity" }),
      { await: { exits: [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15] } },
    ],
    streams: [
      request(1, "todos.watch", { id: SEEDED }),
      request(2, "todos.watch", { id: LOCKED }),
      request(3, "todos.watch", { id: UNKNOWN }),
      request(4, "todos.watch", { id: SEEDED }, []),
      { await: { exits: [1, 2, 3, 4] } },
    ],
    // `Struct({})` takes any value but null, as TypeScript's `{}` does.
    emptyStruct: [
      request(1, "server.getConfig", 5),
      request(2, "server.getConfig", "text"),
      request(3, "server.getConfig", [1]),
      { await: { exits: [1, 2, 3] } },
    ],
    // `catchDecoding` with fixed fallbacks, on the values t3code's eval found Rust rejecting.
    catchDecoding: [
      request(1, "threads.open", { tags: "NaN" }),
      request(2, "threads.open", { tags: ["a", -1] }),
      request(3, "threads.open", { tags: ["a"], opens: 0 }),
      request(4, "threads.open", { tags: ["a"], opens: { openedAt: "x", score: 1 } }),
      request(5, "threads.open", { tags: ["a"], opens: { openedAt: 1, score: 2 }, pinned: 5 }),
      request(6, "threads.open", { tags: ["a"], pinned: true }),
      { await: { exits: [1, 2, 3, 4, 5, 6] } },
    ],
    // `withDecodingDefault` and `withDecodingDefaultKey` with fixed defaults, as t3code writes them.
    decodingDefault: [
      request(1, "threads.settings", {}),
      request(2, "threads.settings", {
        archived: null,
        label: null,
        retries: 3,
        refreshEvery: null,
        note: null,
      }),
      request(3, "threads.settings", { archived: true, label: "work", refreshEvery: 5000 }),
      { await: { exits: [1, 2, 3] } },
    ],
    // `Schema.Never` inside null, an array or a record, as Amberite mirrors Rust's `Option<Never>`.
    never: [
      request(1, "accounts.unused", { os: null, passkeys: [], organizations: {} }),
      { await: { exits: [1] } },
    ],
    // `Schema.ObjectKeyword` takes any JSON array or object and passes it through unchanged.
    objectKeyword: [
      request(1, "servers.status", { description: "A server", extra: {} }),
      request(2, "servers.status", {
        description: { text: "A", extra: [{ bold: true }] },
        extra: [],
      }),
      request(3, "servers.status", { extra: { nested: { deep: [1, "two", null] } } }),
      { await: { exits: [1, 2, 3] } },
    ],
    // A custom declaration crosses as the JSON form its `toCodecJson` annotation gives.
    declaredJson: [
      request(1, "tags.stored", { tags: ["a", "b"] }),
      request(2, "tags.stored", { tags: [] }),
      { await: { exits: [1, 2] } },
    ],
    // Members that differ only by a check: Rust must decode the member Effect picks.
    unionChecks: [
      request(1, "codes.classify", { code: "ab" }),
      request(2, "codes.classify", { code: "abcd" }),
      { await: { exits: [1, 2] } },
    ],
    interrupt: [
      request(1, "todos.feed", {}),
      { await: { messages: 1 } },
      { send: { _tag: "Interrupt", requestId: 1 } },
      { await: { exits: [1] } },
    ],
  } as const;

  for (const serialization of ["json", "ndjson"] as const) {
    describe(serialization, () => {
      let effect: Awaited<ReturnType<typeof start>>;
      let rust: Awaited<ReturnType<typeof start>>;
      beforeAll(async () => {
        [effect, rust] = await Promise.all([
          start(process.execPath, [join(workspace, "rpc", "server.ts"), serialization]),
          start(rustBinary, ["serve", serialization]),
        ]);
      }, 60_000);
      afterAll(() => {
        effect?.stop();
        rust?.stop();
      });

      it("a group with an RPC Rust cannot make: Rust calls the rest, and serves none", async () => {
        const expected = await runMixedCalls(effect.port, serialization);
        const lines = execFileSync(rustBinary, ["mixed", String(effect.port), serialization], {
          encoding: "utf8",
        })
          .trim()
          .split("\n")
          .map((line) => JSON.parse(line) as Record<string, unknown>);
        expect(expected.map((line) => Object.keys(line).sort().join())).toEqual([
          "call,ok",
          "call,failure",
        ]);
        expect(lines.slice(0, -1)).toEqual(expected);
        expect(lines.at(-1)).toEqual({
          build:
            "RpcServer for group `MixedRpcs` cannot serve RPCs Rust cannot make: `mixed.rename` (the payload of RPC `mixed.rename` uses `NonBlank`, which uses a JavaScript filter function; Rust cannot run it. Fix: use Effect's built-in checks (Schema.isMinLength, Schema.isPattern, ...), or give the filter a `representation` annotation)",
        });
      });

      for (const transport of ["websocket", "http"] as const) {
        it(`Effect's client gets the same from the Rust server over ${transport}`, async () => {
          const expected = await runCalls(effect.port, transport, serialization);
          expect(expected.map((line) => Object.keys(line).sort().join())).toContain(
            "call,failure,items",
          );
          expect(await runCalls(rust.port, transport, serialization)).toEqual(expected);
        });

        it(`the Rust client gets what Effect's client gets over ${transport}`, async () => {
          const expected = await runCalls(effect.port, transport, serialization);
          expect(rustCalls(effect.port, transport, serialization)).toEqual(expected);
        });

        for (const [name, steps] of Object.entries(frameCases)) {
          it.skipIf(name === "interrupt" && transport === "http")(
            `both servers send the same ${name} messages over ${transport}`,
            async () => {
              const options = { transport, serialization, autoAck: true } as const;
              const [fromEffect, fromRust] = await Promise.all([
                runCase(steps, { ...options, port: effect.port }),
                runCase(steps, { ...options, port: rust.port }),
              ]);
              const comparison = compare(fromEffect, fromRust, serialization, "");
              expect(comparison.diff).toEqual([]);
              expect(JSON.stringify(fromEffect)).not.toContain("timed out");
            },
          );
        }

        // Each server words the schema issue in its own Die; everything else must match.
        it(`both servers reject the payloads Effect rejects over ${transport}`, async () => {
          const steps = [
            request(1, "todos.get", { id: "not-a-uuid" }),
            request(2, "todos.create", { title: "Write docs", tags: [5] }),
            request(3, "todos.list", { type: "someday" }),
            request(4, "server.getConfig", null),
            // A fallback stands in for a value that fails, never for a missing required key.
            request(5, "threads.open", { opens: null }),
            // `withDecodingDefaultKey` fills a missing key only; `null` goes to the schema.
            request(6, "threads.settings", { retries: null }),
            // `Schema.Never` takes no value, alone or inside null, an array or a record.
            request(7, "accounts.unused", { os: 1, passkeys: [], organizations: {} }),
            request(8, "accounts.unused", { os: null, passkeys: [1], organizations: {} }),
            request(9, "accounts.unused", { os: null, passkeys: [], organizations: { a: 1 } }),
            request(10, "accounts.never", {}),
            // `Schema.ObjectKeyword` takes no string, number, boolean or null.
            request(11, "servers.status", { extra: "text" }),
            request(12, "servers.status", { extra: null }),
            request(13, "servers.status", { description: 5, extra: {} }),
            // The declared JSON form of a custom declaration decides what it takes.
            request(14, "tags.stored", { tags: [1] }),
            request(15, "tags.stored", { tags: "a" }),
            // A part that is no struct still checks what it holds.
            request(16, "codes.tags", ["code-x"]),
            request(17, "servers.raw", "text"),
            { await: { exits: [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17] } },
          ];
          const options = { transport, serialization, autoAck: true } as const;
          const [fromEffect, fromRust] = await Promise.all([
            runCase(steps, { ...options, port: effect.port }),
            runCase(steps, { ...options, port: rust.port }),
          ]);
          const exits = (windows: typeof fromEffect) =>
            windows
              .flatMap((window) => canonicalWindow(window, serialization, ""))
              .filter((frame) => frame.includes('"Exit"'))
              .map((frame) =>
                frame.replace(/("defect":)("(?:[^"\\]|\\.)*"|\{[^}]*\})/g, '$1"<issue>"'),
              )
              .sort();
          expect(exits(fromEffect)).toHaveLength(17);
          expect(exits(fromEffect).every((exit) => exit.includes('"Die"'))).toBe(true);
          expect(exits(fromRust)).toEqual(exits(fromEffect));
          // Refused as a payload, before the handler runs: a handler that echoes the bad id would
          // also die, but only when its answer fails to encode.
          const rustFrames = fromRust.flatMap((window) => window.received).join("\n");
          expect(rustFrames).not.toContain("Failed to encode");
        });
      }
    });
  }
});

describe("a name Rust cannot make imports, and fails where it is used", () => {
  const source = readFileSync(join(workspace, "crates/unusable/src/lib.rs"), "utf8");
  const lineOf = (feature: string) =>
    source.split("\n").findIndex((line) => line.includes(`feature = "${feature}"`)) + 2;
  const filterFix =
    "fix: use Effect's built-in checks (Schema.isMinLength, Schema.isPattern, ...), or give the filter a `representation` annotation";
  const clash = [
    "cannot be used in Rust: the RPCs `todos.get` and `todos_get` both need the Rust type `TodosGet`",
    "fix: rename one of the tags",
  ] as const;
  const renameRpc = [
    "`MixedRename` from `@acme/contracts/src/rpc.ts` cannot be used in Rust: the payload of RPC `mixed.rename` uses `NonBlank`, which uses a JavaScript filter function; Rust cannot run it",
    filterFix,
  ] as const;
  // Each use, the message at it, and the fix rustc notes under it.
  const cases: ReadonlyArray<readonly [string, string, string | undefined]> = [
    [
      "filter",
      "`NonBlank` from `@acme/contracts/src/todos.ts` cannot be used in Rust: it uses a JavaScript filter function; Rust cannot run it",
      filterFix,
    ],
    [
      "reference",
      "`Rename` from `@acme/contracts/src/rpc.ts` cannot be used in Rust: it uses `NonBlank`, which uses a JavaScript filter function; Rust cannot run it",
      filterFix,
    ],
    [
      "function",
      "`slugify` from `@acme/contracts/src/todos.ts` cannot be used in Rust: it is a function, and functions never cross to Rust",
      "fix: write it in Rust, or import a schema or constant instead",
    ],
    [
      "constant",
      "`TODO_DEFAULTS` from `@acme/contracts/src/todos.ts` cannot be used in Rust: it is a constant Rust cannot type: `null` has no Rust constant",
      undefined,
    ],
    [
      "catch_decoding",
      "`IssueTags` from `@acme/contracts/src/rpc.ts` cannot be used in Rust: it uses `catchDecoding` with a fallback that reads its argument",
      "fix: write the fallback as `() => Effect.succeedSome(<value>)`, or remove catchDecoding",
    ],
    [
      "decoding_default",
      "`OpenedAt` from `@acme/contracts/src/rpc.ts` cannot be used in Rust: it uses a decoding default that runs an effect, so it may change or need services",
      "fix: write the default as `Effect.succeed(<value>)`",
    ],
    [
      "checked_fallback",
      "`CheckedFallback` from `@acme/contracts/src/rpc.ts` cannot be used in Rust: it uses `.check` after `catchDecoding`, and the document Rust reads keeps only the checks before it",
      "fix: put `.check` before `catchDecoding`",
    ],
    [
      "declaration",
      "`GuardedTags` from `@acme/contracts/src/rpc.ts` cannot be used in Rust: it encodes through a custom declaration (`Schema.declare`) with no JSON form, so Rust cannot know its wire form",
      "fix: give it a `toCodecJson` annotation, or encode it with Schema's built-in transformations",
    ],
    [
      "rpc_filter",
      "`TodosRename` from `@acme/contracts/src/rpc.ts` cannot be used in Rust: the payload of RPC `todos.rename` uses `NonBlank`, which uses a JavaScript filter function; Rust cannot run it",
      filterFix,
    ],
    [
      "rpc_client_middleware",
      "`TodosPing` from `@acme/contracts/src/rpc.ts` cannot be used in Rust: RPC `todos.ping` uses the middleware `acme/ClientToken`, which every client must run, and a Rust client cannot run TypeScript middleware",
      "fix: drop `requiredForClient` and send what it adds as headers",
    ],
    [
      "rpc_defect",
      "`TodosPing` from `@acme/contracts/src/rpc.ts` cannot be used in Rust: RPC `todos.ping` has a defect schema whose encoded side is not any JSON value, and a Rust defect can be any JSON value",
      "fix: remove its `defect` option, or use `Schema.Defect()`",
    ],
    ["rpc_handler", ...renameRpc],
    ["rpc_call", ...renameRpc],
    ["group_rpc", `\`TodosGet\` from \`@acme/contracts/src/rpc.ts\` ${clash[0]}`, clash[1]],
    [
      "http_endpoint",
      "`Bump` from `@acme/contracts/src/shop.ts` cannot be used in Rust: endpoint `bump` declares several successes, and rsfx imports one",
      "fix: declare one success",
    ],
    [
      "http_serve",
      "`TallyApi` from `@acme/contracts/src/shop.ts` cannot be served from Rust: endpoint `bump` declares several successes, and rsfx imports one",
      "fix: declare one success",
    ],
    [
      "http_clash",
      [
        "`ClashingApi` from `@acme/contracts/src/shop.ts` cannot be served from Rust:",
        "the groups `foo-bar`, `foo_bar` all need the Rust module `foo_bar`. Fix: rename all but one of them;",
        "the group `!!!` has no Rust module name. Fix: give the group a name with a letter in it;",
        "the endpoint `new` would be the method `new`, which the client's constructor has. Fix: rename the endpoint;",
        "the endpoint `client` would be the Rust type `Client`, which Rust cannot use. Fix: rename the endpoint;",
        "the endpoints `x-y`, `x_y` all need the Rust name `XY`. Fix: rename all but one of them;",
        "endpoint `file` has the path segment `:id.json`, and rsfx matches a parameter or `*` only as a whole segment. Fix: give the parameter a segment of its own, such as `/:id`;",
        "endpoint `vendor` takes its payload as `application/vnd.acme+json`, and rsfx sends and accepts `application/json` only. Fix: drop the `contentType` option;",
        'endpoint `garbled` declares the content type "text/plain\\nx-injected: 1", which holds a character no header can carry. Fix: use only visible ASCII in `contentType`;',
        "endpoint `greet` gives its `WithHeaders` an encoding apart from its body's, so Effect's server sends `application/json` and its client reads `text/plain`. Fix: set the encoding on the body;",
        "endpoint `problem` declares several errors tagged `Problem`, so Rust cannot tell them apart",
      ].join(" "),
      "fix: give each error its own `_tag`",
    ],
  ];
  interface Diagnostic {
    readonly level: string;
    readonly message: string;
    readonly spans: ReadonlyArray<{ file_name: string; line_start: number; is_primary: boolean }>;
    readonly children: ReadonlyArray<{ message: string }>;
  }
  const errors = (features: ReadonlyArray<string>) => {
    const check = cargo([
      "check",
      "-p",
      "unusable",
      ...features.flatMap((feature) => ["--features", feature]),
      "--message-format",
      "json",
    ]);
    return {
      status: check.status,
      errors: check.stdout
        .split("\n")
        .filter((line) => line.startsWith("{"))
        .map((line) => JSON.parse(line) as { reason: string; message?: Diagnostic })
        .flatMap((line) => (line.reason === "compiler-message" ? [line.message!] : []))
        .filter((message) => message.level === "error"),
    };
  };

  it("importing every one of them compiles", () => {
    expect(errors([])).toEqual({ status: 0, errors: [] });
  }, 300_000);

  it.each(cases)(
    "%s",
    (feature, message, fix) => {
      const { status, errors: found } = errors([feature]);
      expect(status).not.toBe(0);
      for (const error of found) {
        const primary = error.spans.find((span) => span.is_primary);
        expect(primary?.file_name).toMatch(/unusable[\\/]src[\\/]lib\.rs$/);
        expect(primary?.line_start).toBe(lineOf(feature));
      }
      const ours = found.find((error) => error.message === message);
      expect(ours?.message).toBe(message);
      expect(ours?.children.find((child) => child.message.startsWith("fix: "))?.message).toBe(fix);
    },
    300_000,
  );
});

describe("a typo or a missing dependency fails at the import line", () => {
  const source = readFileSync(join(workspace, "crates/import-errors/src/lib.rs"), "utf8");
  const lineOf = (feature: string) =>
    source.split("\n").findIndex((line) => line.includes(`feature = "${feature}"`)) + 2;
  const cases: ReadonlyArray<readonly [string, string]> = [
    ["unknown_name", "`Todos` is not exported by `@acme/contracts/todos`; its exports are"],
    [
      "unknown_subpath",
      "`@acme/contracts` has no export `./users`; its exports are ., ./hosts, ./ids, ./presence, ./shop, ./strict, ./todos. Fix:",
    ],
    [
      "no_typescript",
      "`effect` exports no TypeScript source, so it holds no contracts to import. Fix:",
    ],
    [
      "unresolvable",
      "cannot find the package `@acme/nope`: no `node_modules` above the importing crate links it, and no workspace package has that name. Fix:",
    ],
    ["missing_file", "cannot find `../../contracts/src/nope.ts` from"],
    ["not_reached", "`scratch.ts` is not reached by any export of `@acme/contracts`"],
    [
      "missing_home",
      "`PresenceCard` lives in the Rust crate `engine`. Fix: add `engine` to [dependencies] in",
    ],
    [
      "name_clash",
      "`gate` cannot be used in Rust: the exports `Gate` and `gate` both need the Rust name `Gate`. Fix: rename one of them",
    ],
  ];
  it.each(cases)(
    "%s",
    (feature, message) => {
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
      expect(errors[0]).toMatch(
        new RegExp(`import-errors[\\\\/]src[\\\\/]lib\\.rs:${lineOf(feature)}:`),
      );
      expect(errors[0]).toContain(message);
    },
    300_000,
  );
});

describe("cargo rebuilds the rsfx crate only when TypeScript changes", () => {
  const verbose = () => {
    const build = cargo(["build", "-v", ...fixtures]);
    expect(build.status, build.stderr).toBe(0);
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
      cargo(["build", ...fixtures]);
    }
  };

  it("is Fresh on a no-op build", () => {
    expect(verbose()).toMatch(/Fresh rs-effx v/);
  }, 300_000);

  it("is Fresh after an edit to unrelated Rust", () => {
    edit(
      "crates/todo-store/src/lib.rs",
      (text) => `${text}\n// an unrelated edit\n`,
      () => {
        const log = verbose();
        expect(log).toMatch(/Fresh rs-effx v/);
        expect(log).toMatch(/Compiling todo-store/);
      },
    );
  }, 300_000);

  it("regenerates when the imported TypeScript changes", () => {
    const generated = join(workspace, "target/rsfx/@acme/contracts/src/ids.rs");
    edit(
      "contracts/src/ids.ts",
      (text) =>
        `${text}\nexport const ProjectId = Schema.String.pipe(Schema.brand("ProjectId"));\n`,
      () => {
        // Another test file's build in this target dir may take the lock first and regenerate
        // `rsfx` itself, so the generated file, not cargo's log, shows the regeneration.
        const log = verbose();
        expect(log).not.toMatch(/Compiling rsfx-core v/);
        expect(readFileSync(generated, "utf8")).toContain("pub struct ProjectId(");
      },
    );
    expect(readFileSync(generated, "utf8")).not.toContain("ProjectId");
  }, 300_000);
});

describe("a package imported after a build", () => {
  it("generates on the next", () => {
    const crate = join(workspace, "crates", "late-import");
    // A name no earlier run asked for: a package installed without a lockfile change is found
    // only by a request.
    const name = `extra-${Date.now()}`;
    const extra = join(workspace, "node_modules", "@acme", name);
    const lock = readFileSync(join(workspace, "Cargo.lock"), "utf8");
    mkdirSync(join(crate, "src"), { recursive: true });
    writeFileSync(
      join(crate, "Cargo.toml"),
      '[package]\nname = "late-import"\nversion = "0.1.0"\nedition.workspace = true\npublish.workspace = true\n\n[dependencies]\nrs-effx.workspace = true\n',
    );
    const body = `pub fn extra_max() -> i64 {\n    import!({ EXTRA_MAX } from "@acme/${name}");\n    EXTRA_MAX\n}\n`;
    writeFileSync(join(crate, "src", "lib.rs"), body);
    try {
      // Built once without the import; then the package is installed and imported.
      writeFileSync(join(crate, "src", "lib.rs"), "");
      expect(cargo(["check", "-p", "late-import"]).status).toBe(0);
      mkdirSync(join(extra, "src"), { recursive: true });
      writeFileSync(
        join(extra, "package.json"),
        `{ "name": "@acme/${name}", "type": "module", "exports": { ".": "./src/index.ts" } }\n`,
      );
      writeFileSync(join(extra, "src", "index.ts"), "export const EXTRA_MAX = 5;\n");
      writeFileSync(join(crate, "src", "lib.rs"), `use rsfx::import;\n\n${body}`);
      const first = cargo(["check", "-p", "late-import", "--message-format", "short"]);
      expect(first.status).not.toBe(0);
      expect(first.stderr).toContain(
        `\`@acme/${name}\` is new to rsfx, which generates it on the next build. Fix: build again`,
      );
      const second = cargo(["check", "-p", "late-import"]);
      expect(second.stderr).not.toContain("error");
      expect(second.status).toBe(0);
    } finally {
      rmSync(crate, { recursive: true, force: true });
      rmSync(extra, { recursive: true, force: true });
      writeFileSync(join(workspace, "Cargo.lock"), lock);
    }
  }, 600_000);
  it("generates on the next for a path dependency outside the workspace folder", () => {
    // Cargo runs rustc for it from its own folder, not the workspace root.
    const name = `outside-${Date.now()}`;
    const outside = join(workspace, "..", name);
    const crate = join(workspace, "crates", "uses-outside");
    const lock = readFileSync(join(workspace, "Cargo.lock"), "utf8");
    try {
      mkdirSync(join(outside, "src"), { recursive: true });
      writeFileSync(
        join(outside, "Cargo.toml"),
        '[package]\nname = "outside-import"\nversion = "0.1.0"\nedition = "2024"\npublish = false\n\n[dependencies]\nrs-effx = { path = "../../packages/effect" }\n',
      );
      writeFileSync(
        join(outside, "src", "lib.rs"),
        `pub fn extra_max() -> i64 {\n    rsfx::import!({ EXTRA_MAX } from "@acme/${name}");\n    EXTRA_MAX\n}\n`,
      );
      const extra = join(outside, "node_modules", "@acme", name);
      mkdirSync(join(extra, "src"), { recursive: true });
      writeFileSync(
        join(extra, "package.json"),
        `{ "name": "@acme/${name}", "type": "module", "exports": { ".": "./src/index.ts" } }\n`,
      );
      writeFileSync(join(extra, "src", "index.ts"), "export const EXTRA_MAX = 5;\n");
      mkdirSync(join(crate, "src"), { recursive: true });
      writeFileSync(
        join(crate, "Cargo.toml"),
        `[package]\nname = "uses-outside"\nversion = "0.1.0"\nedition.workspace = true\npublish.workspace = true\n\n[dependencies]\noutside-import = { path = "../../../${name}" }\n`,
      );
      writeFileSync(
        join(crate, "src", "lib.rs"),
        "pub fn max() -> i64 {\n    outside_import::extra_max()\n}\n",
      );
      const first = cargo(["check", "-p", "uses-outside", "--message-format", "short"]);
      expect(first.stderr).toContain(
        `\`@acme/${name}\` is new to rsfx, which generates it on the next build. Fix: build again`,
      );
      const second = cargo(["check", "-p", "uses-outside"]);
      expect(second.stderr).not.toContain("error");
      expect(second.status).toBe(0);
    } finally {
      rmSync(crate, { recursive: true, force: true });
      rmSync(outside, { recursive: true, force: true });
      writeFileSync(join(workspace, "Cargo.lock"), lock);
    }
  }, 600_000);
});

describe("code held by a crate that is not a library", () => {
  /** Writes each `crates/<package>` file, and removes the packages when `run` ends. */
  const withPackages = (files: Record<string, string>, run: () => void) => {
    const lock = readFileSync(join(workspace, "Cargo.lock"), "utf8");
    const packages = new Set(Object.keys(files).map((path) => path.split("/")[0]!));
    try {
      for (const [path, content] of Object.entries(files)) {
        mkdirSync(join(workspace, "crates", path, ".."), { recursive: true });
        writeFileSync(join(workspace, "crates", path), content);
      }
      run();
    } finally {
      for (const name of packages)
        rmSync(join(workspace, "crates", name), { recursive: true, force: true });
      writeFileSync(join(workspace, "Cargo.lock"), lock);
    }
  };
  const manifest = (name: string, dependencies = "") =>
    `[package]\nname = "${name}"\nversion = "0.1.0"\nedition.workspace = true\npublish.workspace = true\n\n[dependencies]\nrs-effx.workspace = true\nserde.workspace = true\n${dependencies}`;
  // A Rust type of the package's own library, which its contract holds.
  const ownType = (name: string) =>
    `#[derive(Clone, Debug, PartialEq, rsfx::schema::Schema, serde::Serialize, serde::Deserialize)]\n#[serde(transparent)]\npub struct ${name}(pub String);\n`;
  const contract = (crate: string, type: string, items: Record<string, string>) =>
    `import * as Schema from "effect/Schema";\n\nexport const ${type} = Schema.String.annotate({ identifier: "${type}", "rsfx/rust": "${crate}::${type}" });\n` +
    Object.entries(items)
      .map(([name, fields]) => `export const ${name} = Schema.Struct({ ${fields} });\n`)
      .join("");
  const packageJson = (name: string) =>
    `{ "name": "${name}", "type": "module", "exports": { ".": "./contract.ts" } }\n`;
  // A new package's first build asks rsfx for it, and the next one plans it.
  const build = (args: ReadonlyArray<string>) => {
    const first = cargo(args);
    return first.status === 0 ? first : cargo(args);
  };

  it("a binary beside a library of its name, tests of one name in two packages, and a library named apart from its package each use their own", () => {
    const test = (item: string, type: string) =>
      `rsfx::import!({ ${item}, ${type} as Own } from "./contract.ts");\n\n#[test]\nfn holds_its_own_code() {\n    let value = ${item} { own: Own("x".into()) };\n    assert_eq!(rsfx::schema::encode(&value).unwrap().to_string(), r#"{"own":"x"}"#);\n}\n`;
    withPackages(
      {
        "held-a/Cargo.toml": manifest("held-a"),
        "held-a/package.json": packageJson("held-a"),
        "held-a/contract.ts": contract("held_a", "Weight", {
          Parcel: "own: Weight",
          Pallet: "own: Weight",
        }),
        "held-a/src/lib.rs": ownType("Weight"),
        // Tauri's shape: the binary's `::held_a` is the library, not itself.
        "held-a/src/main.rs": `rsfx::import!({ Parcel } from "./contract.ts");\n\nfn main() {\n    let parcel = Parcel { own: held_a::Weight("x".into()) };\n    println!("{}", rsfx::schema::encode(&parcel).unwrap());\n}\n`,
        "held-a/tests/held.rs": test("Pallet", "Weight"),
        // Its tests depend on it as `held-b`, and it imports its own type.
        "held-b/Cargo.toml": `${manifest("held-b")}\n[lib]\nname = "held_b_core"\n`,
        "held-b/package.json": packageJson("held-b"),
        "held-b/contract.ts": contract("held_b_core", "Volume", { Bin: "own: Volume" }),
        "held-b/src/lib.rs": `${ownType("Volume")}\nrsfx::import!({ Volume as Space } from "./contract.ts");\n\npub fn space() -> Space {\n    Volume("x".into())\n}\n`,
        "held-b/tests/held.rs": test("Bin", "Volume"),
      },
      () => {
        const result = build(["test", "-p", "held-a", "-p", "held-b"]);
        expect(result.stderr).not.toContain("error");
        expect(result.status).toBe(0);
        const binary = join(workspace, "target", "debug", `held-a${exe}`);
        expect(execFileSync(binary, { encoding: "utf8" }).trim()).toBe('{"own":"x"}');
      },
    );
  }, 600_000);

  it("a contract names a type of rsfx, whose package is rs-effx", () => {
    withPackages(
      {
        "rsfx-type/Cargo.toml": manifest("rsfx-type"),
        "rsfx-type/package.json": packageJson("rsfx-type"),
        "rsfx-type/contract.ts": contract("rsfx::schema", "DateTimeUtc", {
          Stamp: "at: DateTimeUtc",
        }),
        "rsfx-type/src/lib.rs": `rsfx::import!({ Stamp, DateTimeUtc } from "./contract.ts");\n\npub fn stamp(at: DateTimeUtc) -> Stamp {\n    Stamp { at }\n}\n`,
      },
      () => {
        const result = build(["check", "-p", "rsfx-type"]);
        expect(result.stderr).not.toContain("error");
        expect(result.status).toBe(0);
      },
    );
  }, 600_000);

  it("a library that stops importing gives up the code it held on the next build", () => {
    withPackages(
      {
        "stale/Cargo.toml": manifest("stale"),
        "stale/package.json": packageJson("stale"),
        "stale/contract.ts": contract("stale", "Grade", {
          Inner: "own: Grade",
          Outer: "inner: Inner",
        }),
        "stale/src/lib.rs": `${ownType("Grade")}\nrsfx::import!({ Inner } from "./contract.ts");\n\npub fn inner() -> Inner {\n    Inner { own: Grade("x".into()) }\n}\n`,
        // `Outer` lives in the binary of the library's name, and its code names `Inner`, which the
        // library holds.
        "stale/src/main.rs": `rsfx::import!({ Outer } from "./contract.ts");\n\nfn main() {\n    let _: Option<Outer> = None;\n}\n`,
      },
      () => {
        expect(build(["build", "-p", "stale"]).status).toBe(0);
        // The library stops importing, so it holds `Inner` no longer: the binary holds both.
        writeFileSync(join(workspace, "crates", "stale", "src", "lib.rs"), ownType("Grade"));
        const first = cargo(["build", "-p", "stale", "--message-format", "short"]);
        expect(first.status).not.toBe(0);
        expect(first.stderr).toContain(
          "has no `import!` now to bring the Rust code `stale` holds, which rsfx plans for again on the next build. Fix: build again",
        );
        const second = cargo(["build", "-p", "stale"]);
        expect(second.stderr).not.toContain("error");
        expect(second.status).toBe(0);
      },
    );
  }, 600_000);

  it("a library that lists itself as a dev-dependency runs unit tests on the code it holds", () => {
    const tests = `#[cfg(test)]\nmod tests {\n    #[test]\n    fn holds_its_own_code() {\n        assert!(cfg!(feature = "testing"));\n        let mark = super::Mark { own: super::Grade("x".into()) };\n        assert_eq!(rsfx::schema::encode(&mark).unwrap().to_string(), r#"{"own":"x"}"#);\n    }\n}\n`;
    withPackages(
      {
        // Its unit tests turn on its own `testing` feature, as Amberite's `sharing-client` does.
        "self-dev/Cargo.toml": `${manifest("self-dev")}\n[features]\ntesting = []\n\n[dev-dependencies]\nself-dev = { path = ".", features = ["testing"] }\n`,
        "self-dev/package.json": packageJson("self-dev"),
        "self-dev/contract.ts": contract("self_dev", "Grade", { Mark: "own: Grade" }),
        "self-dev/src/lib.rs": `rsfx::import!({ Mark } from "./contract.ts");\n\n${ownType("Grade")}\n${tests}`,
      },
      () => {
        const result = build(["test", "-p", "self-dev", "--lib"]);
        expect(result.stderr).not.toContain("error");
        expect(result.status).toBe(0);
      },
    );
  }, 600_000);
});

describe("a user crate depends on rsfx alone", () => {
  it("even when its name looks like one of rsfx's own crates", () => {
    const crate = join(workspace, "crates", "rsfx-app");
    const lock = readFileSync(join(workspace, "Cargo.lock"), "utf8");
    mkdirSync(join(crate, "src"), { recursive: true });
    writeFileSync(
      join(crate, "Cargo.toml"),
      '[package]\nname = "rsfx-app"\nversion = "0.1.0"\nedition.workspace = true\npublish.workspace = true\n\n[dependencies]\nrs-effx.workspace = true\nserde.workspace = true\n',
    );
    writeFileSync(
      join(crate, "src", "lib.rs"),
      [
        "use rsfx::import;",
        "use rsfx::rpc::rpc;",
        "use serde::{Deserialize, Serialize};",
        "",
        'import!({ Todo, TodoNotFound } from "@acme/contracts/todos");',
        "",
        '#[rpc(tag = "todos.first", success = Todo, error = TodoNotFound)]',
        "#[derive(Serialize, Deserialize)]",
        "pub struct First {}",
        "",
      ].join("\n"),
    );
    try {
      const check = cargo(["check", "-p", "rsfx-app"]);
      expect(check.stderr).not.toContain("error");
      expect(check.status).toBe(0);
    } finally {
      rmSync(crate, { recursive: true, force: true });
      writeFileSync(join(workspace, "Cargo.lock"), lock);
    }
  }, 600_000);
});

describe("RustProgram runs the Rust server as an app's test would", () => {
  const todoRpc = RustProgram.make({
    command: join(workspace, "target", "debug", `todo-rpc${exe}`),
    args: ["serve", "json"],
  });
  const run = <A, E>(effect: Effect.Effect<A, E, NodeServices.NodeServices | Scope.Scope>) =>
    Effect.runPromise(effect.pipe(Effect.scoped, Effect.provide(NodeServices.layer)));

  it("Effect's client gets what it gets over a plain socket", () =>
    run(
      Effect.gen(function* () {
        const program = yield* todoRpc;
        const client = yield* program.client(TodoRpcGroup);
        const lines = yield* Effect.forEach(calls(client, true), (call) => call());
        const port = Number((yield* program.address).split(":").pop());
        expect(lines).toEqual(yield* Effect.promise(() => runCalls(port, "websocket", "json")));
      }),
    ));

  it("stop waits until shutdown_signal has stopped the server and its handlers", () =>
    run(
      Effect.gen(function* () {
        const program = yield* todoRpc;
        const client = yield* program.client(TodoRpcGroup);
        const feeding = yield* Deferred.make<void>();
        // An endless stream: only the server stopping ends it.
        const feed = Stream.runForEach(client["todos.feed"]({}), () =>
          Deferred.succeed(feeding, undefined),
        );
        yield* Effect.forkScoped(RpcClient.withHeaders(feed, { "x-user": "ann" }));
        yield* Deferred.await(feeding);
        yield* program.stop;
        expect(yield* program.output).toContain('{"cleaned":"feed"}');
      }),
    ));
});
