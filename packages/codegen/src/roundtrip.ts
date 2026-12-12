// The Effect half of `rsfx::testing::roundtrip`: makes values with Effect's `Arbitrary` for Rust
// to decode and encode.

import { Arbitrary, Effect, Exit, Predicate, Schema } from "effect";
import { loadModules } from "./load.ts";

export interface Request {
  readonly seed: number;
  readonly count: number;
  readonly types: ReadonlyArray<{
    readonly file: string;
    readonly name: string;
  }>;
}

export interface Answer {
  readonly types: ReadonlyArray<{
    /** Encoded values Effect's `Arbitrary` made. */
    readonly effect: ReadonlyArray<unknown>;
    /** Why this side made no values, which fails nothing. */
    readonly note?: string;
    /** Why the type could not be checked at all. */
    readonly error?: string;
  }>;
}

export async function roundtrip(request: Request): Promise<Answer> {
  const files = [...new Set(request.types.map((type) => type.file))];
  const { modules } = await loadModules(files);
  const types = request.types.map((type) => {
    const exported = modules[files.indexOf(type.file)]?.[type.name];
    // A `Workflow.make` imports as its payload.
    const schema = Predicate.hasProperty(exported, "~effect/workflow/Workflow")
      ? exported["payloadSchema"]
      : exported;
    if (!Schema.isSchema(schema)) {
      return { effect: [], error: `${type.file} exports no schema named ${type.name}` };
    }
    // A contract decodes without services: `rsfx::import!` cannot carry one to Rust.
    const codec = Schema.toCodecJson(schema as Schema.Codec<unknown, unknown>);
    const encode = Schema.encodeUnknownExit(codec);
    const made = Effect.runSyncExit(
      Arbitrary.sampleEffect(Arbitrary.schema(schema), {
        count: request.count,
        seed: request.seed,
      }),
    );
    if (Exit.isFailure(made)) {
      return { effect: [], note: `Effect made no values: ${String(made.cause)}` };
    }
    const encoded = made.value.flatMap((value) => {
      const exit = encode(value);
      return Exit.isSuccess(exit) ? [exit.value] : [];
    });
    // A JavaScript string can hold half a UTF-16 pair; a Rust `String` cannot.
    const effect = encoded.filter(isWellFormed);
    const dropped = encoded.length - effect.length;
    return dropped === 0
      ? { effect }
      : { effect, note: `skipped ${dropped} Effect values with lone surrogates` };
  });
  return { types };
}

const isWellFormed = (value: unknown): boolean =>
  typeof value === "string"
    ? value.isWellFormed()
    : Array.isArray(value)
      ? value.every(isWellFormed)
      : typeof value === "object" && value !== null
        ? Object.entries(value).every(([key, item]) => key.isWellFormed() && isWellFormed(item))
        : true;
