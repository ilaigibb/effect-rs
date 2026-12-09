# Databases with `rsfx::sql`

`rsfx::sql` is Effect's `effect/sql` for Rust, on [sqlx](https://docs.rs/sqlx/0.9). sqlx stays the engine and keeps checking your queries at compile time. rsfx adds what an Effect service gets from `SqlClient`:

- every statement is a span in the trace of the RPC call that ran it;
- a transaction that is cancelled has rolled back before the cancel completes;
- errors are classified as Effect classifies them (`UniqueViolation`, `ConstraintError`, ...);
- rows can decode through a contract's schema, failing on the first column that breaks a rule;
- migrations run and are recorded exactly as Effect's `Migrator` runs them.

## Install

```toml
[dependencies]
rsfx = { version = "0.1", features = ["sql-sqlite"] }
sqlx = { version = "0.9", default-features = false, features = [
  "macros",
  "runtime-tokio",
  "sqlite",
] }
```

Keep your own `sqlx` dependency: `query!` expands to paths into it.

## Open a client

```rust
use rsfx::sql_sqlite::sqlite_client::{self, SqliteClientConfig};

let sql = sqlite_client::make(SqliteClientConfig {
    filename: "app.db".into(),
    ..Default::default()
})
.await?;
```

`make` opens the database as `@effect/sql-sqlite-node` does: WAL, a five second busy timeout, and `BEGIN IMMEDIATE` transactions. To tune the pool yourself, open it with sqlx and wrap it: `sqlite_client::from_pool(pool)`.

## Run queries

Pass `&sql` where sqlx takes a pool. Functions that take `impl sqlx::Executor<'_, Database = Sqlite>` accept it unchanged.

```rust
let todos = sqlx::query!("SELECT id, title FROM todos").fetch_all(&sql).await?;
```

A sqlx error converts into `SqlError` with `?`. Queries run on `sql.pool()` directly have no spans.

## Transactions

```rust
let id = sql
    .with_transaction(async |tx| {
        sqlx::query!("INSERT INTO todos (title) VALUES (?)", title).execute(&mut *tx).await?;
        sqlx::query_scalar!("SELECT last_insert_rowid()").fetch_one(&mut *tx).await
            .map_err(SqlError::from)
    })
    .await?;
```

It commits when the body returns `Ok` and rolls back when it returns `Err`. Inside an RPC handler, a cancelled call waits for the rollback before it reports back. Run every query of the transaction on `&mut *tx`. A query or another `with_transaction` on the same client inside the body fails the fiber with a defect that says so: it would run outside the transaction and wait on its lock. Transactions do not nest.

Coming from `pool.begin()`: move the statements between `begin` and `commit` into the body, and change `&mut sqlx::Transaction<'_, Sqlite>` parameters to `&mut rsfx::sql::Transaction<Sqlite>`.

## Decode rows through a contract

```rust
use rsfx::sql::sql_schema;

let todos: Vec<Todo> = sql_schema::find_all(sqlx::query!("SELECT * FROM todos"), &sql).await?;
```

`Todo` is any type with a schema: imported from TypeScript or derived. A row that does not match fails with Effect's message, naming the row and column: `Expected a value with a length of at least 1\n  at [2]["title"]`. `find_one` and `find_one_option` read the first row. With `query!`, the SQL is still checked at compile time; the rows decode through `Todo`'s schema instead of `query!`'s record.

## Migrations

```rust
use rsfx::sql_sqlite::sqlite_migrator::{self, MigratorOptions};

let ran = sqlite_migrator::run(
    &sql,
    MigratorOptions::new(sqlite_migrator::from_record([
        ("001_init", include_str!("../migrations/001_init.sql")),
    ])),
)
.await?;
```

Migrations are named `<id>_<name>` and recorded in `effect_sql_migrations`, as Effect's are. Every migration newer than the latest recorded one runs in one transaction; if one fails, none is kept. `from_file_system(dir)` reads the `<id>_<name>.sql` files of a directory at run time instead.

The table is not sqlx's `_sqlx_migrations`: a database migrated by `sqlx::migrate!` runs its migrations again under the Migrator.
