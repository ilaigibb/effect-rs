//! Serves the TypeScript `SettingsRpcs` from SQLite with `sql.reactive`, for reactive.test.ts. The
//! database is the file `SETTINGS_DB` names, so the settings outlive a restart.

use futures_util::StreamExt;
use rsfx::http::http::Method;
use rsfx::http::{HttpRouter, HttpServer};
use rsfx::import;
use rsfx::rpc::{RpcSerialization, RpcServer};
use rsfx::sql::SqlError;
use rsfx::sql_sqlite::sqlite_client::{self, SqliteClient, SqliteClientConfig};

import!({ SettingsRpcs } from "@acme/contracts");

use settings_rpcs::*;

async fn get(sql: SqliteClient, section: String) -> Result<String, SqlError> {
    let value: Option<String> = sqlx::query_scalar("SELECT value FROM settings WHERE section = ?")
        .bind(section)
        .fetch_optional(&sql)
        .await?;
    Ok(value.unwrap_or_else(|| "{}".to_owned()))
}

fn server(sql: SqliteClient) -> RpcServer {
    RpcServer::builder::<SettingsRpcs>()
        .handle_stream({
            let sql = sql.clone();
            move |SettingsWatch { section }, _| {
                let reader = sql.clone();
                let key = format!("settings:{section}");
                sql.reactive([key], move || get(reader.clone(), section.clone()))
                    .map(|value| Ok(value.expect("the settings table is readable")))
            }
        })
        .handle(move |SettingsSet { section, value }, _| {
            let sql = sql.clone();
            async move {
                let key = format!("settings:{section}");
                let write =
                    sqlx::query("INSERT OR REPLACE INTO settings (section, value) VALUES (?, ?)")
                        .bind(section)
                        .bind(value)
                        .execute(&sql);
                sql.reactivity()
                    .mutation([key], async { Ok::<_, SqlError>(write.await.map(drop)?) })
                    .await
                    .expect("the write runs");
                Ok(())
            }
        })
        .build()
        .expect("every RPC has a handler")
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let sql = sqlite_client::make(SqliteClientConfig {
        filename: std::env::var("SETTINGS_DB")?.into(),
        ..Default::default()
    })
    .await?;
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS settings (section TEXT PRIMARY KEY, value TEXT NOT NULL)",
    )
    .execute(&sql)
    .await?;
    let server = server(sql);
    let router = HttpRouter::new()
        .add(
            Method::GET,
            "/rpc",
            server.websocket_handler(RpcSerialization::Json),
        )
        .expect("a valid route");
    tokio::select! {
        served = HttpServer::bind("127.0.0.1:0").await?.serve(router) => served?,
        () = rsfx::shutdown_signal() => {}
    }
    server.shutdown().await;
    Ok(())
}
