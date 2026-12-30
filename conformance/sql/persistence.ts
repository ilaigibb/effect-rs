#!/usr/bin/env node
// Real Effect on a database Rust's `BackingPersistence::sql` wrote: prints what its `Persistence`
// reads of Rust's entries, and writes its own for Rust. Run by
// packages/sql/sqlite/tests/persistence.rs.
//
//   node conformance/sql/persistence.ts <database>

import { SqliteClient } from "@effect/sql-sqlite-node";
import { Effect, Exit, Layer, Schema } from "effect";
import { Persistable, Persistence } from "effect/persistence";

class GetProject extends Persistable.Class<{ payload: { id: string } }>()("GetProject", {
  primaryKey: ({ id }) => `GetProject:${id}`,
  success: Schema.Struct({ title: Schema.String, downloads: Schema.Number }),
  error: Schema.String,
}) {}

const project = (id: string) => new GetProject({ id });

const program = Effect.gen(function* () {
  const persistence = yield* Persistence.Persistence;
  const store = yield* persistence.make({
    storeId: "projects",
    timeToLive: (exit) => (Exit.isSuccess(exit) ? "1 hour" : "Infinity"),
  });
  const fromRust = yield* store.getMany(["found", "failed", "expired", "never"].map(project));
  yield* store.setMany([
    [project("effect-found"), Exit.succeed({ title: "É \"quoted\"", downloads: 1.5 })],
    [project("effect-failed"), Exit.fail("NotFound")],
  ]);
  return fromRust.map((exit) =>
    exit === undefined
      ? null
      : Exit.match(exit, {
          onSuccess: (value) => ({ value }),
          onFailure: (cause) => ({ failure: String(cause) }),
        }),
  );
});

const layer = Persistence.layerSql.pipe(
  Layer.provide(SqliteClient.layer({ filename: process.argv[2]! })),
);
console.log(
  JSON.stringify(await Effect.runPromise(program.pipe(Effect.scoped, Effect.provide(layer)))),
);
