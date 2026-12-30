//! Effect's `Persistence.layerBackingSql` on SQLite.

use std::collections::HashMap;
use std::time::Duration;

use futures_core::future::BoxFuture;
use serde_json::Value;
use sqlx::Sqlite;

use super::{Backing, BackingPersistence, PersistenceError, Result, StoredEntry, millis};
use crate::sql::{SqlClient, SqlError};
use crate::{FiberSet, Never, clock, json};

// Effect's `sqlCleanupBatchSize`, `cleanupBatchDelay` and `cleanupInterval`.
const CLEANUP_BATCH_SIZE: u32 = 1000;
const CLEANUP_BATCH_DELAY: Duration = Duration::from_millis(10);
const CLEANUP_INTERVAL: Duration = Duration::from_secs(5 * 60);

impl BackingPersistence {
    /// Effect's `layerBackingSql` on SQLite: every store in the table `effect_persistence` of
    /// `client`, created when missing, so a TypeScript program on the same database shares the
    /// entries. Expired ones are deleted now and every 5 minutes, until the last clone drops.
    pub async fn sql(client: SqlClient<Sqlite>) -> std::result::Result<Self, SqlError> {
        sqlx::query(
            "CREATE TABLE IF NOT EXISTS effect_persistence (
                store_id TEXT NOT NULL,
                id TEXT NOT NULL,
                value TEXT NOT NULL,
                expires INTEGER,
                PRIMARY KEY (store_id, id)
            )",
        )
        .execute(&client)
        .await?;
        sqlx::query(
            "CREATE INDEX IF NOT EXISTS effect_persistence_expires_idx
            ON effect_persistence (expires) WHERE expires IS NOT NULL",
        )
        .execute(&client)
        .await?;
        let cleanup = FiberSet::new();
        cleanup.run(clean_up(client.clone()));
        Ok(Self::over(Sql {
            client,
            _cleanup: cleanup,
        }))
    }
}

struct Sql {
    client: SqlClient<Sqlite>,
    /// Interrupts the cleanup when dropped.
    _cleanup: FiberSet,
}

async fn clean_up(client: SqlClient<Sqlite>) -> std::result::Result<(), Never> {
    loop {
        if let Err(error) = delete_expired(&client).await {
            tracing::warn!(%error, "Failed to clean up expired persistence entries");
        }
        clock::sleep(CLEANUP_INTERVAL).await;
    }
}

/// In batches, so other writers get their turn.
async fn delete_expired(client: &SqlClient<Sqlite>) -> sqlx::Result<()> {
    let now = millis(clock::now());
    loop {
        let deleted = sqlx::query(
            "DELETE FROM effect_persistence WHERE rowid IN (
                SELECT rowid FROM effect_persistence
                WHERE expires IS NOT NULL AND expires <= ? LIMIT ?
            )",
        )
        .bind(now)
        .bind(CLEANUP_BATCH_SIZE)
        .execute(client)
        .await?;
        if deleted.rows_affected() < u64::from(CLEANUP_BATCH_SIZE) {
            return Ok(());
        }
        clock::sleep(CLEANUP_BATCH_DELAY).await;
    }
}

// Keys and entries are bound as one JSON array, so a statement takes any number of them.
impl Backing for Sql {
    fn get_many<'a>(
        &'a self,
        store_id: &'a str,
        keys: &'a [String],
        now: f64,
    ) -> BoxFuture<'a, Result<Vec<Option<Value>>>> {
        Box::pin(async move {
            const FAILED: &str = "Failed to getMany from backing store";
            let ids =
                json::to_string(keys).map_err(|error| PersistenceError::new(FAILED, error))?;
            let rows: Vec<(String, String)> = sqlx::query_as(
                "SELECT id, value FROM effect_persistence
                WHERE store_id = ? AND id IN (SELECT value FROM json_each(?))
                AND (expires IS NULL OR expires > ?)",
            )
            .bind(store_id)
            .bind(ids)
            .bind(now)
            .fetch_all(&self.client)
            .await
            .map_err(|error| PersistenceError::new(FAILED, error))?;
            let values: HashMap<String, Value> = rows
                .into_iter()
                .filter_map(|(id, value)| Some((id, serde_json::from_str(&value).ok()?)))
                .collect();
            Ok(keys.iter().map(|key| values.get(key).cloned()).collect())
        })
    }

    fn set_many<'a>(
        &'a self,
        store_id: &'a str,
        entries: Vec<StoredEntry>,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            const FAILED: &str = "Failed to setMany in backing store";
            let entries = entries
                .into_iter()
                .map(|(key, value, expires)| Ok((key, json::to_string(&value)?, expires)))
                .collect::<serde_json::Result<Vec<_>>>()
                .and_then(|entries| json::to_string(&entries))
                .map_err(|error| PersistenceError::new(FAILED, error))?;
            // SQLite reads `ON` as a join's without the `WHERE`.
            sqlx::query(
                "INSERT INTO effect_persistence (store_id, id, value, expires)
                SELECT ?, json_extract(value, '$[0]'), json_extract(value, '$[1]'), json_extract(value, '$[2]')
                FROM json_each(?) WHERE true
                ON CONFLICT(store_id, id) DO UPDATE SET value = excluded.value, expires = excluded.expires",
            )
            .bind(store_id)
            .bind(entries)
            .execute(&self.client)
            .await
            .map_err(|error| PersistenceError::new(FAILED, error))?;
            Ok(())
        })
    }

    fn remove<'a>(&'a self, store_id: &'a str, key: &'a str) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            sqlx::query("DELETE FROM effect_persistence WHERE store_id = ? AND id = ?")
                .bind(store_id)
                .bind(key)
                .execute(&self.client)
                .await
                .map_err(|error| {
                    let message = format!("Failed to remove key {key} from backing store");
                    PersistenceError::new(message, error)
                })?;
            Ok(())
        })
    }

    fn clear<'a>(&'a self, store_id: &'a str) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            sqlx::query("DELETE FROM effect_persistence WHERE store_id = ?")
                .bind(store_id)
                .execute(&self.client)
                .await
                .map_err(|error| PersistenceError::new("Failed to clear backing store", error))?;
            Ok(())
        })
    }
}

#[cfg(test)]
pub(super) mod tests {
    use serde_json::json;
    use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};

    use super::*;

    pub async fn open(filename: &str) -> SqlClient<Sqlite> {
        let options = SqliteConnectOptions::new()
            .filename(filename)
            .create_if_missing(true);
        let pool = SqlitePoolOptions::new().max_connections(1);
        SqlClient::new(pool.connect_with(options).await.unwrap())
    }

    /// Effect's "deletes expired entries in batches".
    #[tokio::test]
    async fn deletes_expired_rows_in_batches() {
        let client = open(":memory:").await;
        let setup = BackingPersistence::sql(client.clone()).await.unwrap();
        let entry = |key: String, expires| (key, json!({}), expires);
        // More than one batch for each of the two backings.
        let expired = (0..=2 * CLEANUP_BATCH_SIZE).map(|i| entry(i.to_string(), Some(0.0)));
        let store = setup.make("expired");
        store.set_many_until(expired.collect()).await.unwrap();
        let live = vec![
            entry("live".into(), None),
            entry("future".into(), Some(2f64.powi(53) - 1.0)),
        ];
        setup.make("live").set_many_until(live).await.unwrap();
        drop((setup, store));

        let _backing = BackingPersistence::sql(client.clone()).await.unwrap();
        let only_live = async {
            let left = || {
                sqlx::query_scalar::<_, String>("SELECT DISTINCT store_id FROM effect_persistence")
                    .fetch_all(&client)
            };
            while left().await.unwrap() != ["live".to_owned()] {}
        };
        clock::timeout(Duration::from_secs(30), only_live)
            .await
            .unwrap();
        let live: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM effect_persistence")
            .fetch_one(&client)
            .await
            .unwrap();
        assert_eq!(live, 2);
    }

    #[tokio::test]
    async fn rows_are_effects_and_outlive_the_program() {
        let dir = std::env::temp_dir().join(format!("rsfx-persistence-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("store.db");
        let _ = std::fs::remove_file(&path);
        let path = path.to_str().unwrap();

        let client = open(path).await;
        let store = BackingPersistence::sql(client.clone())
            .await
            .unwrap()
            .make("s");
        let entries = vec![
            ("a".into(), json!({ "n": 1.0 }), Some(5e12)),
            ("b".into(), json!({}), None),
        ];
        store.set_many_until(entries).await.unwrap();
        let rows: Vec<(String, String, String, String)> = sqlx::query_as(
            "SELECT id, value, typeof(expires), COALESCE(expires, '') || '' FROM effect_persistence ORDER BY id",
        )
        .fetch_all(&client)
        .await
        .unwrap();
        let row = |row: [&str; 4]| <(String, String, String, String)>::from(row.map(str::to_owned));
        assert_eq!(
            rows,
            [
                row(["a", r#"{"n":1}"#, "integer", "5000000000000"]),
                row(["b", "{}", "null", ""])
            ]
        );
        client.pool().close().await;

        let store = BackingPersistence::sql(open(path).await)
            .await
            .unwrap()
            .make("s");
        assert_eq!(store.get("b").await.unwrap(), Some(json!({})));
    }

    #[tokio::test]
    async fn takes_more_keys_than_sqlite_binds_and_skips_rows_that_are_not_json() {
        let client = open(":memory:").await;
        let store = BackingPersistence::sql(client.clone())
            .await
            .unwrap()
            .make("s");
        let keys: Vec<_> = (0..40_000).map(|i| i.to_string()).collect();
        let entries = keys.iter().map(|key| (key.clone(), json!(key), None));
        store.set_many(entries.collect()).await.unwrap();
        sqlx::query("UPDATE effect_persistence SET value = '{' WHERE id = '1'")
            .execute(&client)
            .await
            .unwrap();
        let found = store.get_many(&keys).await.unwrap();
        assert_eq!(found[0], Some(json!("0")));
        assert_eq!(found[1], None);
        assert_eq!(found.iter().flatten().count(), 39_999);
    }

    #[tokio::test]
    async fn a_failed_statement_is_a_persistence_error() {
        let client = open(":memory:").await;
        let store = BackingPersistence::sql(client.clone())
            .await
            .unwrap()
            .make("s");
        sqlx::query("DROP TABLE effect_persistence")
            .execute(&client)
            .await
            .unwrap();
        assert!(store.get("a").await.unwrap_err().cause.is_some());
        assert!(store.set("a", json!({}), None).await.is_err());
        assert!(store.remove("a").await.is_err());
        assert!(store.clear().await.is_err());
    }
}
