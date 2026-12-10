// The differential schema test. Random schemas and random inputs, valid and invalid, go through
// real Effect's `toCodecJson` decoder and through Rust's schema parser, and any difference in
// accept or reject, the decoded value or the error fails. Effect is the oracle. Effect's own
// `Arbitrary` makes the schemas and the inputs, so a failure shrinks to a small case and replays:
//
//   RSFX_DIFF_REPLAY=<token> npx vp test run schema/differential.test.ts
//
// RSFX_DIFF_RUNS and RSFX_DIFF_SEED check more cases, or other ones.

import { spawnSync } from "node:child_process";
import { resolve } from "node:path";
import { toExport } from "@rsfx/codegen";
import { Arbitrary, Cause, Effect, Exit, Schema, type SchemaAST } from "effect";
import { beforeAll, describe, expect, it } from "vite-plus/test";

const root = resolve(import.meta.dirname, "../..");
const exe = process.platform === "win32" ? ".exe" : "";
const rust = resolve(root, "target", "debug", "examples", `schema_fixtures${exe}`);

beforeAll(() => {
  const build = spawnSync(
    "cargo",
    // The features of CI's `cargo test --workspace --all-features`, so this reuses its build.
    ["build", "--workspace", "--all-features", "--example", "schema_fixtures"],
    {
      cwd: root,
      env: { ...process.env, CARGO_BUILD_JOBS: process.env.CARGO_BUILD_JOBS ?? "2" },
      encoding: "utf8",
    },
  );
  if (build.status !== 0) throw new Error(build.stderr);
}, 900_000);

// A schema as data, so `Arbitrary` generates and shrinks it like any other value.

const Small = Schema.Literals([0, 1, 2, 3]);
const Bound = Schema.Literals([-1, 0, 0.5, 1, 2, 10]);
const Text = Schema.Literals(["", "a", "A", "ab", " ", "é", "1"]);
const Source = Schema.Literals(["^a", "^[a-z]*$", "\\d", "^.$", "\\s", "^(a|b)+$"]);
const Key = Schema.Literals(["a", "b", "_tag", "0", ""]);
// What replaces part of a valid value: any JSON, and strings Effect's JSON codec gives meaning to.
const Junk = Schema.Union([
  Schema.Json,
  Schema.Literals([
    "NaN",
    "Infinity",
    "-Infinity",
    "",
    "a",
    "1",
    "-0",
    "1e3",
    "2n",
    "id-1",
    "id-a",
  ]),
]);

const StringCheck = Schema.Union([
  Schema.TaggedStruct("isMinLength", { n: Small }),
  Schema.TaggedStruct("isMaxLength", { n: Small }),
  Schema.TaggedStruct("isPattern", { source: Source }),
  Schema.TaggedStruct("isStartingWith", { text: Text }),
  Schema.TaggedStruct("isEndingWith", { text: Text }),
  Schema.TaggedStruct("isIncluding", { text: Text }),
  Schema.TaggedStruct("isTrimmed", {}),
  Schema.TaggedStruct("isUppercased", {}),
  Schema.TaggedStruct("isLowercased", {}),
]);
type StringCheck = typeof StringCheck.Type;

const NumberCheck = Schema.Union([
  Schema.TaggedStruct("isGreaterThan", { n: Bound }),
  Schema.TaggedStruct("isGreaterThanOrEqualTo", { n: Bound }),
  Schema.TaggedStruct("isLessThan", { n: Bound }),
  Schema.TaggedStruct("isLessThanOrEqualTo", { n: Bound }),
  Schema.TaggedStruct("isBetween", { minimum: Bound, maximum: Bound }),
  Schema.TaggedStruct("isMultipleOf", { n: Schema.Literals([0.5, 2, 3]) }),
  Schema.TaggedStruct("isInt", {}),
]);
type NumberCheck = typeof NumberCheck.Type;

const ArrayCheck = Schema.Union([
  Schema.TaggedStruct("isMinLength", { n: Small }),
  Schema.TaggedStruct("isMaxLength", { n: Small }),
  Schema.TaggedStruct("isUnique", {}),
]);
type ArrayCheck = typeof ArrayCheck.Type;

const FieldKind = Schema.Literals(["required", "optional", "optionalKey", "default", "defaultKey"]);

type Spec =
  | { readonly _tag: "String"; readonly checks: ReadonlyArray<StringCheck> }
  | {
      readonly _tag: "Number";
      readonly kind: "Number" | "Finite" | "Int";
      readonly checks: ReadonlyArray<NumberCheck>;
    }
  | { readonly _tag: "Boolean" | "Null" | "Unknown" | "BigInt" | "Object" | "Template" }
  | { readonly _tag: "Literal"; readonly value: string | number | boolean }
  | { readonly _tag: "Literals"; readonly values: ReadonlyArray<string | number | boolean> }
  | { readonly _tag: "Array"; readonly item: Spec; readonly checks: ReadonlyArray<ArrayCheck> }
  | {
      readonly _tag: "Tuple";
      readonly elements: ReadonlyArray<{ readonly spec: Spec; readonly optional: boolean }>;
      readonly rest: ReadonlyArray<Spec>;
    }
  | {
      readonly _tag: "Struct";
      readonly fields: ReadonlyArray<{
        readonly key: typeof Key.Type;
        readonly spec: Spec;
        readonly kind: typeof FieldKind.Type;
        readonly default: Schema.Json;
      }>;
    }
  | {
      readonly _tag: "Tagged";
      readonly tag: "A" | "B" | "C";
      readonly fields: Extract<Spec, { _tag: "Struct" }>["fields"];
    }
  | { readonly _tag: "Record"; readonly value: Spec }
  | { readonly _tag: "Union"; readonly members: ReadonlyArray<Spec> }
  | { readonly _tag: "NullOr" | "UndefinedOr" | "Lenient" | "Named"; readonly spec: Spec };

const Fields = Schema.Array(
  Schema.Struct({
    key: Key,
    spec: Schema.suspend((): Schema.Codec<Spec> => Spec),
    kind: FieldKind,
    default: Schema.Json,
  }),
).check(Schema.isMaxLength(3));

const Spec: Schema.Codec<Spec> = Schema.Union([
  Schema.TaggedStruct("String", { checks: Schema.Array(StringCheck).check(Schema.isMaxLength(2)) }),
  Schema.TaggedStruct("Number", {
    kind: Schema.Literals(["Number", "Finite", "Int"]),
    checks: Schema.Array(NumberCheck).check(Schema.isMaxLength(2)),
  }),
  Schema.TaggedStruct("Boolean", {}),
  Schema.TaggedStruct("Null", {}),
  Schema.TaggedStruct("Unknown", {}),
  Schema.TaggedStruct("BigInt", {}),
  Schema.TaggedStruct("Object", {}),
  Schema.TaggedStruct("Template", {}),
  Schema.TaggedStruct("Literal", { value: Schema.Union([Text, Bound, Schema.Boolean]) }),
  Schema.TaggedStruct("Literals", {
    values: Schema.Array(Schema.Union([Text, Bound, Schema.Boolean])).check(
      Schema.isBetweenLength(1, 3),
    ),
  }),
  Schema.TaggedStruct("Array", {
    item: Schema.suspend(() => Spec),
    checks: Schema.Array(ArrayCheck).check(Schema.isMaxLength(2)),
  }),
  Schema.TaggedStruct("Tuple", {
    elements: Schema.Array(
      Schema.Struct({ spec: Schema.suspend(() => Spec), optional: Schema.Boolean }),
    ).check(Schema.isMaxLength(3)),
    rest: Schema.Array(Schema.suspend(() => Spec)).check(Schema.isMaxLength(2)),
  }),
  Schema.TaggedStruct("Struct", { fields: Fields }),
  Schema.TaggedStruct("Tagged", { tag: Schema.Literals(["A", "B", "C"]), fields: Fields }),
  Schema.TaggedStruct("Record", { value: Schema.suspend(() => Spec) }),
  Schema.TaggedStruct("Union", {
    members: Schema.Array(Schema.suspend(() => Spec)).check(Schema.isBetweenLength(1, 3)),
  }),
  Schema.TaggedStruct("NullOr", { spec: Schema.suspend(() => Spec) }),
  Schema.TaggedStruct("UndefinedOr", { spec: Schema.suspend(() => Spec) }),
  Schema.TaggedStruct("Named", { spec: Schema.suspend(() => Spec) }),
  Schema.TaggedStruct("Lenient", { spec: Schema.suspend(() => Spec) }),
]);

const stringCheck = (check: StringCheck) => {
  switch (check._tag) {
    case "isMinLength":
      return Schema.isMinLength(check.n);
    case "isMaxLength":
      return Schema.isMaxLength(check.n);
    case "isPattern":
      return Schema.isPattern(new RegExp(check.source));
    case "isStartingWith":
      return Schema.isStartingWith(check.text);
    case "isEndingWith":
      return Schema.isEndingWith(check.text);
    case "isIncluding":
      return Schema.isIncluding(check.text);
    case "isTrimmed":
      return Schema.isTrimmed();
    case "isUppercased":
      return Schema.isUppercased();
    case "isLowercased":
      return Schema.isLowercased();
  }
};

const numberCheck = (check: NumberCheck) => {
  switch (check._tag) {
    case "isGreaterThan":
      return Schema.isGreaterThan(check.n);
    case "isGreaterThanOrEqualTo":
      return Schema.isGreaterThanOrEqualTo(check.n);
    case "isLessThan":
      return Schema.isLessThan(check.n);
    case "isLessThanOrEqualTo":
      return Schema.isLessThanOrEqualTo(check.n);
    case "isBetween":
      return Schema.isBetween({ minimum: check.minimum, maximum: check.maximum });
    case "isMultipleOf":
      return Schema.isMultipleOf(check.n);
    case "isInt":
      return Schema.isInt();
  }
};

const arrayCheck = (check: ArrayCheck) => {
  switch (check._tag) {
    case "isMinLength":
      return Schema.isMinLength(check.n);
    case "isMaxLength":
      return Schema.isMaxLength(check.n);
    case "isUnique":
      return Schema.isUnique();
  }
};

const checked = <S extends Schema.Top>(
  schema: S,
  checks: ReadonlyArray<SchemaAST.Check<S["Type"]>>,
) => (checks.length === 0 ? schema : schema.check(...(checks as [SchemaAST.Check<S["Type"]>])));

function toSchema(spec: Spec): Schema.Top {
  switch (spec._tag) {
    case "String":
      return checked(Schema.String, spec.checks.map(stringCheck));
    case "Number":
      return checked(
        { Number: Schema.Number, Finite: Schema.Finite, Int: Schema.Int }[spec.kind],
        spec.checks.map(numberCheck),
      );
    case "Boolean":
      return Schema.Boolean;
    case "Null":
      return Schema.Null;
    case "Unknown":
      return Schema.Unknown;
    case "BigInt":
      return Schema.BigInt;
    case "Object":
      return Schema.ObjectKeyword;
    case "Template":
      return Schema.TemplateLiteral(["id-", Schema.Number]);
    case "Literal":
      return Schema.Literal(spec.value);
    case "Literals":
      return Schema.Literals(spec.values);
    case "Array":
      return checked(Schema.Array(toSchema(spec.item)), spec.checks.map(arrayCheck));
    case "Tuple": {
      // Effect wants required elements before optional ones, and none after a rest then.
      const elements = [...spec.elements]
        .sort((left, right) => Number(left.optional) - Number(right.optional))
        .map(({ spec, optional }) =>
          optional ? Schema.optionalKey(toSchema(spec)) : toSchema(spec),
        );
      const tuple = Schema.Tuple(elements);
      const rest = spec.elements.some(({ optional }) => optional)
        ? spec.rest.slice(0, 1)
        : spec.rest;
      return rest.length === 0
        ? tuple
        : Schema.TupleWithRest(tuple, rest.map(toSchema) as [Schema.Top]);
    }
    case "Struct":
      return Schema.Struct(toFields(spec.fields));
    case "Tagged":
      return Schema.TaggedStruct(spec.tag, toFields(spec.fields));
    case "Record":
      return Schema.Record(Schema.String, toSchema(spec.value));
    case "Union":
      return Schema.Union(spec.members.map(toSchema));
    case "NullOr":
      return Schema.NullOr(toSchema(spec.spec));
    case "UndefinedOr":
      return Schema.UndefinedOr(toSchema(spec.spec));
    case "Named":
      return toSchema(spec.spec).annotate({ identifier: "Named" });
    case "Lenient":
      return Schema.NullOr(toSchema(spec.spec)).pipe(
        Schema.catchDecoding(() => Effect.succeedSome(null)),
      );
  }
}

type Field = Extract<Spec, { _tag: "Struct" }>["fields"][number];

const toFields = (fields: ReadonlyArray<Field>) =>
  Object.fromEntries(fields.map((field) => [field.key, toField(field)]));

function toField(field: Field) {
  const schema = toSchema(field.spec);
  switch (field.kind) {
    case "required":
      return schema;
    case "optional":
      return Schema.optional(schema);
    case "optionalKey":
      return Schema.optionalKey(schema);
    case "default":
      return schema.pipe(Schema.withDecodingDefault(Effect.succeed(field.default)));
    case "defaultKey":
      return schema.pipe(Schema.withDecodingDefaultKey(Effect.succeed(field.default)));
  }
}

// An invalid input is a valid one with one place in it replaced, removed or added to.

const Mutation = Schema.Struct({
  at: Schema.Int.check(Schema.isBetween({ minimum: 0, maximum: 1000 })),
  op: Schema.Literals(["replace", "remove", "add"]),
  junk: Junk,
});
type Mutation = typeof Mutation.Type;

type Path = ReadonlyArray<string | number>;

const isRecord = (value: unknown): value is Record<string, unknown> =>
  typeof value === "object" && value !== null && !Array.isArray(value);

/** Every place in a JSON value: the value itself, then each element or property inside it. */
function places(value: unknown, path: Path = []): Array<Path> {
  const inner = Array.isArray(value)
    ? value.flatMap((item, index) => places(item, [...path, index]))
    : isRecord(value)
      ? Object.entries(value).flatMap(([key, item]) => places(item, [...path, key]))
      : [];
  return [path, ...inner];
}

function mutate(value: unknown, { at, op, junk }: Mutation): unknown {
  const all = places(value);
  const path = all[at % all.length]!;
  const copy: unknown = structuredClone(value);
  const parent = path.slice(0, -1).reduce<unknown>((node, key) => (node as never)[key], copy);
  const key = path.at(-1);
  const target = key === undefined ? copy : (parent as never)[key];
  const replace = (next: unknown) => {
    if (key === undefined) return next;
    (parent as Record<string | number, unknown>)[key] = next;
    return copy;
  };
  switch (op) {
    case "replace":
      return replace(junk);
    case "remove":
      if (Array.isArray(parent) && typeof key === "number") parent.splice(key, 1);
      else if (isRecord(parent) && typeof key === "string") delete parent[key];
      else return junk;
      return copy;
    case "add":
      if (Array.isArray(target)) return replace([...target, junk]);
      if (isRecord(target)) return replace({ ...target, b: junk });
      return replace(junk);
  }
}

/** Valid values of a spec, or none when Effect cannot make any (its checks contradict). */
function valuesOf(spec: Spec): Arbitrary.Arbitrary<ReadonlyArray<unknown>> {
  try {
    return Arbitrary.array(Arbitrary.schema(toSchema(spec)), { maxLength: 3 });
  } catch {
    return Arbitrary.Constant([]);
  }
}

const Case = Arbitrary.schema(Spec).pipe(
  Arbitrary.flatMap((spec) =>
    Arbitrary.all({
      spec: Arbitrary.Constant(spec),
      values: valuesOf(spec),
      mutations: Arbitrary.array(Arbitrary.schema(Mutation), { maxLength: 4 }),
    }),
  ),
);
type Case = typeof Case extends Arbitrary.Arbitrary<infer A> ? A : never;

// What each side makes of an input: the decoded value as it encodes again, or the error.

type Outcome =
  | { readonly ok: string }
  | { readonly error: string }
  | { readonly unsupported: string };

/** JSON text with object keys sorted, so key order does not count as a difference. */
const canonical = (value: unknown): string =>
  JSON.stringify(value, (_, item: unknown) =>
    isRecord(item)
      ? Object.fromEntries(Object.entries(item).sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0)))
      : item,
  );

const message = (cause: Cause.Cause<unknown>): string => {
  const error = Cause.squash(cause);
  return error instanceof Error ? error.message : String(error);
};

/**
 * What Effect makes of an input, or `undefined` when Effect itself breaks, which is no difference
 * of Rust's: Effect 4.2.0 throws or dies building a union's candidates when a member is a tuple
 * with an optional element.
 */
function effectDecodes(codec: Schema.Codec<unknown, unknown>, value: unknown): Outcome | undefined {
  let decoded: Exit.Exit<unknown, Schema.SchemaError>;
  try {
    decoded = Schema.decodeUnknownExit(codec)(value);
  } catch {
    return undefined;
  }
  if (Exit.isFailure(decoded) && Cause.hasDies(decoded.cause)) return undefined;
  if (Exit.isFailure(decoded)) return { error: message(decoded.cause) };
  const encoded = Schema.encodeUnknownExit(codec)(decoded.value);
  return Exit.isSuccess(encoded)
    ? { ok: canonical(encoded.value) }
    : { error: `Effect cannot encode what it decoded: ${message(encoded.cause)}` };
}

function rustDecodes(document: unknown, texts: ReadonlyArray<string>): Array<Outcome> {
  if (texts.length === 0) return [];
  const input = texts.map((json) => JSON.stringify({ document, json }) + "\n").join("");
  const run = spawnSync(rust, ["parse"], { input, encoding: "utf8" });
  if (run.status !== 0) throw new Error(`Rust's parser crashed:\n${run.stderr}`);
  return run.stdout
    .trim()
    .split("\n")
    .map((line) => {
      const answer = JSON.parse(line) as { value?: unknown; error?: string; unsupported?: string };
      if (answer.unsupported !== undefined) return { unsupported: answer.unsupported };
      if (answer.error !== undefined) return { error: answer.error };
      return { ok: canonical(answer.value) };
    });
}

/**
 * Whether a value is JSON Rust can read. Rust's `String` cannot hold half a UTF-16 pair, a gap
 * docs/internals/schema.md accepts.
 */
const isJson = (value: unknown): boolean =>
  typeof value === "string"
    ? value.isWellFormed()
    : typeof value === "number"
      ? Number.isFinite(value)
      : Array.isArray(value)
        ? value.every(isJson)
        : isRecord(value)
          ? Object.entries(value).every(([key, item]) => key.isWellFormed() && isJson(item))
          : typeof value === "boolean" || value === null;

const seen = { schemas: 0, refused: 0, effectThrew: 0, known: 0, accepted: 0, rejected: 0 };

interface Difference {
  readonly input: string;
  readonly effect: Outcome;
  readonly rust: Outcome;
}

const children = (spec: Spec): ReadonlyArray<Spec> => {
  switch (spec._tag) {
    case "Array":
      return [spec.item];
    case "Tuple":
      return [...spec.elements.map((element) => element.spec), ...spec.rest];
    case "Struct":
    case "Tagged":
      return spec.fields.map((field) => field.spec);
    case "Record":
      return [spec.value];
    case "Union":
      return spec.members;
    case "NullOr":
    case "UndefinedOr":
    case "Lenient":
    case "Named":
      return [spec.spec];
    default:
      return [];
  }
};

const hasLenient = (spec: Spec): boolean =>
  spec._tag === "Lenient" || children(spec).some(hasLenient);

/** Whether a `Lenient` sits below a `Named` or a field with a decoding default. */
const lenientUnderProjection = (spec: Spec): boolean =>
  (spec._tag === "Named" && hasLenient(spec.spec)) ||
  ((spec._tag === "Struct" || spec._tag === "Tagged") &&
    spec.fields.some((field) => field.kind.startsWith("default") && hasLenient(field.spec))) ||
  children(spec).some(lenientUnderProjection);

/** Whether both reject, with issues at the same paths that differ only in what they expect. */
const sameIssuesBut = ({ effect, rust }: Difference) => {
  if (!("error" in effect && "error" in rust)) return false;
  const [left, right] = [effect.error.split("\n"), rust.error.split("\n")];
  return (
    left.length === right.length &&
    left.every(
      (line, index) =>
        line === right[index] ||
        (line.startsWith("Expected ") && right[index]!.startsWith("Expected ")),
    )
  );
};

/** Differences too large to fix here, each with the issue that tracks it. */
const known: ReadonlyArray<{
  readonly issue: string;
  readonly is: (difference: Difference, spec: Spec) => boolean;
}> = [
  {
    // Effect's document renames a second schema of one identifier `Named_1`.
    issue: "https://github.com/ilaigibb/rs-effect/issues/9",
    is: (difference) => {
      const { effect, rust } = difference;
      if (!("error" in effect && "error" in rust)) return false;
      // Effect also says `Named` once where Rust lists `Named` and `Named_1`.
      const unrenamed = rust.error
        .replace(/\bNamed_\d+\b/g, "Named")
        .split("\n")
        .map((line) => {
          const types = /^Expected (.*)$/.exec(line)?.[1];
          return types === undefined
            ? line
            : `Expected ${[...new Set(types.split(" | "))].join(" | ")}`;
        })
        .join("\n");
      return unrenamed === effect.error;
    },
  },
  {
    // Effect words these errors from the encoded projection, which the document does not carry.
    issue: "https://github.com/ilaigibb/rs-effect/issues/10",
    is: (difference, spec) => sameIssuesBut(difference) && lenientUnderProjection(spec),
  },
];

/** Every input of a case that Effect and Rust disagree on. */
function differences({ spec, values, mutations }: Case): Array<Difference> {
  const schema = toSchema(spec);
  const codec = Schema.toCodecJson(schema as Schema.Codec<unknown, unknown>);
  let document: unknown;
  try {
    const exported = toExport([{ name: "Random", schema }]);
    document = { representation: exported.representations[0], references: exported.references };
  } catch {
    // rsfx refuses the schema when it generates code, which is loud, not silent.
    seen.refused++;
    return [];
  }
  // A default can hold half a UTF-16 pair too.
  if (!isJson(document)) {
    seen.refused++;
    return [];
  }
  seen.schemas++;
  const valid = values.flatMap((value) => {
    const encoded = Schema.encodeUnknownExit(codec)(value);
    return Exit.isSuccess(encoded) ? [encoded.value] : [];
  });
  const inputs = [
    ...valid,
    ...mutations.map((mutation, index) =>
      valid.length === 0 ? mutation.junk : mutate(valid[index % valid.length], mutation),
    ),
  ].filter(isJson);
  const texts = [...new Set(inputs.map((input) => JSON.stringify(input)))];
  const rustSays = rustDecodes(document, texts);
  return texts.flatMap((input, index) => {
    const effect = effectDecodes(codec, JSON.parse(input));
    if (effect === undefined) {
      seen.effectThrew++;
      return [];
    }
    const rust = rustSays[index]!;
    if ("ok" in effect) seen.accepted++;
    else seen.rejected++;
    if (JSON.stringify(effect) === JSON.stringify(rust)) return [];
    const difference = { input, effect, rust };
    if (known.some(({ is }) => is(difference, spec))) {
      seen.known++;
      return [];
    }
    return [difference];
  });
}

const agree = (test: Case) =>
  Effect.suspend(() => {
    const [first] = differences(test);
    return first === undefined ? Effect.succeed(true) : Effect.fail(first);
  });

describe("Rust's schema parser decodes as Effect does", () => {
  it("on random schemas and inputs, valid and invalid", () => {
    const replay = process.env.RSFX_DIFF_REPLAY;
    const result = Effect.runSync(
      Arbitrary.checkEffect(Case, agree, {
        runs: Number(process.env.RSFX_DIFF_RUNS ?? 300),
        seed: process.env.RSFX_DIFF_SEED ?? "rsfx",
        maxShrinks: 2000,
        ...(replay === undefined ? {} : { replay }),
      }),
    );
    expect(Arbitrary.formatCheckFailure(result)).toBeUndefined();
    if (replay === undefined) {
      // Guards the generator: a run that only refuses schemas, or only accepts, checks little.
      expect(seen.schemas).toBeGreaterThan(seen.refused);
      expect(seen.accepted).toBeGreaterThan(0);
      expect(seen.rejected).toBeGreaterThan(0);
      // Inputs Effect itself throws on are skipped; they must stay rare.
      expect(seen.effectThrew).toBeLessThan((seen.accepted + seen.rejected) / 20);
    }
  }, 600_000);
});
