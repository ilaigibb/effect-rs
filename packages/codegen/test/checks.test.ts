// Rust's schema parser against real Effect: for each schema and JSON text, Rust takes the value
// exactly when Effect's `toCodecJson` codec does, decoding what arrives and encoding what Rust
// sends. A decoded value reaches serde as Effect's decoded value encodes again. The text is the
// same on both sides, so `1.0` and `-0` reach Rust as written. Then each schema's generated Rust
// type decodes the same text through serde and writes it back, which must match Effect too.

import { execFileSync, spawnSync } from "node:child_process";
import { copyFileSync, existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { Effect, Exit, Schema, type SchemaAST } from "effect";
import { describe, expect, it } from "vite-plus/test";
import { toExport } from "../src/codegen/document.ts";

const root = resolve(import.meta.dirname, "../../..");

interface Case {
  readonly schema: Schema.Top;
  readonly json: string;
  readonly encode?: boolean;
}

const text = (check: SchemaAST.Check<string>, ...values: Array<string>): Array<Case> =>
  values.map((value) => ({
    schema: Schema.String.check(check),
    json: JSON.stringify(value),
  }));

const StoredTags = Schema.Array(Schema.String.check(Schema.isMinLength(1))).pipe(
  Schema.catchDecoding(() => Effect.succeedSome([])),
);
const Pinned = Schema.Struct({
  pinned: Schema.optionalKey(Schema.Boolean.pipe(Schema.catchDecoding(() => Effect.succeedNone))),
});
const Note = Schema.Struct({
  note: Schema.optionalKey(
    Schema.String.check(Schema.isMinLength(2)).pipe(Schema.catchDecoding(() => Effect.succeedNone)),
  ),
});
const Defaulted = Schema.String.pipe(Schema.withDecodingDefault(Effect.succeed("d")));
const LenientOpens = Schema.NullOr(Schema.Struct({ openedAt: Schema.Finite })).pipe(
  Schema.catchDecoding(() => Effect.succeedSome(null)),
);

const NamedX = Schema.Struct({ x: Schema.String }).annotate({ identifier: "NamedX" });
class ClassX extends Schema.Class<ClassX>("ClassX")({ x: Schema.String }) {}

const cases: Record<string, ReadonlyArray<Case>> = {
  isBase64Url: text(Schema.isBase64Url(), "a", "abcde", "ab=", "abc", "ab==", "abcd"),
  isUppercased: text(Schema.isUppercased(), "é", "Ü1", "ABC", "ß"),
  isLowercased: text(Schema.isLowercased(), "É", "ü1", "abc"),
  isCapitalized: text(Schema.isCapitalized(), "éa", "Éa", "1a"),
  isUncapitalized: text(Schema.isUncapitalized(), "Éa", "éa", "1A"),
  isUnique: [
    ...["[1, 1.0]", "[0, -0]", "[1e0, 2]", "[1, 2]"].map((json) => ({
      schema: Schema.Array(Schema.Number).check(Schema.isUnique()),
      json,
    })),
    ...['[{"a": 1}, {"a": 1.0}]', "[[1], [1.0]]", '[{"a": 1}, {"a": 2}]'].map((json) => ({
      schema: Schema.Array(Schema.Unknown).check(Schema.isUnique()),
      json,
    })),
  ],
  // 7 * 2^130 is an integer above u128's range.
  isMultipleOf: [String(7 * 2 ** 130), "1.4", "1.5", "2.1", String(2 ** 60)].map((json) => ({
    schema: Schema.Number.check(Schema.isMultipleOf(0.7)),
    json,
  })),
  isBetweenBigInt: ['"0"', '"1"', '"9"', '"10"'].map((json) => ({
    schema: Schema.BigInt.check(
      Schema.isBetweenBigInt({
        minimum: 0n,
        maximum: 10n,
        exclusiveMinimum: true,
        exclusiveMaximum: true,
      }),
    ),
    json,
  })),
  // `catchDecoding` stands in for a value that fails to decode; what Rust sends is still checked.
  catchDecoding: [
    { schema: StoredTags, json: '[""]', encode: true },
    { schema: StoredTags, json: "[1]", encode: true },
    { schema: StoredTags, json: '["a"]', encode: true },
    { schema: StoredTags, json: "[1]" },
    { schema: Pinned, json: '{"pinned": 5}', encode: true },
    { schema: Pinned, json: '{"pinned": 5}' },
    // A value that fails only a check decodes to the fallback, or leaves its key out.
    { schema: StoredTags, json: '[""]' },
    { schema: Note, json: '{"note": "x"}' },
    { schema: Note, json: '{"note": "xy"}' },
    { schema: LenientOpens, json: '{"openedAt": "NaN"}' },
  ],
  // A length check on bytes counts bytes, not base64 characters.
  Uint8Array: ['"AAAA"', '"AAAAAA=="'].flatMap((json) => [
    { schema: Schema.Uint8Array.check(Schema.isMaxLength(3)), json },
    { schema: Schema.Uint8Array.check(Schema.isMinLength(4)), json },
    { schema: Schema.Uint8Array.check(Schema.isBetweenLength(3, 3)), json },
  ]),
  // `withDecodingDefault` reads `null` as a missing key, unless the schema takes `null` itself.
  withDecodingDefault: [
    { schema: Schema.Struct({ a: Defaulted }), json: '{"a": null}' },
    {
      schema: Schema.Array(Schema.Struct({ a: Defaulted })).check(Schema.isUnique()),
      json: '[{"a": null}, {"a": "d"}]',
    },
    {
      schema: Schema.Struct({
        a: Schema.NullOr(Schema.String).pipe(Schema.withDecodingDefault(Effect.succeed("d"))),
      }),
      json: '{"a": null}',
    },
  ],
  // `withDecodingDefault` reads `null` as missing when the first member to take `null`, nested
  // unions included, is `undefined`: an Effect sender writes `undefined` as that `null`.
  defaultNullRule: [
    {
      schema: Schema.Struct({
        a: Schema.optional(Schema.String).pipe(Schema.withDecodingDefault(Effect.succeed("d"))),
      }),
      json: '{"a": null}',
    },
    {
      schema: Schema.Struct({
        a: Schema.UndefinedOr(Schema.String).pipe(Schema.withDecodingDefault(Effect.succeed("d"))),
      }),
      json: '{"a": null}',
    },
    {
      schema: Schema.Struct({
        a: Schema.Unknown.pipe(Schema.withDecodingDefault(Effect.succeed("d"))),
      }),
      json: '{"a": null}',
    },
    {
      schema: Schema.Struct({
        a: Schema.NullOr(Schema.Number)
          .check(Schema.isFinite())
          .pipe(Schema.withDecodingDefault(Effect.succeed(1))),
      }),
      json: '{"a": null}',
    },
    {
      schema: Schema.Struct({
        a: Schema.optional(Schema.String).pipe(Schema.withDecodingDefaultKey(Effect.succeed("d"))),
      }),
      json: '{"a": null}',
    },
  ],
  // A default decodes as a value does: its own missing keys fill.
  defaultDecodes: [
    {
      schema: Schema.Struct({
        s: Schema.Struct({
          x: Schema.String.pipe(Schema.withDecodingDefault(Effect.succeed("d"))),
        }).pipe(Schema.withDecodingDefault(Effect.succeed({}))),
      }),
      json: "{}",
    },
    {
      schema: Schema.Tuple([
        Schema.String.pipe(Schema.withDecodingDefaultKey(Effect.succeed("d"))),
      ]),
      json: "[]",
    },
  ],
  // A check added after a default sees the decoded value, the default included.
  checkAfterDefault: ['{"a": "x"}', '{"a": "xy"}', "{}", '{"a": null}'].map((json) => ({
    schema: Schema.Struct({
      a: Schema.String.pipe(Schema.withDecodingDefault(Effect.succeed("d"))).check(
        Schema.isMinLength(2),
      ),
    }),
    json,
  })),
  checkAfterOptionalDefault: ["{}", '{"a": "x"}', '{"a": null}'].map((json) => ({
    schema: Schema.Struct({
      a: Schema.optional(Schema.String)
        .pipe(Schema.withDecodingDefault(Effect.succeed("d")))
        .check(Schema.isMinLength(2)),
    }),
    json,
  })),
  // A missing key takes the default, a bad value the fallback.
  defaultThenCatch: ["{}", '{"a": null}', '{"a": 1}', '{"a": "x"}'].map((json) => ({
    schema: Schema.Struct({
      a: Schema.String.pipe(
        Schema.withDecodingDefault(Effect.succeed("d")),
        Schema.catchDecoding(() => Effect.succeedSome("c")),
      ),
    }),
    json,
  })),
  // Effect checks a declaration's type parameters in their encoded form first, so a
  // `catchDecoding` inside never sees a failure. A default inside still fills.
  catchInDeclaration: [
    {
      schema: Schema.Option(
        Schema.Struct({
          x: Schema.String.pipe(Schema.catchDecoding(() => Effect.succeedSome("f"))),
        }),
      ),
      json: '{"_tag": "Some", "value": {"x": 1}}',
    },
    {
      schema: Schema.Option(
        Schema.Struct({
          x: Schema.optionalKey(Schema.String.pipe(Schema.catchDecoding(() => Effect.succeedNone))),
        }),
      ),
      json: '{"_tag": "Some", "value": {"x": 1}}',
    },
    {
      schema: Schema.ReadonlySet(
        Schema.Struct({
          x: Schema.String.pipe(Schema.catchDecoding(() => Effect.succeedSome("f"))),
        }),
      ),
      json: '[{"x": 1}]',
    },
    {
      schema: Schema.Option(
        Schema.Struct({ x: Schema.String.pipe(Schema.withDecodingDefault(Effect.succeed("d"))) }),
      ),
      json: '{"_tag": "Some", "value": {"x": null}}',
    },
  ],
  // `Struct({})` takes any value but null and keeps it whole.
  emptyStruct: ['{"a": 1}', "[1]", '"text"', "null"].map((json) => ({
    schema: Schema.Struct({}),
    json,
  })),
  // Encoding checks a container's input, before excess keys are dropped.
  encodeChecks: [
    {
      schema: Schema.Struct({ a: Schema.String }).check(Schema.isMaxProperties(1)),
      json: '{"a": "ok", "extra": 1}',
      encode: true,
    },
  ],
  // A fallback of nothing inside a union leaves the key out, as Effect's union passes `missing` on.
  absentInUnion: [
    {
      schema: Schema.Struct({
        k: Schema.optional(Schema.Boolean.pipe(Schema.catchDecoding(() => Effect.succeedNone))),
      }),
      json: '{"k": null}',
    },
    {
      schema: Schema.Struct({
        k: Schema.optional(Schema.Boolean.pipe(Schema.catchDecoding(() => Effect.succeedNone))),
      }),
      json: '{"k": "x"}',
    },
  ],
  // Every index signature that matches a key runs, a declared key's too; the last one's value stays.
  indexSignatures: [
    {
      schema: Schema.StructWithRest(Schema.Struct({ a: Schema.String }), [
        Schema.Record(Schema.String, Schema.String.check(Schema.isMinLength(2))),
      ]),
      json: '{"a": "x"}',
    },
    {
      schema: Schema.StructWithRest(Schema.Struct({}), [
        Schema.Record(
          Schema.String,
          Schema.Number.pipe(Schema.catchDecoding(() => Effect.succeedSome(1))),
        ),
        Schema.Record(
          Schema.String,
          Schema.Number.pipe(Schema.catchDecoding(() => Effect.succeedSome(2))),
        ),
      ]),
      json: '{"k": "x"}',
    },
  ],
  // A union's checks see the member that matched: bytes for `Uint8Array`, a bigint for `BigInt`.
  unionChecks: [
    {
      schema: Schema.Union([Schema.Uint8Array, Schema.String]).check(Schema.isMaxLength(3)),
      json: '"AAAA"',
    },
    {
      schema: Schema.Union([Schema.String, Schema.BigInt]).check(Schema.isMaxLength(2)),
      json: '"12"',
    },
  ],
  // Effect compares bigints and dates by value, and writes them back in canonical form.
  canonical: [
    { schema: Schema.Array(Schema.BigInt).check(Schema.isUnique()), json: '["001", "1"]' },
    { schema: Schema.Array(Schema.BigInt).check(Schema.isUnique()), json: '["-0", "0"]' },
    { schema: Schema.Array(Schema.BigInt).check(Schema.isUnique()), json: '["1", "2"]' },
    { schema: Schema.BigInt, json: '"007"' },
    {
      schema: Schema.Array(Schema.DateTimeUtc).check(Schema.isUnique()),
      json: '["2020-01-01T00:00:00Z", "2020-01-01T00:00:00.000Z"]',
    },
    { schema: Schema.DateTimeUtc, json: '"2020-01-01T02:00:00+02:00"' },
    { schema: Schema.Literal(1n), json: '"01"' },
    { schema: Schema.Literal(1n), json: '"1"' },
  ],
  // Effect's JSON codec tries a union's bigint members first.
  unionOrder: [
    {
      schema: Schema.Union([
        Schema.String.check(Schema.isMaxLength(1)).pipe(
          Schema.catchDecoding(() => Effect.succeedSome("z")),
        ),
        Schema.BigInt,
      ]),
      json: '"12"',
    },
  ],
  // A `oneOf` union takes a value exactly one member accepts.
  oneOf: ['"a"', '""'].map((json) => ({
    schema: Schema.Union([Schema.String, Schema.String.check(Schema.isMinLength(1))], {
      mode: "oneOf",
    }),
    json,
  })),
  // An optional element may be missing before a rest.
  optionalElements: [
    {
      schema: Schema.TupleWithRest(Schema.Tuple([Schema.optionalKey(Schema.String)]), [
        Schema.Number,
      ]),
      json: "[]",
    },
  ],
  // `catchDecoding` around `optional(T)` never sees `null`: its `undefined` member takes it.
  catchAroundOptional: ['{"k": null}', '{"k": 1}', '{"k": "x"}', "{}"].flatMap((json) => [
    {
      schema: Schema.Struct({
        k: Schema.optional(Schema.String).pipe(
          Schema.catchDecoding(() => Effect.succeedSome("fallback")),
        ),
      }),
      json,
    },
    {
      schema: Schema.Struct({
        k: Schema.optional(
          Schema.String.pipe(Schema.catchDecoding(() => Effect.succeedSome("fallback"))),
        ),
      }),
      json,
    },
  ]),
  // `optional(T)` keeps a present `null` as `T`'s when `T` takes it, and as `undefined` otherwise.
  optionalNull: ['{"a": null}', "{}"].flatMap((json) =>
    [
      Schema.Unknown,
      Schema.Json,
      Schema.Null,
      Schema.NullOr(Schema.String),
      Schema.NullOr(Schema.Number).check(Schema.isFinite()),
      Schema.Union([Schema.Undefined, Schema.Null]),
    ].map((a) => ({ schema: Schema.Struct({ a: Schema.optional(a) }), json })),
  ),
  // A default's key is required once decoded, so a fallback of nothing fails as a missing key.
  defaultThenAbsent: [
    ...['{"a": 1}', '{"a": "x"}', "{}", '{"a": null}'].map((json) => ({
      schema: Schema.Struct({
        a: Schema.String.pipe(
          Schema.withDecodingDefault(Effect.succeed("d")),
          Schema.catchDecoding(() => Effect.succeedNone),
        ),
      }),
      json,
    })),
    ...["[1]", '["x"]', "[]"].map((json) => ({
      schema: Schema.Tuple([
        Schema.String.pipe(
          Schema.withDecodingDefaultKey(Effect.succeed("d")),
          Schema.catchDecoding(() => Effect.succeedNone),
        ),
      ]),
      json,
    })),
  ],
  // A default of `undefined` decodes to `undefined`.
  undefinedDefault: ["{}", '{"a": null}'].map((json) => ({
    schema: Schema.Struct({
      a: Schema.Undefined.pipe(Schema.withDecodingDefault(Effect.succeed(undefined))),
    }),
    json,
  })),
  // A node's checks see its decoded value: excess and unmatched keys dropped, fallbacks and
  // defaults applied.
  decodedChecks: [
    {
      schema: Schema.Struct({ a: Schema.String }).check(Schema.isMaxProperties(1)),
      json: '{"a": "ok", "extra": 1}',
    },
    {
      schema: Schema.Record(Schema.Literal("a"), Schema.String).check(Schema.isMaxProperties(1)),
      json: '{"a": "ok", "b": "x"}',
    },
    {
      schema: Schema.Struct({
        a: Schema.String,
        b: Schema.optionalKey(Schema.Number.pipe(Schema.catchDecoding(() => Effect.succeedNone))),
      }).check(Schema.isMaxProperties(1)),
      json: '{"a": "ok", "b": "x"}',
    },
    {
      schema: Schema.Struct({
        a: Schema.String.pipe(Schema.withDecodingDefaultKey(Effect.succeed("d"))),
      }).check(Schema.isMinProperties(1)),
      json: "{}",
    },
    {
      schema: Schema.Struct({
        a: Schema.String,
        b: Schema.String.pipe(Schema.withDecodingDefaultKey(Effect.succeed("d"))),
      }).check(Schema.isMaxProperties(2)),
      json: '{"a": "ok", "extra": 1}',
    },
    {
      schema: Schema.Array(
        Schema.String.check(Schema.isMinLength(1)).pipe(
          Schema.catchDecoding(() => Effect.succeedSome("x")),
        ),
      ).check(Schema.isUnique()),
      json: '["", "x"]',
    },
  ],
  // A named schema or class under `catchDecoding` stays the one type it is elsewhere.
  namedCatch: ['{"a": {"x": "a"}, "b": 1}', '{"a": {"x": "a"}, "b": {"x": "b"}}'].map((json) => ({
    schema: Schema.Struct({
      a: NamedX,
      b: NamedX.pipe(Schema.catchDecoding(() => Effect.succeedSome({ x: "f" }))),
    }),
    json,
  })),
  classCatch: ['{"a": {"x": "a"}, "b": 1}', '{"a": {"x": "a"}, "b": {"x": "b"}}'].map((json) => ({
    schema: Schema.Struct({
      a: ClassX,
      b: ClassX.pipe(Schema.catchDecoding(() => Effect.succeedSome(new ClassX({ x: "f" })))),
    }),
    json,
  })),
  // `NullOr(Null)` is `null`, and a union of nothing takes nothing, as `Never` does.
  emptyUnion: [
    { schema: Schema.Struct({ a: Schema.NullOr(Schema.Null) }), json: '{"a": null}' },
    { schema: Schema.Struct({ a: Schema.NullOr(Schema.Null) }), json: '{"a": 1}' },
    { schema: Schema.Struct({ a: Schema.Union([]) }), json: '{"a": 1}' },
    { schema: Schema.Union([]), json: "1" },
  ],
};

/** What a codec makes of a value: `undefined` when it rejects it, else the JSON text it hands on. */
type Outcome = string | undefined;

/** Whether Rust's parser takes each value, and what it hands serde. */
function rustTakes(all: ReadonlyArray<Case>): Array<Outcome> {
  const input = all.map(({ schema, json, encode }) => {
    const exported = toExport([{ name: "Checked", schema }]);
    const document = {
      representation: exported.representations[0],
      references: exported.references,
    };
    return JSON.stringify({ document, json, encode: encode === true });
  });
  const output = execFileSync(
    "cargo",
    ["run", "--quiet", "-p", "rsfx-core", "--example", "schema_fixtures", "--", "parse"],
    { cwd: root, input: input.join("\n") + "\n", encoding: "utf8" },
  );
  return output
    .trim()
    .split("\n")
    .map((line) => {
      const response = JSON.parse(line) as { ok?: boolean; value?: unknown };
      return response.ok === true ? JSON.stringify(response.value) : undefined;
    });
}

/** Whether Effect takes the value. A decoded value is encoded again, the form Rust hands serde. */
function effectTakes({ schema, json, encode }: Case): Outcome {
  const codec = Schema.toCodecJson(schema as Schema.Codec<unknown, unknown>);
  const value: unknown = JSON.parse(json);
  if (encode === true) {
    return Exit.isSuccess(Schema.encodeUnknownExit(codec)(value))
      ? JSON.stringify(value)
      : undefined;
  }
  return effectAnswers({ schema, json })[0];
}

/**
 * Effect's decode of a value, encoded again, and what Rust may write instead: Rust's `Option<T>`
 * leaves out a key Effect decoded as `undefined` (a known, chosen gap).
 */
function effectAnswers({ schema, json }: Case): ReadonlyArray<Outcome> {
  const codec = Schema.toCodecJson(schema as Schema.Codec<unknown, unknown>);
  const decoded = Schema.decodeUnknownExit(codec)(JSON.parse(json));
  if (Exit.isFailure(decoded)) return [undefined];
  const write = (value: unknown) => {
    const encoded = Schema.encodeUnknownExit(codec)(value);
    return Exit.isSuccess(encoded) ? JSON.stringify(encoded.value) : undefined;
  };
  const missing = write(withoutUndefinedKeys(decoded.value));
  return missing === undefined ? [write(decoded.value)] : [write(decoded.value), missing];
}

function withoutUndefinedKeys(value: unknown): unknown {
  if (Array.isArray(value)) return value.map(withoutUndefinedKeys);
  if (typeof value !== "object" || value === null) return value;
  if (Object.getPrototypeOf(value) !== Object.prototype) return value;
  return Object.fromEntries(
    Object.entries(value)
      .filter(([, item]) => item !== undefined)
      .map(([key, item]) => [key, withoutUndefinedKeys(item)]),
  );
}

const seam = join(root, "target", "rsfx-checks");
const exe = process.platform === "win32" ? ".exe" : "";

/**
 * What each decoded case's generated Rust type makes of its text through serde, written back
 * through serde. `null` where rsfx generates no type: the generator refuses the schema loudly.
 */
function serdeTakes(all: ReadonlyArray<Case>): Array<Outcome | null> {
  const units = all.flatMap(({ schema, encode }, index) =>
    encode === true
      ? []
      : [{ unit: `c${index}`, index, export: toExport([{ name: "Checked", schema }]) }],
  );
  mkdirSync(seam, { recursive: true });
  const input = join(seam, "generate.json");
  writeFileSync(input, JSON.stringify(units));
  const refused = new Set(
    (
      JSON.parse(
        execFileSync(
          "cargo",
          [
            "run",
            "--quiet",
            "-p",
            "rsfx-build",
            "--example",
            "eval_codegen",
            "--",
            input,
            join(seam, "units"),
          ],
          { cwd: root, encoding: "utf8" },
        ),
      ) as Array<{ unit: string }>
    ).map(({ unit }) => unit),
  );
  const generated = units.filter(({ unit }) => !refused.has(unit));
  // Its own workspace, sharing the repo's lockfile and target folder so dependencies build once.
  const manifest = `[package]
name = "rsfx-checks-seam"
version = "0.0.0"
edition = "2024"
publish = false

[workspace]

[dependencies]
rsfx-core = { path = ${JSON.stringify(join(root, "packages", "effect", "core").replaceAll("\\", "/"))} }
serde = "1"
serde_json = "1"
`;
  const main = `extern crate rsfx_core as rsfx;
use std::io::{BufRead, Write};

${generated.map(({ unit }) => `#[path = "../units/${unit}.rs"]\nmod ${unit};`).join("\n")}

fn run<T: serde::Serialize + serde::de::DeserializeOwned>(text: &str) -> Option<String> {
    serde_json::to_string(&serde_json::from_str::<T>(text).ok()?).ok()
}

fn main() {
    let mut out = std::io::stdout().lock();
    for line in std::io::stdin().lock().lines() {
        let request: serde_json::Value = serde_json::from_str(&line.unwrap()).unwrap();
        let text = request["json"].as_str().unwrap();
        let result = match request["unit"].as_str().unwrap() {
${generated.map(({ unit }) => `            "${unit}" => run::<${unit}::Checked>(text),`).join("\n")}
            _ => unreachable!(),
        };
        writeln!(out, "{}", serde_json::json!({ "ok": result })).unwrap();
    }
}
`;
  mkdirSync(join(seam, "src"), { recursive: true });
  for (const [path, text] of [
    ["Cargo.toml", manifest],
    [join("src", "main.rs"), main],
  ] as const) {
    const file = join(seam, path);
    if (!existsSync(file) || readFileSync(file, "utf8") !== text) writeFileSync(file, text);
  }
  // Cargo prunes the copy to the seam's packages, so it never matches; a fresh copy keeps it current.
  copyFileSync(join(root, "Cargo.lock"), join(seam, "Cargo.lock"));
  const build = spawnSync("cargo", ["build", "--quiet"], {
    cwd: seam,
    encoding: "utf8",
    env: { ...process.env, CARGO_TARGET_DIR: join(root, "target") },
  });
  if (build.status !== 0) throw new Error(`generated Rust does not compile:\n${build.stderr}`);
  const lines = execFileSync(join(root, "target", "debug", `rsfx-checks-seam${exe}`), {
    input:
      generated
        .map(({ unit, index }) => JSON.stringify({ unit, json: all[index]!.json }))
        .join("\n") + "\n",
    encoding: "utf8",
  })
    .trim()
    .split("\n");
  const out: Array<Outcome | null> = all.map(() => null);
  generated.forEach(({ index }, line) => {
    const { ok } = JSON.parse(lines[line]!) as { ok: string | null };
    out[index] = ok ?? undefined;
  });
  return out;
}

const all = Object.entries(cases).flatMap(([name, list]) =>
  list.map((entry) => ({ name, ...entry })),
);

describe("Rust's parser takes what Effect takes", () => {
  let rust: Array<Outcome>;

  it.each(Object.keys(cases))(
    "%s",
    (name) => {
      rust ??= rustTakes(all);
      const differences = all
        .map((entry, index) => ({ ...entry, effect: effectTakes(entry), rust: rust[index] }))
        .filter((entry) => entry.name === name && entry.effect !== entry.rust)
        .map(
          ({ json, encode, effect, rust }) =>
            `${encode ? "encode" : "decode"} ${json}: Effect ${effect}, Rust ${rust}`,
        );
      expect(differences).toEqual([]);
    },
    600_000,
  );
});

// A known gap: Effect's `Struct({})` keeps any value but null whole, and the generated empty
// struct writes `{}`. Holding the value would cost every empty payload its plain `Foo {}`.
const SERDE_KNOWN = new Set(["emptyStruct"]);

describe("generated Rust types decode through serde as Effect does", () => {
  let rust: Array<Outcome | null>;

  it.each(Object.keys(cases).filter((name) => !SERDE_KNOWN.has(name)))(
    "%s",
    (name) => {
      rust ??= serdeTakes(all);
      const differences = all
        .map((entry, index) => ({ ...entry, rust: rust[index] }))
        .filter((entry) => entry.name === name && entry.rust !== null)
        .map((entry) => ({ ...entry, effect: effectAnswers(entry) }))
        .filter((entry) => !entry.effect.includes(entry.rust!))
        .map(({ json, effect, rust }) => `decode ${json}: Effect ${effect[0]}, Rust ${rust}`);
      expect(differences).toEqual([]);
    },
    900_000,
  );
});
