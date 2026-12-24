// The document `toExport` writes for steps Effect runs in JavaScript, and how it refuses the rest.

import { Effect, Schema } from "effect";
import { describe, expect, it } from "vite-plus/test";
import { isConstant, toExport, toTypeScript } from "../src/document.ts";

const exportOf = (schema: Schema.Top) => () => toExport([{ name: "Root", schema }]);

describe("toExport", () => {
  it("keeps a named schema under a decoding default or catchDecoding one reference", () => {
    const Named = Schema.Struct({ x: Schema.String }).annotate({ identifier: "Named" });
    class Klass extends Schema.Class<Klass>("Klass")({ y: Schema.String }) {}
    const { references } = exportOf(
      Schema.Struct({
        named: Named,
        namedKey: Named.pipe(Schema.withDecodingDefaultKey(Effect.succeed({ x: "d" }))),
        namedValue: Named.pipe(Schema.withDecodingDefault(Effect.succeed({ x: "d" }))),
        klass: Klass,
        klassKey: Klass.pipe(Schema.withDecodingDefaultKey(Effect.succeed({ y: "d" }))),
        namedCatch: Named.pipe(Schema.catchDecoding(() => Effect.succeedSome({ x: "c" }))),
        klassCatch: Klass.pipe(
          Schema.catchDecoding(() => Effect.succeedSome(new Klass({ y: "c" }))),
        ),
      }),
    )();
    const structs = Object.entries(references).filter(
      ([, node]) => (node as { _tag: string })._tag === "Objects",
    );
    expect(structs.map(([name]) => name)).toEqual(["Named", "KlassEncoded"]);
    expect(Object.keys(references)).toEqual(["Named", "KlassEncoded"]);
  });

  it("keeps an optional copy of a named schema one reference", () => {
    const Named = Schema.Struct({
      x: Schema.String.pipe(Schema.withDecodingDefaultKey(Effect.succeed("d"))),
    }).annotate({ identifier: "Named" });
    const { references } = exportOf(
      Schema.Struct({ named: Named, optional: Schema.optionalKey(Named) }),
    )();
    expect(Object.keys(references)).toEqual(["Named"]);
  });

  it("says to put catchDecoding after a decoding default", () => {
    expect(
      exportOf(
        Schema.Struct({
          a: Schema.String.pipe(
            Schema.catchDecoding(() => Effect.succeedSome("c")),
            Schema.withDecodingDefault(Effect.succeed("d")),
          ),
        }),
      ),
    ).toThrow("Fix: put `catchDecoding` after `withDecodingDefault`");
  });

  // Effect leaves a present `undefined` as it is here, and Rust would fill it.
  it("refuses a missing-key default on a schema that takes undefined, and only there", () => {
    const withKey = <S extends Schema.Top>(schema: S, value: S["Encoded"]) =>
      exportOf(
        Schema.Struct({
          a: schema.pipe(Schema.withDecodingDefaultKey(Effect.succeed(value))),
        }),
      );
    for (const schema of [Schema.optional(Schema.String), Schema.UndefinedOr(Schema.String)])
      expect(withKey(schema, "d")).toThrow("Fix: use `withDecodingDefault`, which fills both");
    expect(withKey(Schema.String, "d")).not.toThrow();
    expect(withKey(Schema.NullOr(Schema.String), null)).not.toThrow();
    expect(withKey(Schema.Unknown, "d")).not.toThrow();
    expect(withKey(Schema.Undefined, undefined)).not.toThrow();
  });

  it("says a default or fallback that fails its schema's checks does so", () => {
    const Short = Schema.String.check(Schema.isMinLength(2));
    for (const schema of [
      Short.pipe(Schema.withDecodingDefault(Effect.succeed("d"))),
      Short.pipe(Schema.catchDecoding(() => Effect.succeedSome("c"))),
    ]) {
      expect(exportOf(Schema.Struct({ a: schema }))).toThrow("fails the schema's checks");
    }
  });
});

describe("toTypeScript", () => {
  it("refuses two names that would be one TypeScript identifier", () => {
    const json = toExport([
      { name: "User-Id", schema: Schema.String },
      { name: "UserId", schema: Schema.Boolean },
    ]);
    expect(() => toTypeScript(json)).toThrow("Two schemas would both be `UserId` in TypeScript");
  });
});

describe("isConstant", () => {
  it("a value that contains itself has no JSON form, and a shared one does", () => {
    const shared = { a: 1 };
    const cyclic: Record<string, unknown> = { a: 1 };
    cyclic.self = cyclic;
    const list: Array<unknown> = [1];
    list.push(list);
    expect(isConstant({ left: shared, right: [shared] })).toBe(true);
    expect(isConstant(cyclic)).toBe(false);
    expect(isConstant(list)).toBe(false);
  });
});
