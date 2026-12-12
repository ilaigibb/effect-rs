/**
 * A keyed list that a Rust `rsfx::LiveMap` serves: every row once, then one change at a time.
 *
 * A stream RPC whose success is `LiveMap.Change(Row, Id)` sends a `Snapshot` of every row, then an
 * `Upsert` or `Remove` per change, and a fresh `Snapshot` whenever the reader fell behind or
 * reconnects. Rust imports the schema as `rsfx::MapChange<Row, Id>`. A screen folds the changes
 * into a map with `applyChange`, which keeps the objects of rows that did not change.
 *
 * @since 0.1.0
 */
import * as Equal from "effect/Equal";
import * as Schema from "effect/Schema";

/**
 * One change to a keyed list, as Rust's `rsfx::MapChange` sends it.
 *
 * @since 0.1.0
 */
export type Change<Row, Id> =
  | { readonly _tag: "Snapshot"; readonly rows: ReadonlyArray<Row> }
  | { readonly _tag: "Upsert"; readonly row: Row }
  | { readonly _tag: "Remove"; readonly id: Id };

/**
 * The schema of a change to a list of `row`s keyed by `id`. Its mark tells `rsfx::import!` it is
 * `rsfx::MapChange<Row, Id>`, and where in the union each type parameter sits.
 *
 * @since 0.1.0
 */
export const Change = <Row extends Schema.Top, Id extends Schema.Top>(row: Row, id: Id) =>
  Schema.Union([
    Schema.TaggedStruct("Snapshot", { rows: Schema.Array(row) }),
    Schema.TaggedStruct("Upsert", { row }),
    Schema.TaggedStruct("Remove", { id }),
  ]).annotate({
    "rsfx/rust": "rsfx::MapChange",
    "rsfx/rustParameters": [
      [1, "row"],
      [2, "id"],
    ],
  });

/**
 * Applies `change` to `rows`, keyed by `idOf`, for `Stream.mapAccum`. A row equal to the one it
 * replaces (`Equal.equals`) keeps the old object, and a change that changes nothing answers `rows`
 * itself, so views of unchanged rows are not built again. Ids are `Map` keys, so make them strings
 * or numbers.
 *
 * @since 0.1.0
 */
export const applyChange = <Row, Id>(
  rows: ReadonlyMap<Id, Row>,
  change: Change<Row, Id>,
  idOf: (row: Row) => Id,
): ReadonlyMap<Id, Row> => {
  switch (change._tag) {
    case "Snapshot": {
      const next = new Map<Id, Row>();
      let same = change.rows.length === rows.size;
      const kept = rows.keys();
      for (const row of change.rows) {
        const id = idOf(row);
        const old = rows.get(id);
        const keep = rows.has(id) && Equal.equals(old, row);
        // `has` makes `old` a `Row`, even when `Row` admits `undefined`.
        next.set(id, keep ? (old as Row) : row);
        same = same && keep && kept.next().value === id;
      }
      return same ? rows : next;
    }
    case "Upsert": {
      const id = idOf(change.row);
      if (rows.has(id) && Equal.equals(rows.get(id), change.row)) return rows;
      return new Map(rows).set(id, change.row);
    }
    case "Remove": {
      if (!rows.has(change.id)) return rows;
      const next = new Map(rows);
      next.delete(change.id);
      return next;
    }
  }
};
