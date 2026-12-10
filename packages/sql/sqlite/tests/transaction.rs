//! `with_transaction` commits, rolls back on `Err`, and, interrupted, has rolled back by the time
//! the interrupt completes.

use std::path::PathBuf;
use std::time::Duration;

use rsfx::sql::{ReasonKind, SqlError};
use rsfx::{Exit, Fiber};
use rsfx_sql_sqlite::sqlite_client::{self, SqliteClient, SqliteClientConfig};

/// A database file of its own, removed on drop.
struct TempDb(PathBuf);

impl TempDb {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("rsfx-sql-{name}-{}.db", std::process::id()));
        // A process with the same id may have left one behind.
        let db = Self(path);
        db.remove();
        db
    }

    /// A client that fails at once on a locked database instead of waiting.
    async fn client(&self) -> SqliteClient {
        sqlite_client::make(SqliteClientConfig {
            filename: self.0.clone(),
            busy_timeout: Some(Duration::ZERO),
            ..Default::default()
        })
        .await
        .unwrap()
    }
}

impl TempDb {
    fn remove(&self) {
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{suffix}", self.0.display()));
        }
    }
}

impl Drop for TempDb {
    fn drop(&mut self) {
        self.remove();
    }
}

async fn count(sql: &SqliteClient) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM todos")
        .fetch_one(sql)
        .await
        .unwrap()
}

async fn setup(db: &TempDb) -> SqliteClient {
    let sql = db.client().await;
    sqlx::query("CREATE TABLE IF NOT EXISTS todos (title TEXT NOT NULL)")
        .execute(&sql)
        .await
        .unwrap();
    sql
}

/// SQLite cannot stop a running statement, so the interrupt arrives while the connection is
/// still busy with a long query and has the `ROLLBACK` queued behind it. A rollback that is only
/// queued, as sqlx's drop does it, still holds the write lock when the interrupt returns.
#[tokio::test]
async fn an_interrupted_transaction_has_rolled_back_when_the_interrupt_completes() {
    let db = TempDb::new("interrupt");
    let sql = setup(&db).await;
    let other = db.client().await;
    let (inserted_tx, inserted) = tokio::sync::oneshot::channel();
    let fiber = Fiber::spawn({
        let sql = sql.clone();
        async move {
            sql.with_transaction(async |tx| {
                sqlx::query("INSERT INTO todos (title) VALUES ('half done')")
                    .execute(&mut *tx)
                    .await?;
                inserted_tx.send(()).unwrap();
                sqlx::query(
                    "WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM n WHERE x < 5000000) \
                     SELECT count(*) FROM n",
                )
                .execute(&mut *tx)
                .await?;
                std::future::pending::<()>().await;
                Ok::<_, SqlError>(())
            })
            .await
        }
    });
    // On this single-threaded runtime the long query has reached the connection by now.
    inserted.await.unwrap();
    assert!(matches!(fiber.interrupt().await, Exit::Failure { .. }));

    // `other` never waits on a lock: it can write only if the rollback has already run.
    sqlx::query("INSERT INTO todos (title) VALUES ('next')")
        .execute(&other)
        .await
        .unwrap();
    assert_eq!(count(&other).await, 1);
}

#[tokio::test]
async fn the_client_inside_its_own_transaction_fails_loudly() {
    let db = TempDb::new("inside");
    let sql = setup(&db).await;
    let fiber = Fiber::spawn({
        let sql = sql.clone();
        async move {
            let outer = sql.clone();
            sql.with_transaction(async |_| Ok::<_, SqlError>(count(&outer).await))
                .await
        }
    });
    let Exit::Failure { cause } = fiber.join().await else {
        panic!("a query on the client inside its transaction must not run");
    };
    assert!(format!("{cause:?}").contains("&mut *tx"), "{cause:?}");
}

#[tokio::test]
async fn a_transaction_commits_on_ok_and_rolls_back_on_err() {
    let db = TempDb::new("outcome");
    let sql = setup(&db).await;

    let title = sql
        .with_transaction(async |tx| {
            sqlx::query("INSERT INTO todos (title) VALUES ('kept')")
                .execute(&mut *tx)
                .await?;
            sqlx::query_scalar::<_, String>("SELECT title FROM todos")
                .fetch_one(&mut *tx)
                .await
                .map_err(SqlError::from)
        })
        .await
        .unwrap();
    assert_eq!(title, "kept");

    let failed = sql
        .with_transaction(async |tx| {
            sqlx::query("INSERT INTO todos (title) VALUES ('dropped')")
                .execute(&mut *tx)
                .await?;
            sqlx::query("INSERT INTO todos (title) VALUES (NULL)")
                .execute(&mut *tx)
                .await?;
            Ok::<_, SqlError>(())
        })
        .await
        .unwrap_err();
    assert_eq!(failed.reason.kind, ReasonKind::ConstraintError);
    assert_eq!(count(&sql).await, 1);
}
