// The Effect half of `rsfx::testing::roundtrip`: decodes and encodes what Rust made, and makes
// values with Effect's `Arbitrary` for Rust to do the same with.

import { Arbitrary, Effect, Exit, Schema } from "effect";
import { loadModules } from "./load.ts";

export interface Request {
  readonly seed: number;
  readonly count: number;
  readonly types: ReadonlyArray<{
    readonly file: string;
    readonly name: string;
    /** Encoded values `rsfx::arbitrary` made. */
    readonly samples: ReadonlyArray<unknown>;
  }>;
}

export interface Answer {
  readonly types: ReadonlyArray<{
    /** Per Rust sample: what Effect encodes once it has decoded it, or why it could not. */
    readonly rust: ReadonlyArray<{ readonly ok: unknown } | { readonly error: string }>;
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
    const schema = modules[files.indexOf(type.file)]?.[type.name];
    if (!Schema.isSchema(schema)) {
      return { rust: [], effect: [], error: `${type.file} exports no schema named ${type.name}` };
    }
    // A contract decodes without services: `rsfx::import!` cannot carry one to Rust.
    const codec = Schema.toCodecJson(schema as Schema.Codec<unknown, unknown>);
    const decode = Schema.decodeUnknownExit(codec);
    const encode = Schema.encodeUnknownExit(codec);
    // Effect may write a value it read in another form (a `Duration` rounds its millis), so Rust
    // checks that what Effect writes back survives Rust unchanged.
    const rust = type.samples.map((sample) => {
      const decoded = decode(sample);
      if (Exit.isFailure(decoded)) return { error: String(decoded.cause) };
      const encoded = encode(decoded.value);
      return Exit.isSuccess(encoded) ? { ok: encoded.value } : { error: String(encoded.cause) };
    });
    const made = Effect.runSyncExit(
      Arbitrary.sampleEffect(Arbitrary.schema(schema), {
        count: request.count,
        seed: request.seed,
      }),
    );
    if (Exit.isFailure(made)) {
      return { rust, effect: [], note: `Effect made no values: ${String(made.cause)}` };
    }
    const encoded = made.value.flatMap((value) => {
      const exit = encode(value);
      return Exit.isSuccess(exit) ? [exit.value] : [];
    });
    // A JavaScript string can hold half a UTF-16 pair; a Rust `String` cannot.
    const effect = encoded.filter(isWellFormed);
    const dropped = encoded.length - effect.length;
    return dropped === 0
      ? { rust, effect }
      : { rust, effect, note: `skipped ${dropped} Effect values with lone surrogates` };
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
