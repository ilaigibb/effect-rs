// Child process of the eval: loads one module and asks real Effect about its schemas.
//
//   node inspect.ts inspect <module.ts> <out.json>
//     every schema's document, Effect-encoded samples, and Effect's verdict on mutated samples
//   node inspect.ts judge <module.ts> <in.json> <out.json>
//     for JSON written by Rust: does Effect decode it, and to an equivalent value?

import { readFileSync, writeFileSync } from "node:fs";
import { Arbitrary, Effect, Exit, Schema } from "effect";
import { collectSchemas } from "../src/codegen/contracts.ts";
import { toExport } from "../src/codegen/document.ts";
import { loadModule } from "../src/codegen/load.ts";
import { mutations, random, type Json } from "./values.ts";

// The repo's workspace packages, linked by the parent so they resolve without an install.
const nodePaths = process.env.RSFX_NODE_PATH ? [process.env.RSFX_NODE_PATH] : [];
const SAMPLES = 24;
const MUTATED_SAMPLES = 8;
const MUTATIONS_PER_SAMPLE = 6;

const message = (error: unknown) =>
  (error instanceof Error ? error.message : String(error)).split("\n")[0]!.slice(0, 300);

async function inspect(file: string): Promise<unknown> {
  const { exports, stubbed } = await loadModule(file, { stubUnresolved: true, nodePaths });
  const schemas = [];
  const documented: Array<{ name: string; schema: Schema.Top }> = [];
  for (const { name, schema } of collectSchemas(exports)) {
    const entry: Record<string, unknown> = { name };
    schemas.push(entry);
    try {
      entry.export = toExport([{ name, schema }]);
      documented.push({ name, schema });
    } catch (error) {
      entry.documentError = message(error);
      continue;
    }
    try {
      const codec = Schema.toCodecJson(schema);
      const encode = Schema.encodeUnknownExit(codec);
      const decode = Schema.decodeUnknownExit(codec);
      const values = await Effect.runPromise(
        Arbitrary.sampleEffect(Arbitrary.schema(schema), { count: SAMPLES, seed: 7 }).pipe(
          Effect.timeout("10 seconds"),
        ),
      );
      const samples: Array<Json> = [];
      let encodeFailures = 0;
      for (const value of values) {
        const exit = encode(value);
        if (Exit.isSuccess(exit)) samples.push(exit.value as Json);
        else encodeFailures++;
      }
      entry.samples = samples;
      entry.encodeFailures = encodeFailures;
      const next = random(11);
      entry.mutations = samples.slice(0, MUTATED_SAMPLES).flatMap((sample) =>
        mutations(sample, MUTATIONS_PER_SAMPLE, next).map((json) => ({
          json,
          effect: Exit.isSuccess(decode(json)),
        })),
      );
    } catch (error) {
      entry.sampleError = message(error);
    }
  }
  // The whole module in one document, sharing references, as `rsfx rust --from` reads it.
  let moduleExport: unknown;
  try {
    if (documented.length > 0) moduleExport = toExport(documented);
  } catch {
    moduleExport = undefined;
  }
  return { stubbed, schemas, moduleExport };
}

async function judge(file: string, input: string): Promise<unknown> {
  const { exports } = await loadModule(file, { stubUnresolved: true, nodePaths });
  const byName = new Map(collectSchemas(exports).map((entry) => [entry.name, entry.schema]));
  const cases = JSON.parse(readFileSync(input, "utf8")) as Array<{
    name: string;
    original: Json;
    rust: Json;
  }>;
  return cases.map(({ name, original, rust }) => {
    const schema = byName.get(name);
    if (!schema) return { name, verdict: "schema-missing" };
    const decode = Schema.decodeUnknownExit(Schema.toCodecJson(schema));
    const fromRust = decode(rust);
    if (Exit.isFailure(fromRust)) return { name, verdict: "effect-rejects-rust-output" };
    const fromOriginal = decode(original);
    if (Exit.isFailure(fromOriginal)) return { name, verdict: "effect-rejects-own-output" };
    const equivalent = Schema.toEquivalence(schema as Schema.Codec<unknown>)(
      fromOriginal.value,
      fromRust.value,
    );
    return { name, verdict: equivalent ? "equivalent" : "different-value" };
  });
}

const [mode, file, ...rest] = process.argv.slice(2);
try {
  const result = mode === "inspect" ? await inspect(file!) : await judge(file!, rest[0]!);
  writeFileSync(rest.at(-1)!, JSON.stringify(result));
} catch (error) {
  writeFileSync(rest.at(-1)!, JSON.stringify({ loadError: message(error) }));
}
// Contract modules can leave timers or servers running; the result is written, so stop here.
process.exit(0);
