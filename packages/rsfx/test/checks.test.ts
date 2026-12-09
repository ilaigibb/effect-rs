// Rust's schema parser against real Effect: for each schema and JSON text, Rust takes the value
// exactly when Effect's `toCodecJson` codec does, decoding what arrives and encoding what Rust
// sends. A decoded value reaches serde as Effect's decoded value encodes again. The text is the
// same on both sides, so `1.0` and `-0` reach Rust as written.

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
const Note = Schema.Struct({
  note: Schema.optionalKey(
    Schema.String.check(Schema.isMinLength(2)).pipe(Schema.catchDecoding(() => Effect.succeedNone)),
  ),
});
const Defaulted = Schema.String.pipe(Schema.withDecodingDefault(Effect.succeed("d")));
const LenientOpens = Schema.NullOr(Schema.Struct({ openedAt: Schema.Finite })).pipe(
  Schema.catchDecoding(() => Effect.succeedSome(null)),
);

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
  // An optional element may be missing before a rest.
  optionalElements: [
    {
      schema: Schema.TupleWithRest(Schema.Tuple([Schema.optionalKey(Schema.String)]), [
        Schema.Number,
      ]),
      json: "[]",
    },
  ],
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
  const decoded = Schema.decodeUnknownExit(codec)(value);
  if (Exit.isFailure(decoded)) return undefined;
  const encoded = Schema.encodeUnknownExit(codec)(decoded.value);
  return Exit.isSuccess(encoded) ? JSON.stringify(encoded.value) : undefined;
}

describe("Rust's parser takes what Effect takes", () => {
  const all = Object.entries(cases).flatMap(([name, list]) =>
    list.map((entry) => ({ name, ...entry })),
  );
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
