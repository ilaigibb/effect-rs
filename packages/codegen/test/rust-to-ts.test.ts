// Rust types cross to TypeScript: real Effect reads the document `#[derive(Schema)]` writes, finds
// it equal to the schema a TypeScript user would write, generates code from it, and agrees with
// Rust on every value. Fixtures: packages/effect/core/examples/schema_fixtures.rs.

import { execFileSync } from "node:child_process";
import { mkdirSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { pathToFileURL } from "node:url";
import { Arbitrary, Effect, Exit, Schema, SchemaRepresentation } from "effect";
import { beforeAll, describe, expect, it } from "vite-plus/test";
import { fromExport, toExport, toTypeScript, type ExportJson } from "../src/document.ts";
import {
  canonical,
  deepEqual,
  firstDifference,
  hasLoneSurrogate,
  mutations,
  random,
  type Json,
} from "../eval/values.ts";

const root = resolve(import.meta.dirname, "../../..");
const cargo = (...args: Array<string>) => [
  "run",
  "--quiet",
  "-p",
  "rsfx-core",
  "--example",
  "schema_fixtures",
  "--",
  ...args,
];

const U8 = Schema.Int.check(Schema.isBetween({ minimum: 0, maximum: 255 }));
const U32 = Schema.Int.check(Schema.isBetween({ minimum: 0, maximum: 4294967295 }));
const Slug = Schema.String.check(Schema.isPattern(/^[a-z][a-z0-9-]*$/));
interface Tree {
  readonly value: number;
  readonly children: ReadonlyArray<Tree>;
}
const Tree = Schema.Struct({
  value: Schema.Number,
  children: Schema.Array(Schema.suspend((): Schema.Codec<Tree> => Tree)),
});

/** What a TypeScript user writes for each Rust fixture. */
const expected: Record<string, Schema.Top> = {
  User: Schema.Struct({
    displayName: Schema.String.check(Schema.isMinLength(1), Schema.isMaxLength(20)),
    age: Schema.Int,
    level: U8,
    score: Schema.Number,
    nickname: Schema.optional(Schema.String),
    team: Schema.optionalKey(Schema.String),
    manager: Schema.NullOr(Schema.String),
    tags: Schema.Array(Slug),
  }),
  Shape: Schema.Union([
    Schema.TaggedStruct("Circle", { radius: Schema.Number }),
    Schema.TaggedStruct("Square", { side: Schema.Number }),
  ]),
  Mode: Schema.Literals(["read-only", "read-write"]),
  Event: Schema.Union([Schema.Literal("Ping"), Schema.Struct({ Message: Schema.String })]),
  Adjacent: Schema.Union([
    Schema.Struct({ t: Schema.Literal("Count"), c: U32 }),
    Schema.Struct({ t: Schema.Literal("Name"), c: Schema.String }),
  ]),
  NotFound: Schema.TaggedStruct("NotFound", { id: Schema.String }),
  Tree,
  Wire: Schema.Struct({
    when: Schema.DateTimeUtc,
    id: Schema.String.check(Schema.isUUID()),
    bytes: Schema.Uint8Array,
    big: Schema.BigInt,
    wide: Schema.BigInt.check(
      Schema.isBetweenBigInt({ minimum: -(2n ** 63n), maximum: 2n ** 63n - 1n }),
    ),
    maybe: Schema.Option(Schema.String),
    secret: Schema.Redacted(Schema.String),
    scores: Schema.Record(Schema.String, Schema.Number),
    pair: Schema.Tuple([Schema.String, U8]),
  }),
};

let rustExport: ExportJson;
const rustDocument = (name: string) => {
  const index = rustExport.names.indexOf(name);
  return { representation: rustExport.representations[index], references: rustExport.references };
};

/** Rust's decode-then-encode of each value, or its error. */
function rustRoundTrip(
  cases: ReadonlyArray<{ name: string; json: Json }>,
): Array<{ ok?: string; error?: string }> {
  const input =
    cases.map(({ name, json }) => JSON.stringify({ name, json: JSON.stringify(json) })).join("\n") +
    "\n";
  const output = execFileSync("cargo", cargo("roundtrip"), {
    cwd: root,
    input,
    encoding: "utf8",
    maxBuffer: 1 << 28,
  });
  return output
    .trim()
    .split("\n")
    .map((line) => JSON.parse(line));
}

/** Effect-encoded samples of a schema, minus what Rust's `String` and `f64` cannot hold by design. */
async function samples(schema: Schema.Top): Promise<Array<Json>> {
  const values = await Effect.runPromise(
    Arbitrary.sampleEffect(Arbitrary.schema(schema), { count: 60, seed: 3 }),
  );
  const encode = Schema.encodeUnknownSync(Schema.toCodecJson(schema));
  return values
    .map((value) => encode(value) as Json)
    .filter(
      (json) =>
        !hasLoneSurrogate(json) &&
        !/"(NaN|-?Infinity)"/.test(JSON.stringify(json)) &&
        // Known gap: chrono holds years -262143 to 262142 only, and its serde spells a year
        // outside 0 to 9999 in a form JavaScript's Date cannot read.
        !/"[+-]\d{6}-/.test(JSON.stringify(json)),
    );
}

/** JSON as Effect reads it: a date by its instant, and a UUID whatever its case (`uuid` writes
 * lowercase, a known gap). chrono's serde writes whole seconds without `.000`. */
function asRead(json: Json): Json {
  return JSON.parse(JSON.stringify(json), (_, value: unknown) =>
    typeof value !== "string"
      ? value
      : /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i.test(value)
        ? value.toLowerCase()
        : /^\d{4}-\d\d-\d\dT[\d:.]+Z$/.test(value)
          ? new Date(value).toISOString()
          : value,
  ) as Json;
}

beforeAll(() => {
  rustExport = JSON.parse(
    execFileSync("cargo", cargo("export"), { cwd: root, encoding: "utf8" }),
  ) as ExportJson;
}, 600_000);

describe("Rust schemas in Effect", () => {
  it("Effect reads the document Rust writes", () => {
    expect(fromExport(rustExport).names).toEqual(Object.keys(expected));
  });

  it.each(Object.keys(expected))(
    "%s describes the schema a TypeScript user would write",
    (name) => {
      const typescript = toExport([{ name, schema: expected[name]! }]);
      const rust = rustDocument(name);
      const difference = firstDifference(
        canonical(typescript.representations[0], typescript.references),
        canonical(rust.representation, rust.references as Record<string, unknown>),
      );
      expect(difference).toBeUndefined();
    },
  );

  it("Effect's Codegen generates TypeScript from it that decodes Rust's values", async () => {
    const directory = join(import.meta.dirname, ".generated");
    mkdirSync(directory, { recursive: true });
    const file = join(directory, "fixtures.ts");
    writeFileSync(file, toTypeScript(rustExport));
    const generated = (await import(pathToFileURL(file).href)) as Record<string, Schema.Top>;
    for (const name of Object.keys(expected)) {
      // The source Codegen printed builds the very schema a TypeScript user would write.
      const written = toExport([{ name, schema: expected[name]! }]);
      const printed = toExport([{ name, schema: generated[name]! }]);
      expect(
        firstDifference(
          canonical(written.representations[0], written.references),
          canonical(printed.representations[0], printed.references),
        ),
        name,
      ).toBeUndefined();
      const values = await samples(expected[name]!);
      const decode = Schema.decodeUnknownExit(Schema.toCodecJson(generated[name]!));
      for (const json of values)
        expect(Exit.isSuccess(decode(json)), `${name} ${JSON.stringify(json)}`).toBe(true);
    }
  }, 120_000);

  it("Effect's values cross Rust and come back as the same JSON", async () => {
    const cases = [];
    for (const name of Object.keys(expected))
      for (const json of await samples(expected[name]!)) cases.push({ name, json });
    const results = rustRoundTrip(cases);
    const mismatches = cases.flatMap((entry, index) => {
      const result = results[index]!;
      if (result.error !== undefined)
        return [`${entry.name} rejected ${JSON.stringify(entry.json)}: ${result.error}`];
      const back = JSON.parse(result.ok!) as Json;
      // Rust's Option<T> writes a missing key where Effect wrote `undefined` as null (a known gap).
      const comparable =
        entry.name === "User" && (entry.json as Record<string, Json>).nickname === null
          ? { ...(entry.json as object), nickname: undefined }
          : entry.json;
      return deepEqual(asRead(comparable as Json), asRead(back))
        ? []
        : [`${entry.name}: ${JSON.stringify(entry.json)} came back as ${result.ok}`];
    });
    expect(mismatches).toEqual([]);
  }, 600_000);

  it("Rust rejects exactly what Effect rejects", async () => {
    const next = random(5);
    const cases = [];
    for (const name of Object.keys(expected)) {
      const decode = Schema.decodeUnknownExit(Schema.toCodecJson(expected[name]!));
      for (const sample of (await samples(expected[name]!)).slice(0, 15)) {
        for (const json of mutations(sample, 8, next)) {
          if (hasLoneSurrogate(json) || /"(NaN|-?Infinity)"/.test(JSON.stringify(json))) continue;
          cases.push({ name, json, effect: Exit.isSuccess(decode(json)) });
        }
      }
    }
    const results = rustRoundTrip(cases);
    const disagreements = cases.flatMap((entry, index) => {
      const rust = results[index]!.ok !== undefined;
      // Known gap: Effect parses dates with JavaScript's Date, which also takes informal forms
      // ("-1", "Jan 1") read in the host's timezone. Rust takes ISO 8601 only.
      // Known gap: chrono holds years -262143 to 262142 only.
      if (
        entry.effect &&
        !rust &&
        (results[index]!.error!.startsWith("Expected a valid date string") ||
          results[index]!.error!.includes("input is out of range"))
      )
        return [];
      return rust === entry.effect
        ? []
        : [
            `${entry.name}: Effect ${entry.effect ? "accepts" : "rejects"}, Rust ${rust ? "accepts" : `rejects (${results[index]!.error})`}: ${JSON.stringify(entry.json)}`,
          ];
    });
    expect(disagreements).toEqual([]);
  }, 600_000);
});

describe("document format", () => {
  it("is Effect's MultiDocument JSON plus names", () => {
    const exported = toExport([{ name: "User", schema: expected.User! }]);
    const read = SchemaRepresentation.fromJsonMultiDocument({
      representations: exported.representations,
      references: exported.references,
    } as Schema.Json);
    expect(read.representations).toHaveLength(1);
  });
});
