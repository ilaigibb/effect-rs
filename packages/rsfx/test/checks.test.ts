// Rust's schema parser against real Effect: for each schema and JSON text, Rust takes the value
// exactly when Effect's `toCodecJson` codec does, decoding what arrives and encoding what Rust
// sends. The text is the same on both sides, so `1.0` and `-0` reach Rust as written.

import { execFileSync } from "node:child_process";
import { resolve } from "node:path";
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
  // `catchDecoding` stands in for a value that fails to decode; what Rust sends is still checked.
  catchDecoding: [
    { schema: StoredTags, json: '[""]', encode: true },
    { schema: StoredTags, json: "[1]", encode: true },
    { schema: StoredTags, json: '["a"]', encode: true },
    { schema: StoredTags, json: "[1]" },
    { schema: Pinned, json: '{"pinned": 5}', encode: true },
    { schema: Pinned, json: '{"pinned": 5}' },
  ],
};

/** Whether Rust's parser takes each value. */
function rustTakes(all: ReadonlyArray<Case>): Array<boolean> {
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
    .map((line) => (JSON.parse(line) as { ok?: boolean }).ok === true);
}

function effectTakes({ schema, json, encode }: Case): boolean {
  const codec = Schema.toCodecJson(schema as Schema.Codec<unknown, unknown>);
  const run = encode === true ? Schema.encodeUnknownExit(codec) : Schema.decodeUnknownExit(codec);
  return Exit.isSuccess(run(JSON.parse(json)));
}

describe("Rust's parser takes what Effect takes", () => {
  const all = Object.entries(cases).flatMap(([name, list]) =>
    list.map((entry) => ({ name, ...entry })),
  );
  let rust: Array<boolean>;

  it.each(Object.keys(cases))(
    "%s",
    (name) => {
      rust ??= rustTakes(all);
      const differences = all
        .map((entry, index) => ({ ...entry, effect: effectTakes(entry), rust: rust[index] }))
        .filter((entry) => entry.name === name && entry.effect !== entry.rust)
        .map(
          ({ json, encode, effect }) => `${encode ? "encode" : "decode"} ${json}: Effect ${effect}`,
        );
      expect(differences).toEqual([]);
    },
    600_000,
  );
});
