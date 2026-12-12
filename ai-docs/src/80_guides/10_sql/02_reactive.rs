//! @title Watching a query with sql.reactive
//!
//! Writes invalidate keys and `sql.reactive` runs its query again on them, as Effect's
//! `Reactivity` and `sql.reactive`. Served from a stream RPC, the screen gets the rows now, then
//! the rows after every write, and holds them in a `Query` like any other stream.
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
                // The query runs now and after each write to "todos". Writes that land before the
                // screen takes the next result run it once, so it never falls behind.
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
