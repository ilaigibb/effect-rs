# Databases with rsfx::sql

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
rsfx = { version = "0.1", features = ["sql-sqlite"] }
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

## A repository on SQLite

Open the database, migrate it, and keep the queries in one struct the RPC handlers call, as an
Effect app keeps them in a repository service. `&sql` goes wherever sqlx takes a pool.

```rust
use rsfx::import;
use rsfx::schema::Schema;
use rsfx::sql::sql_schema::{self, SqlSchemaError};
use rsfx::sql_sqlite::sqlite_client::{self, SqliteClient, SqliteClientConfig};
use rsfx::sql_sqlite::sqlite_migrator::{self, MigratorOptions};
use serde::{Deserialize, Serialize};

import!({ Todo } from "@acme/contracts/todos");

/// A row as SQLite returns it: `done` is an integer, as it is to Effect's `node:sqlite`. Rows
/// decode through its schema, so a title the contract would reject fails here, not later.
#[derive(Schema, Serialize, Deserialize)]
struct TodoRow {
    // SQLite row ids stay far below 2^53, so they cross as plain numbers.
    #[schema(safe_int)]
    id: i64,
    #[schema(check(is_min_length(1), is_max_length(120)))]
    title: String,
    done: u8,
}

impl From<TodoRow> for Todo {
    fn from(row: TodoRow) -> Self {
        Todo {
            id: row.id.to_string(),
            title: row.title,
            done: row.done != 0,
        }
    }
}

struct TodoRepo {
    sql: SqliteClient,
}

impl TodoRepo {
    async fn open(filename: &str) -> Result<Self, Box<dyn std::error::Error>> {
        // WAL, a five second busy timeout and `BEGIN IMMEDIATE`, as `@effect/sql-sqlite-node`.
        let sql = sqlite_client::make(SqliteClientConfig {
            filename: filename.into(),
            ..Default::default()
        })
        .await?;
        // Recorded in `effect_sql_migrations`, as Effect's `Migrator` records them. Every new
        // migration runs in one transaction: if one fails, none is kept.
        let migrations = sqlite_migrator::from_record([(
            "001_create_todos",
            "CREATE TABLE todos (id INTEGER PRIMARY KEY, title TEXT NOT NULL, done INTEGER NOT NULL DEFAULT 0)",
        )]);
        sqlite_migrator::run(&sql, MigratorOptions::new(migrations)).await?;
        Ok(Self { sql })
    }

    async fn list(&self) -> Result<Vec<Todo>, SqlSchemaError> {
        // Each statement is a span in the trace of the RPC call that ran it.
        let query = sqlx::query("SELECT id, title, done FROM todos ORDER BY id");
        let rows: Vec<TodoRow> = sql_schema::find_all(query, &self.sql).await?;
        Ok(rows.into_iter().map(Todo::from).collect())
    }

    async fn add(&self, title: &str) -> Result<Todo, SqlSchemaError> {
        // Commits on `Ok`, rolls back on `Err`. If the RPC call is interrupted part way, the
        // rollback finishes before the interrupt does. Run every statement on `tx`.
        self.sql
            .with_transaction(async |tx| {
                let inserted =
                    sqlx::query("INSERT INTO todos (title) VALUES (?) RETURNING id, title, done")
                        .bind(title);
                let row: TodoRow = sql_schema::find_one(inserted, &mut *tx).await?;
                Ok(Todo::from(row))
            })
            .await
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let todos = TodoRepo::open(":memory:").await?;
    todos.add("Ship it").await?;
    // An empty title breaks `TodoRow`'s check, with Effect's message naming the row and column.
    if let Err(error) = todos.add("").await {
        println!("{error}");
    }
    println!("{} todos", todos.list().await?.len());
    Ok(())
}
```
