---
title: "Databases with rsfx::sql"
description: "rsfx::sql on sqlx: queries, transactions that roll back on cancel, rows decoded through a schema, and Effect's migrations."
---

`rsfx::sql` is Effect's `effect/sql` for Rust, on
[sqlx](https://docs.rs/sqlx/0.9). sqlx stays the engine and keeps checking
queries at compile time. rsfx adds what an Effect service gets from `SqlClient`:

- every statement is a span in the trace of the RPC call that ran it;
- a transaction that is cancelled has rolled back before the cancel completes;
- errors are classified as Effect classifies them (`UniqueViolation`,
  `ConstraintError`, ...);
- rows decode through a schema, failing on the first column that breaks a rule;
- migrations run and are recorded exactly as Effect's `Migrator` runs them.

Each database is its own feature, as each is its own package in Effect:
`sql-sqlite` for SQLite. Keep your own `sqlx` dependency, since `query!` expands
to paths into it.

```toml
[dependencies]
rs-effx = { version = "0.0", features = ["sql-sqlite"] }
sqlx = { version = "0.9", default-features = false, features = [
  "macros",
  "runtime-tokio",
  "sqlite",
] }
```

Pass `&sql` where sqlx takes a pool, and `&mut *tx` inside a transaction.
Queries run on `sql.pool()` directly have no spans. A query on the client
inside `with_transaction` fails with a defect that says so: it would run outside
the transaction and wait on its lock. Transactions do not nest. Coming from
`pool.begin()`, move the statements between `begin` and `commit` into the body,
and change `&mut sqlx::Transaction<'_, Sqlite>` parameters to
`&mut rsfx::sql::Transaction<Sqlite>`.

`sql_schema::find_all`, `find_one` and `find_one_option` decode rows through any
type with a schema, imported or derived. With `query!`, the SQL is still checked
at compile time. SQLite returns booleans as integers, as Effect's `node:sqlite`
does, so decode those rows through a row type.

The migrations table is `effect_sql_migrations`, not sqlx's
`_sqlx_migrations`: a database `sqlx::migrate!` migrated runs its migrations
again. `from_file_system(dir)` reads `<id>_<name>.sql` files at run time instead
of `from_record`.

Keep lookups in the database with `BackingPersistence::sql(client)`, Effect's
`Persistence.layerBackingSql`: the same table and rows, so a TypeScript program
on the same file shares them. `request_resolver::persisted` then answers a
batch from it and asks only for what is missing, and
`.stale_while_revalidate(|exit, request| ...)` answers with an old result while
a new one is fetched. The time to live is the longest an answer is kept, stale
or not, and `is_stale` sees only the result and the request, as in Effect: to
judge age, keep the time inside the result.

Watch a query with `sql.reactive(keys, query)`, Effect's `Reactivity` on the
client. A write marks the keys it touched, with
`sql.reactivity().mutation(keys, write)` or `.invalidate(keys)`, and every
reactive query on any of those keys runs again. Inside `with_transaction`, the
keys wait for the commit and a rollback drops them, as in Effect. Nothing runs
until the stream is read; then it yields the result, and a new result after each
invalidation. Each run happens in the stream's own fiber, as in Effect, so a
reader that stops pulling never leaves a query holding the connection. A query
that dies makes the reader die with its defect. Writes that land during a run
become one more run after it, and results queue until read. Served from a stream
RPC, it reaches a TypeScript screen as any stream does: the current value, then
each change, and a fresh one on reconnect. Keys are strings: Effect's
`{ users: [1] }` is `["users", "users:1"]`. Share one `Reactivity` between
clients, or with code that writes outside SQL, with `with_reactivity`.
