#!/usr/bin/env node
// Runs every case in cases.json through Effect's effect/sql on SQLite (@effect/sql-sqlite-node)
// and prints each step's outcome as JSON. crates/rsfx-sql-sqlite/tests/conformance.rs runs the
// same cases through rsfx::sql and expects the same outcomes.
//
//   node conformance/sql/effect.ts

import { SqliteClient, SqliteMigrator } from "@effect/sql-sqlite-node";
import { Effect, Option, Schema } from "effect";
import { Migrator, SqlClient, SqlError, SqlSchema } from "effect/sql";
import { readFileSync } from "node:fs";
import { join } from "node:path";

/** The contract the schema steps decode rows into. */
const Todo = Schema.Struct({
  id: Schema.Int,
  title: Schema.String.check(Schema.isMinLength(1)),
  done: Schema.Number,
});

type Step =
  | { readonly execute: string; readonly params?: ReadonlyArray<unknown> }
  | { readonly findAll: string }
  | { readonly findOne: string }
  | { readonly findOneOption: string }
  | { readonly migrate: Record<string, ReadonlyArray<string>> };

interface Case {
  readonly name: string;
  readonly steps: ReadonlyArray<Step>;
}

/** A value in JSON's terms: bytes as the base64 that `Schema.Uint8Array`'s JSON codec writes. */
const json = (value: unknown): unknown => {
  if (value instanceof Uint8Array) return Buffer.from(value).toString("base64");
  if (Array.isArray(value)) return value.map(json);
  if (value !== null && typeof value === "object")
    return Object.fromEntries(Object.entries(value).map(([key, item]) => [key, json(item)]));
  return value;
};

const sqlError = (error: SqlError.SqlError) => ({
  tag: error.reason._tag,
  constraint: error.reason._tag === "UniqueViolation" ? error.reason.constraint : undefined,
  cause: error.reason.cause instanceof Error ? error.reason.cause.message : undefined,
  retryable: error.isRetryable,
});

const decoded = <A, E, R>(effect: Effect.Effect<A, E, R>) =>
  effect.pipe(
    Effect.map((value) => ({ value: json(value) })),
    Effect.catch((error: unknown) => {
      if (SqlError.isSqlError(error)) return Effect.succeed({ error: sqlError(error) });
      if (Schema.isSchemaError(error)) return Effect.succeed({ schemaError: error.message });
      if (error instanceof Error && error.name === "NoSuchElementError")
        return Effect.succeed({ noSuchElement: true });
      return Effect.die(error);
    }),
  );

const runStep = (step: Step) =>
  Effect.gen(function* () {
    const sql = yield* SqlClient.SqlClient;
    if ("execute" in step) {
      return yield* sql.unsafe(step.execute, step.params ?? []).pipe(
        Effect.map((rows) => ({ rows: json(rows) })),
        Effect.catchTag("SqlError", (error) => Effect.succeed({ error: sqlError(error) })),
      );
    }
    if ("findAll" in step) {
      const find = SqlSchema.findAll({
        Request: Schema.Void,
        Result: Todo,
        execute: () => sql.unsafe(step.findAll),
      });
      return yield* decoded(find(undefined));
    }
    if ("findOne" in step) {
      const find = SqlSchema.findOne({
        Request: Schema.Void,
        Result: Todo,
        execute: () => sql.unsafe(step.findOne),
      });
      return yield* decoded(find(undefined));
    }
    if ("findOneOption" in step) {
      const find = SqlSchema.findOneOption({
        Request: Schema.Void,
        Result: Todo,
        execute: () => sql.unsafe(step.findOneOption),
      });
      return yield* decoded(Effect.map(find(undefined), Option.getOrNull));
    }
    const migrations = Object.fromEntries(
      Object.entries(step.migrate).map(([key, statements]) => [
        key,
        Effect.forEach(statements, (statement) => sql.unsafe(statement), { discard: true }),
      ]),
    );
    return yield* SqliteMigrator.run({ loader: Migrator.fromRecord(migrations) }).pipe(
      Effect.map((completed) => ({ completed })),
      Effect.catchTag("MigrationError", (error) =>
        Effect.succeed({
          migrationError: {
            kind: error.kind,
            message: error.message,
            cause: SqlError.isSqlError(error.cause) ? error.cause.reason._tag : undefined,
          },
        }),
      ),
      Effect.catchTag("SqlError", (error) => Effect.succeed({ error: sqlError(error) })),
    );
  });

const cases: ReadonlyArray<Case> = JSON.parse(
  readFileSync(join(import.meta.dirname, "cases.json"), "utf8"),
);

const outcomes: Record<string, ReadonlyArray<unknown>> = {};
for (const { name, steps } of cases) {
  outcomes[name] = await Effect.runPromise(
    Effect.forEach(steps, runStep).pipe(
      Effect.provide(SqliteClient.layer({ filename: ":memory:" })),
    ),
  );
}
console.log(JSON.stringify(outcomes));
