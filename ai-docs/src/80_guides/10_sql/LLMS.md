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
        // One connection, WAL, a five second busy timeout and `BEGIN IMMEDIATE`, as
        // `@effect/sql-sqlite-node`.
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

## Watching a query with sql.reactive

Writes invalidate keys and `sql.reactive` runs its query again on them, as Effect's
`Reactivity` and `sql.reactive`. Served from a stream RPC, the screen gets the rows now, then
the rows after every write, and holds them in a `Query` like any other stream.

```rust
use futures_util::StreamExt;
use rsfx::import;
use rsfx::rpc::{RpcClient, RpcServer};
use rsfx::sql::SqlError;
use rsfx::sql_sqlite::sqlite_client::{self, SqliteClient, SqliteClientConfig};

import!({ Todo, TodoNotFound, TodoRpcs } from "@acme/contracts/todos");

use todo_rpcs::*;

type Row = (i64, String, bool);

fn todo((id, title, done): Row) -> Todo {
    Todo {
        id: id.to_string(),
        title,
        done,
    }
}

async fn list(sql: SqliteClient) -> Result<Vec<Todo>, SqlError> {
    let rows: Vec<Row> = sqlx::query_as("SELECT id, title, done FROM todos ORDER BY id")
        .fetch_all(&sql)
        .await?;
    Ok(rows.into_iter().map(todo).collect())
}

async fn add(sql: &SqliteClient, title: String) -> Result<Todo, SqlError> {
    // `mutation` invalidates its keys once the write succeeds.
    let insert = sqlx::query_as("INSERT INTO todos (title) VALUES (?) RETURNING id, title, done")
        .bind(title)
        .fetch_one(sql);
    let row: Row = sql
        .reactivity()
        .mutation(["todos"], async { Ok::<_, SqlError>(insert.await?) })
        .await?;
    Ok(todo(row))
}

async fn complete(sql: &SqliteClient, id: String) -> Result<Option<Todo>, SqlError> {
    sql.with_transaction(async |tx| {
        let row: Option<Row> =
            sqlx::query_as("UPDATE todos SET done = TRUE WHERE id = ? RETURNING id, title, done")
                .bind(&id)
                .fetch_optional(&mut *tx)
                .await?;
        // Inside a transaction, `invalidate` waits for the commit, and a rollback drops it.
        sql.reactivity().invalidate(["todos"]);
        Ok(row.map(todo))
    })
    .await
}

fn server(sql: SqliteClient) -> RpcServer {
    RpcServer::builder::<TodoRpcs>()
        .handle_stream({
            let sql = sql.clone();
            move |_: WatchTodos, _| {
                // The query runs once the stream is read and after each write to "todos", in
                // its own fiber. Writes during a run become one more run after it.
                let reader = sql.clone();
                sql.reactive(["todos"], move || list(reader.clone()))
                    .map(|todos| Ok(todos.expect("the todos table is readable")))
            }
        })
        .handle({
            let sql = sql.clone();
            move |AddTodo { title }, _| {
                let sql = sql.clone();
                async move { Ok(add(&sql, title).await.expect("the insert runs")) }
            }
        })
        .handle({
            let sql = sql.clone();
            move |CompleteTodo { id }, _| {
                let sql = sql.clone();
                async move {
                    let done = complete(&sql, id.clone()).await.expect("the update runs");
                    Ok(done.ok_or(CompleteTodoError::from(TodoNotFound { id }))?)
                }
            }
        })
        .handle(move |GetTodo { id }, _| {
            let sql = sql.clone();
            async move {
                let todos = list(sql).await.expect("the todos table is readable");
                let found = todos.into_iter().find(|todo| todo.id == id);
                Ok(found.ok_or(TodoNotFound { id })?)
            }
        })
        .build()
        .expect("every RPC has a handler")
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let sql = sqlite_client::make(SqliteClientConfig {
        filename: ":memory:".into(),
        ..Default::default()
    })
    .await?;
    sqlx::query("CREATE TABLE todos (id INTEGER PRIMARY KEY, title TEXT NOT NULL, done BOOLEAN NOT NULL DEFAULT FALSE)")
        .execute(&sql)
        .await?;
    let client = RpcClient::<TodoRpcs>::memory(&server(sql));
    let mut todos = client.stream(WatchTodos {});
    println!("{:?}", todos.next().await);
    let added = client
        .call(AddTodo {
            title: "Ship it".into(),
        })
        .await?;
    println!("{:?}", todos.next().await);
    client.call(CompleteTodo { id: added.id }).await?;
    println!("{:?}", todos.next().await);
    Ok(())
}
```
