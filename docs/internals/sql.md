# `rsfx::sql`

`effect/sql` on sqlx. [`rsfx::sql`](../../packages/effect/core/src/sql.rs) is the core and `rsfx-sql-sqlite` the SQLite driver, as `effect/sql` and `@effect/sql-sqlite-node` split. The conformance test ([`conformance.rs`](../../packages/sql/sqlite/tests/conformance.rs)) runs [`cases.json`](../../conformance/sql/cases.json) through both and expects the same rows, errors and migration results.

## The client is a sqlx `Executor`

Effect builds statements with its own template; Rust already has sqlx's `query!`, which checks SQL at compile time. So rsfx does not build statements. `&SqlClient` and `&mut Transaction` implement sqlx's `Executor`, and each call opens the statement's span and hands the query to the pool or connection underneath. Existing sqlx code moves over by passing `&sql` where it passed a pool.

sqlx's `Executor` gains a required `describe` method when `sqlx-core/offline` is on, which `query!` turns on. A crate cannot know whether a user enabled it, so `rsfx::sql` always turns it on and always implements `describe`.

Generic code cannot name `&mut DB::Connection: Executor` without the bound spreading to every caller (sqlx's own `Transaction` hits the same wall), so [`Dialect`](../../packages/effect/core/src/sql/statement.rs) hands out the connection and pool as executors. Dialects live in `rsfx::sql` behind a feature, as Effect keeps its compilers and `classifySqliteError` in `effect/sql`: the orphan rule forbids implementing `Dialect` for `sqlx::Sqlite` in the driver crate, and `From<sqlx::Error> for SqlError` must recognize each driver's error type to classify it.

## Rollback before the cancel completes

sqlx rolls back a dropped transaction by queueing the `ROLLBACK` on the connection; the drop returns before the database has run it. `with_transaction` instead keeps the open transaction in a slot that the body borrows and an [`ensuring`](../../packages/effect/core/src/fiber.rs) finalizer owns. An interrupted fiber drops the body, then runs the finalizer, which rolls back, and only then reports its exit. `BEGIN`, commit and the error-path rollback run `uninterruptible`; only waiting for a connection can be interrupted, as in Effect. Outside a fiber (a losing `select!` branch), the finalizer is detached onto the runtime, so the rollback still runs but nothing waits for it.

## Rows decode as JavaScript values

Effect's `SqlSchema` decodes the JavaScript values `node:sqlite` hands it with the schema itself, not its JSON codec: a text value in a `Schema.Number` column says `Expected number`, and a `Schema.Date` never takes text. So `SqlSchema` here decodes with [`schema::decode_js`](../../packages/effect/core/src/schema.rs), the parser's `Input::Js`. Each dialect turns a row into JSON: integers and reals are numbers, text is a string, and what JSON can't hold comes as its JSON codec's string, an infinite real as `"Infinity"` and a blob as base64. A text value that spells one of those reads as one, where Effect would reject it.

## Accepted gaps

- Every statement error has the message `Failed to execute statement` and operation `execute`. `node:sqlite` prepares and runs in two calls and says `Failed to prepare statement` for a syntax error; sqlx does both in one and does not say which failed. The reason, constraint and the database's message match.
- Inside a transaction body, Effect runs the client's statements in the transaction and turns an inner `withTransaction` into a savepoint. Here the body's statements go through `&mut *tx`, and a statement or transaction on the client itself dies with a message naming the fix: it would take another connection and wait on the transaction's write lock. Routing it would mean sharing the borrowed connection behind a lock for every statement.
- `SqlResolver`, `SqlStream`, `SqlModel` and the statement template are not ported. sqlx streams rows already, and the others have not been needed.
