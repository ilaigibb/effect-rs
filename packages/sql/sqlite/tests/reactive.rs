//! `sql.reactive`: a write invalidates its keys, and the queries on them run again.

use std::pin::pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use futures_util::{FutureExt, Stream, StreamExt};
use rsfx::rpc::{RpcClient, RpcSerialization, RpcServer, rpc, rpc_group, serve_socket};
use rsfx::socket::Socket;
use rsfx::sql::SqlError;
use rsfx_sql_sqlite::sqlite_client::{self, SqliteClient, SqliteClientConfig};
use serde::{Deserialize, Serialize};

/// Settings sections as JSON text, one row each, as an app keeps them.
async fn open() -> SqliteClient {
    let sql = sqlite_client::make(SqliteClientConfig {
        filename: ":memory:".into(),
        ..Default::default()
    })
    .await
    .unwrap();
    sqlx::query("CREATE TABLE settings (section TEXT PRIMARY KEY, value TEXT NOT NULL)")
        .execute(&sql)
        .await
        .unwrap();
    for section in ["client", "server"] {
        set(&sql, section, "{}").await.unwrap();
    }
    sql
}

async fn get(sql: SqliteClient, section: &'static str) -> Result<String, SqlError> {
    let value = sqlx::query_scalar("SELECT value FROM settings WHERE section = ?")
        .bind(section)
        .fetch_one(&sql)
        .await?;
    Ok(value)
}

async fn set(sql: &SqliteClient, section: &str, value: &str) -> Result<(), SqlError> {
    let write = sqlx::query("INSERT OR REPLACE INTO settings (section, value) VALUES (?, ?)")
        .bind(section)
        .bind(value)
        .execute(sql);
    sql.reactivity()
        .mutation([format!("settings:{section}")], async {
            Ok(write.await.map(drop)?)
        })
        .await
}

fn watch(
    sql: &SqliteClient,
    section: &'static str,
) -> impl Stream<Item = Result<String, SqlError>> + use<> {
    let client = sql.clone();
    sql.reactive([format!("settings:{section}")], move || {
        get(client.clone(), section)
    })
}

async fn next<S: Stream<Item = Result<String, SqlError>> + Unpin>(stream: &mut S) -> String {
    tokio::time::timeout(Duration::from_secs(5), stream.next())
        .await
        .expect("a result in time")
        .expect("the stream goes on")
        .unwrap()
}

#[tokio::test]
async fn a_write_runs_its_watchers_again() {
    let sql = open().await;
    let mut client = pin!(watch(&sql, "client"));
    assert_eq!(next(&mut client).await, "{}");
    set(&sql, "client", r#"{"memory":4096}"#).await.unwrap();
    assert_eq!(next(&mut client).await, r#"{"memory":4096}"#);
}

#[tokio::test]
async fn other_keys_do_not_run_it_again() {
    let sql = open().await;
    let runs = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&runs);
    let reader = sql.clone();
    let mut client = pin!(sql.reactive(["settings:client"], move || {
        counted.fetch_add(1, Ordering::SeqCst);
        get(reader.clone(), "client")
    }));
    assert_eq!(next(&mut client).await, "{}");
    set(&sql, "server", r#"{"eula":true}"#).await.unwrap();
    set(&sql, "client", r#"{"memory":2048}"#).await.unwrap();
    assert_eq!(next(&mut client).await, r#"{"memory":2048}"#);
    assert_eq!(runs.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn a_new_watcher_gets_the_current_result_first() {
    let sql = open().await;
    set(&sql, "client", r#"{"memory":1024}"#).await.unwrap();
    let mut client = pin!(watch(&sql, "client"));
    assert_eq!(next(&mut client).await, r#"{"memory":1024}"#);
}

#[tokio::test]
async fn quick_writes_end_on_the_last_value() {
    let sql = open().await;
    let mut client = pin!(watch(&sql, "client"));
    assert_eq!(next(&mut client).await, "{}");
    let writer = sql.clone();
    let writes = tokio::spawn(async move {
        for memory in 1..=100 {
            set(&writer, "client", &format!(r#"{{"memory":{memory}}}"#))
                .await
                .unwrap();
        }
    });
    // Runs coalesce, so the watcher may skip values, but never the last.
    let mut seen = 0;
    while next(&mut client).await != r#"{"memory":100}"# {
        seen += 1;
        assert!(seen < 100, "every result is newer than the last");
    }
    writes.await.unwrap();
}

#[tokio::test]
async fn a_transaction_invalidates_when_it_commits() {
    let sql = open().await;
    let mut client = pin!(watch(&sql, "client"));
    assert_eq!(next(&mut client).await, "{}");

    let rolled_back = sql
        .with_transaction(async |tx| {
            sqlx::query("UPDATE settings SET value = 'lost' WHERE section = 'client'")
                .execute(&mut *tx)
                .await?;
            sql.reactivity().invalidate(["settings:client"]);
            Err::<(), _>(SqlError::from(sqlx::Error::RowNotFound))
        })
        .await;
    assert!(rolled_back.is_err());
    // Not invalidated: a run now would answer at once with the row as it was.
    assert!(client.next().now_or_never().is_none());
    let committed = sql.with_transaction(async |tx| {
        sqlx::query("UPDATE settings SET value = 'kept' WHERE section = 'client'")
            .execute(&mut *tx)
            .await?;
        sql.reactivity().invalidate(["settings:client"]);
        Ok::<_, SqlError>(())
    });
    committed.await.unwrap();
    assert_eq!(next(&mut client).await, "kept");
}

#[rpc(tag = "settings.watch", stream, success = String)]
#[derive(Debug, Serialize, Deserialize)]
struct WatchSettings {
    section: String,
}

#[rpc(tag = "settings.set")]
#[derive(Debug, Serialize, Deserialize)]
struct SetSettings {
    section: String,
    value: String,
}

rpc_group!(struct Settings { WatchSettings, SetSettings });

/// A screen watches a section over the wire: the value now, then each new one.
#[tokio::test]
async fn a_stream_rpc_serves_it_across_the_wire() {
    let sql = open().await;
    let server = RpcServer::builder::<Settings>()
        .handle_stream({
            let sql = sql.clone();
            move |WatchSettings { section }, _| {
                let section = if section == "client" {
                    "client"
                } else {
                    "server"
                };
                watch(&sql, section).map(|value| Ok(value.expect("the query runs")))
            }
        })
        .handle(move |SetSettings { section, value }, _| {
            let sql = sql.clone();
            async move {
                set(&sql, &section, &value).await.expect("the write runs");
                Ok(())
            }
        })
        .build()
        .unwrap();
    let (near, far) = tokio::io::duplex(64 * 1024);
    tokio::spawn(serve_socket(
        server,
        Socket::from_stream(far),
        RpcSerialization::Ndjson,
    ));
    let screen = RpcClient::<Settings>::socket(Socket::from_stream(near), RpcSerialization::Ndjson);

    let mut client = screen.stream(WatchSettings {
        section: "client".into(),
    });
    assert_eq!(client.next().await, Some(Ok("{}".to_owned())));
    let set = SetSettings {
        section: "client".into(),
        value: r#"{"memory":8192}"#.into(),
    };
    screen.call(set).await.unwrap();
    assert_eq!(
        client.next().await,
        Some(Ok(r#"{"memory":8192}"#.to_owned()))
    );
}
