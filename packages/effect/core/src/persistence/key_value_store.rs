//! `effect/persistence/KeyValueStore`: strings and bytes by key, in memory
//! ([`KeyValueStore::memory`], Effect's `layerMemory`) or in a SQL table
//! ([`KeyValueStore::sql`], Effect's `layerSql` on SQLite). `@rsfx/platform-tauri` serves one to
//! its page as `TauriKeyValueStore`.
//!
//! ```ignore
//! use rsfx::persistence::KeyValueStore;
//!
//! let store = KeyValueStore::memory().prefix("app/");
//! store.set("theme", "dark").await?;
//! assert_eq!(store.get("theme").await?, Some("dark".to_owned()));
//! ```

use std::collections::HashMap;
use std::error::Error as StdError;
use std::fmt;
use std::sync::{Arc, Mutex};

use futures_core::future::BoxFuture;

use crate::schema::base64_encode;

/// A stored value, as Effect's `string | Uint8Array`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Value {
    String(String),
    Bytes(Vec<u8>),
}

impl From<String> for Value {
    fn from(value: String) -> Self {
        Self::String(value)
    }
}

impl From<&str> for Value {
    fn from(value: &str) -> Self {
        Self::String(value.to_owned())
    }
}

impl From<Vec<u8>> for Value {
    fn from(value: Vec<u8>) -> Self {
        Self::Bytes(value)
    }
}

/// Effect's `KeyValueStoreError`: the store could not do `method`.
#[derive(Debug)]
pub struct KeyValueStoreError {
    pub message: String,
    pub method: &'static str,
    pub key: Option<String>,
    pub cause: Option<Box<dyn StdError + Send + Sync>>,
}

impl KeyValueStoreError {
    pub fn new(method: &'static str, key: Option<&str>, message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            method,
            key: key.map(str::to_owned),
            cause: None,
        }
    }

    pub fn with_cause(mut self, cause: impl StdError + Send + Sync + 'static) -> Self {
        self.cause = Some(Box::new(cause));
        self
    }
}

impl fmt::Display for KeyValueStoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl StdError for KeyValueStoreError {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        self.cause
            .as_deref()
            .map(|cause| cause as &(dyn StdError + 'static))
    }
}

pub type Result<A> = std::result::Result<A, KeyValueStoreError>;

/// What a store must do, as Effect's `MakeOptions`; [`KeyValueStore::make`] adds the rest.
pub trait Backing: Send + Sync + 'static {
    /// A string, or bytes as base64.
    fn get<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<Option<String>>>;
    /// Bytes, or a string as UTF-8.
    fn get_uint8_array<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<Option<Vec<u8>>>>;
    fn set<'a>(&'a self, key: &'a str, value: Value) -> BoxFuture<'a, Result<()>>;
    fn remove<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<()>>;
    fn clear(&self) -> BoxFuture<'_, Result<()>>;
    fn size(&self) -> BoxFuture<'_, Result<usize>>;
    fn keys(&self) -> BoxFuture<'_, Result<Vec<String>>>;

    /// Removes every key starting with `prefix`; all of them for an empty one. Effect's default
    /// reads `keys` and removes each match.
    fn clear_prefix<'a>(&'a self, prefix: &'a str) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            if prefix.is_empty() {
                return self.clear().await;
            }
            for key in self.keys().await? {
                if key.starts_with(prefix) {
                    self.remove(&key).await?;
                }
            }
            Ok(())
        })
    }
}

/// Effect's `KeyValueStore`. Clones share the store; [`prefix`](Self::prefix) is a view of it.
#[derive(Clone)]
pub struct KeyValueStore {
    backing: Arc<dyn Backing>,
    prefix: Arc<str>,
}

impl fmt::Debug for KeyValueStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("KeyValueStore")
            .field("prefix", &self.prefix)
            .finish_non_exhaustive()
    }
}

impl KeyValueStore {
    /// A store over `backing`, as Effect's `make`.
    pub fn make(backing: impl Backing) -> Self {
        Self {
            backing: Arc::new(backing),
            prefix: Arc::from(""),
        }
    }

    /// Effect's `layerMemory`. Lost when the last clone drops.
    pub fn memory() -> Self {
        Self::make(Memory::default())
    }

    /// A view whose keys all start with `prefix`, as Effect's `prefix`.
    pub fn prefix(&self, prefix: &str) -> Self {
        Self {
            backing: Arc::clone(&self.backing),
            prefix: Arc::from(format!("{}{prefix}", self.prefix)),
        }
    }

    fn key(&self, key: &str) -> String {
        format!("{}{key}", self.prefix)
    }

    pub async fn get(&self, key: &str) -> Result<Option<String>> {
        self.backing.get(&self.key(key)).await
    }

    pub async fn get_uint8_array(&self, key: &str) -> Result<Option<Vec<u8>>> {
        self.backing.get_uint8_array(&self.key(key)).await
    }

    pub async fn set(&self, key: &str, value: impl Into<Value>) -> Result<()> {
        self.backing.set(&self.key(key), value.into()).await
    }

    pub async fn remove(&self, key: &str) -> Result<()> {
        self.backing.remove(&self.key(key)).await
    }

    /// Every key, or every key of this view.
    pub async fn clear(&self) -> Result<()> {
        match self.prefix.is_empty() {
            true => self.backing.clear().await,
            false => self.backing.clear_prefix(&self.prefix).await,
        }
    }

    pub async fn clear_prefix(&self, prefix: &str) -> Result<()> {
        self.backing.clear_prefix(&self.key(prefix)).await
    }

    pub async fn keys(&self) -> Result<Vec<String>> {
        let keys = self.backing.keys().await?;
        Ok(keys
            .into_iter()
            .filter_map(|key| key.strip_prefix(&*self.prefix).map(str::to_owned))
            .collect())
    }

    pub async fn size(&self) -> Result<usize> {
        match self.prefix.is_empty() {
            true => self.backing.size().await,
            false => Ok(self.keys().await?.len()),
        }
    }

    pub async fn has(&self, key: &str) -> Result<bool> {
        Ok(self.get(key).await?.is_some())
    }

    pub async fn is_empty(&self) -> Result<bool> {
        Ok(self.size().await? == 0)
    }

    /// Replaces the value of `key` with `f` of it, and answers the new one; `None` when missing.
    pub async fn modify(
        &self,
        key: &str,
        f: impl FnOnce(String) -> String,
    ) -> Result<Option<String>> {
        let Some(value) = self.get(key).await? else {
            return Ok(None);
        };
        let value = f(value);
        self.set(key, value.clone()).await?;
        Ok(Some(value))
    }

    pub async fn modify_uint8_array(
        &self,
        key: &str,
        f: impl FnOnce(Vec<u8>) -> Vec<u8>,
    ) -> Result<Option<Vec<u8>>> {
        let Some(value) = self.get_uint8_array(key).await? else {
            return Ok(None);
        };
        let value = f(value);
        self.set(key, value.clone()).await?;
        Ok(Some(value))
    }
}

#[derive(Default)]
struct Memory {
    entries: Mutex<HashMap<String, Value>>,
}

impl Memory {
    fn entries(&self) -> std::sync::MutexGuard<'_, HashMap<String, Value>> {
        self.entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

impl Backing for Memory {
    fn get<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<Option<String>>> {
        let value = self.entries().get(key).map(|value| match value {
            Value::String(value) => value.clone(),
            Value::Bytes(bytes) => base64_encode(bytes),
        });
        Box::pin(async move { Ok(value) })
    }

    fn get_uint8_array<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<Option<Vec<u8>>>> {
        let value = self.entries().get(key).map(|value| match value {
            Value::String(value) => value.as_bytes().to_vec(),
            Value::Bytes(bytes) => bytes.clone(),
        });
        Box::pin(async move { Ok(value) })
    }

    fn set<'a>(&'a self, key: &'a str, value: Value) -> BoxFuture<'a, Result<()>> {
        self.entries().insert(key.to_owned(), value);
        Box::pin(async { Ok(()) })
    }

    fn remove<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<()>> {
        self.entries().remove(key);
        Box::pin(async { Ok(()) })
    }

    fn clear(&self) -> BoxFuture<'_, Result<()>> {
        self.entries().clear();
        Box::pin(async { Ok(()) })
    }

    fn clear_prefix<'a>(&'a self, prefix: &'a str) -> BoxFuture<'a, Result<()>> {
        self.entries().retain(|key, _| !key.starts_with(prefix));
        Box::pin(async { Ok(()) })
    }

    fn size(&self) -> BoxFuture<'_, Result<usize>> {
        let size = self.entries().len();
        Box::pin(async move { Ok(size) })
    }

    fn keys(&self) -> BoxFuture<'_, Result<Vec<String>>> {
        let keys = self.entries().keys().cloned().collect();
        Box::pin(async move { Ok(keys) })
    }
}

#[cfg(feature = "sql-sqlite")]
pub use sql::DEFAULT_TABLE;

#[cfg(feature = "sql-sqlite")]
mod sql {
    use futures_core::future::BoxFuture;
    use sqlx::{AssertSqlSafe, Row as _, Sqlite};

    use super::{Backing, KeyValueStore, KeyValueStoreError, Result, Value};
    use crate::schema::base64_encode;
    use crate::sql::{SqlClient, SqlError};

    /// The table Effect's `layerSql` uses unless told another.
    pub const DEFAULT_TABLE: &str = "effect_key_value_store";

    const STRING: i64 = 0;
    const BYTES: i64 = 1;

    impl KeyValueStore {
        /// Effect's `layerSql` on SQLite: the table `table` (else [`DEFAULT_TABLE`]) on `client`,
        /// created when missing. Values are bytes with their type, as Effect stores them.
        pub async fn sql(
            client: SqlClient<Sqlite>,
            table: Option<&str>,
        ) -> std::result::Result<Self, SqlError> {
            let table = format!(
                "\"{}\"",
                table.unwrap_or(DEFAULT_TABLE).replace('"', "\"\"")
            );
            sqlx::query(AssertSqlSafe(format!(
                "CREATE TABLE IF NOT EXISTS {table} (id TEXT PRIMARY KEY, value BLOB NOT NULL, value_type INTEGER NOT NULL)"
            )))
            .execute(&client)
            .await?;
            Ok(Self::make(SqlStore { client, table }))
        }
    }

    struct SqlStore {
        client: SqlClient<Sqlite>,
        /// Quoted.
        table: String,
    }

    fn failed(
        method: &'static str,
        key: Option<&str>,
        message: String,
    ) -> impl FnOnce(sqlx::Error) -> KeyValueStoreError {
        move |error| KeyValueStoreError::new(method, key, message).with_cause(error)
    }

    impl SqlStore {
        async fn row(&self, method: &'static str, key: &str) -> Result<Option<(Vec<u8>, i64)>> {
            let row = sqlx::query(AssertSqlSafe(format!(
                "SELECT value, value_type FROM {} WHERE id = ?",
                self.table
            )))
            .bind(key)
            .fetch_optional(&self.client)
            .await
            .map_err(failed(
                method,
                Some(key),
                format!("Unable to get item with key {key}"),
            ))?;
            let Some(row) = row else { return Ok(None) };
            let value_type: i64 = row.get("value_type");
            if value_type != STRING && value_type != BYTES {
                return Err(KeyValueStoreError::new(
                    method,
                    Some(key),
                    format!("Invalid stored value type for key {key}: {value_type}"),
                ));
            }
            Ok(Some((row.get("value"), value_type)))
        }

        async fn execute(
            &self,
            statement: String,
            bind: Option<&str>,
            method: &'static str,
            message: String,
        ) -> Result<()> {
            let mut query = sqlx::query(AssertSqlSafe(statement));
            if let Some(bind) = bind {
                query = query.bind(bind);
            }
            query
                .execute(&self.client)
                .await
                .map_err(failed(method, bind, message))?;
            Ok(())
        }
    }

    impl Backing for SqlStore {
        fn get<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<Option<String>>> {
            Box::pin(async move {
                Ok(self
                    .row("get", key)
                    .await?
                    .map(|(value, value_type)| match value_type {
                        STRING => String::from_utf8_lossy(&value).into_owned(),
                        _ => base64_encode(&value),
                    }))
            })
        }

        fn get_uint8_array<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<Option<Vec<u8>>>> {
            Box::pin(async move {
                Ok(self
                    .row("getUint8Array", key)
                    .await?
                    .map(|(value, _)| value))
            })
        }

        fn set<'a>(&'a self, key: &'a str, value: Value) -> BoxFuture<'a, Result<()>> {
            Box::pin(async move {
                let (value, value_type) = match value {
                    Value::String(value) => (value.into_bytes(), STRING),
                    Value::Bytes(bytes) => (bytes, BYTES),
                };
                sqlx::query(AssertSqlSafe(format!(
                    "INSERT INTO {} (id, value, value_type) VALUES (?, ?, ?) ON CONFLICT(id) DO UPDATE SET value=excluded.value, value_type=excluded.value_type",
                    self.table
                )))
                .bind(key)
                .bind(value)
                .bind(value_type)
                .execute(&self.client)
                .await
                .map_err(failed("set", Some(key), format!("Unable to set item with key {key}")))?;
                Ok(())
            })
        }

        fn remove<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<()>> {
            Box::pin(self.execute(
                format!("DELETE FROM {} WHERE id = ?", self.table),
                Some(key),
                "remove",
                format!("Unable to remove item with key {key}"),
            ))
        }

        fn clear(&self) -> BoxFuture<'_, Result<()>> {
            Box::pin(self.execute(
                format!("DELETE FROM {}", self.table),
                None,
                "clear",
                "Unable to clear storage".to_owned(),
            ))
        }

        // SQLite's LIKE ignores case, so this compares the leading characters, as Effect does.
        fn clear_prefix<'a>(&'a self, prefix: &'a str) -> BoxFuture<'a, Result<()>> {
            Box::pin(self.execute(
                format!(
                    "DELETE FROM {} WHERE substr(id, 1, length(?1)) = ?1",
                    self.table
                ),
                Some(prefix),
                "clearPrefix",
                format!("Unable to clear items with prefix {prefix}"),
            ))
        }

        fn size(&self) -> BoxFuture<'_, Result<usize>> {
            Box::pin(async move {
                let count: i64 = sqlx::query_scalar(AssertSqlSafe(format!(
                    "SELECT COUNT(*) FROM {}",
                    self.table
                )))
                .fetch_one(&self.client)
                .await
                .map_err(failed(
                    "size",
                    None,
                    "Unable to get size".to_owned(),
                ))?;
                Ok(usize::try_from(count).unwrap_or(0))
            })
        }

        fn keys(&self) -> BoxFuture<'_, Result<Vec<String>>> {
            Box::pin(async move {
                sqlx::query_scalar(AssertSqlSafe(format!("SELECT id FROM {}", self.table)))
                    .fetch_all(&self.client)
                    .await
                    .map_err(failed("keys", None, "Unable to get keys".to_owned()))
            })
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::KeyValueStore;

    /// Effect's `testLayer`: what every store does. Starts by clearing `store`.
    pub async fn store_contract(store: &KeyValueStore) {
        store.clear().await.unwrap();
        store.set("/foo/bar", "bar").await.unwrap();
        assert_eq!(store.get("/foo/bar").await.unwrap().as_deref(), Some("bar"));
        assert_eq!(store.size().await.unwrap(), 1);

        store.clear().await.unwrap();
        assert_eq!(store.get("foo").await.unwrap(), None, "get / missing");

        store.set("foo", "bar").await.unwrap();
        store.remove("foo").await.unwrap();
        assert_eq!(store.get("foo").await.unwrap(), None, "remove");
        assert_eq!(store.size().await.unwrap(), 0);

        store.set("foo", "bar").await.unwrap();
        store.clear().await.unwrap();
        assert_eq!(store.get("foo").await.unwrap(), None, "clear");
        assert_eq!(store.size().await.unwrap(), 0);

        store.set("foo", "bar").await.unwrap();
        let modified = store.modify("foo", |value| value + "bar").await.unwrap();
        assert_eq!(modified.as_deref(), Some("barbar"), "modify");
        assert_eq!(store.size().await.unwrap(), 1);

        store.clear().await.unwrap();
        assert_eq!(
            store.modify("foo", |value| value + "bar").await.unwrap(),
            None,
            "modify - none"
        );
        assert_eq!(store.size().await.unwrap(), 0);

        // Strings and bytes read back either way, as Effect's stores answer them.
        store.set("bytes", vec![1, 2, 255]).await.unwrap();
        assert_eq!(store.get("bytes").await.unwrap().as_deref(), Some("AQL/"));
        assert_eq!(
            store.get_uint8_array("bytes").await.unwrap(),
            Some(vec![1, 2, 255])
        );
        store.set("text", "hé").await.unwrap();
        assert_eq!(
            store.get_uint8_array("text").await.unwrap(),
            Some("hé".as_bytes().to_vec())
        );

        store.clear().await.unwrap();
        store.set("a/1", "x").await.unwrap();
        store.set("a/2", "y").await.unwrap();
        store.set("A/3", "z").await.unwrap();
        store.clear_prefix("a/").await.unwrap();
        assert_eq!(
            store.keys().await.unwrap(),
            vec!["A/3".to_owned()],
            "clearPrefix is exact"
        );
        store.clear().await.unwrap();
    }

    /// Effect's `prefix` test, plus a view's own size and clear.
    pub async fn prefix_contract(store: &KeyValueStore) {
        store.clear().await.unwrap();
        let prefixed = store.prefix("prefix/");
        prefixed.set("foo", "bar").await.unwrap();
        prefixed.modify("foo", |value| value + "bar").await.unwrap();
        assert_eq!(
            prefixed.get("foo").await.unwrap().as_deref(),
            Some("barbar")
        );
        assert!(prefixed.has("foo").await.unwrap());
        assert_eq!(
            store.get("prefix/foo").await.unwrap().as_deref(),
            Some("barbar")
        );
        assert!(store.has("prefix/foo").await.unwrap());

        store.set("other", "kept").await.unwrap();
        assert_eq!(prefixed.keys().await.unwrap(), vec!["foo".to_owned()]);
        assert_eq!(prefixed.size().await.unwrap(), 1);
        prefixed.clear().await.unwrap();
        assert!(prefixed.is_empty().await.unwrap());
        assert_eq!(store.keys().await.unwrap(), vec!["other".to_owned()]);
        store.clear().await.unwrap();
    }

    #[tokio::test]
    async fn memory_is_a_key_value_store() {
        store_contract(&KeyValueStore::memory()).await;
    }

    #[tokio::test]
    async fn memory_prefixes_the_keys() {
        prefix_contract(&KeyValueStore::memory()).await;
    }

    #[cfg(feature = "sql-sqlite")]
    mod sql {
        use std::path::Path;

        use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};

        use super::{KeyValueStore, prefix_contract, store_contract};
        use crate::sql::SqlClient;

        async fn open(path: &Path, table: Option<&str>) -> KeyValueStore {
            let pool = SqlitePoolOptions::new()
                .max_connections(1)
                .connect_with(
                    SqliteConnectOptions::new()
                        .filename(path)
                        .create_if_missing(true),
                )
                .await
                .unwrap();
            KeyValueStore::sql(SqlClient::new(pool), table)
                .await
                .unwrap()
        }

        fn database(name: &str) -> std::path::PathBuf {
            let dir = std::env::temp_dir().join(format!("rsfx-kvs-{}-{name}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let path = dir.join("store.db");
            let _ = std::fs::remove_file(&path);
            path
        }

        #[tokio::test]
        async fn sql_is_a_key_value_store() {
            store_contract(&open(&database("contract"), None).await).await;
        }

        #[tokio::test]
        async fn sql_prefixes_the_keys() {
            prefix_contract(&open(&database("prefix"), Some("custom")).await).await;
        }

        #[tokio::test]
        async fn sql_keeps_entries_for_the_next_open() {
            let path = database("reopen");
            open(&path, None).await.set("kept", "yes").await.unwrap();
            let store = open(&path, None).await;
            assert_eq!(store.get("kept").await.unwrap().as_deref(), Some("yes"));
        }
    }
}
