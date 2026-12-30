//! `effect/persistence`: stores of encoded request results with time limits, which
//! [`request_resolver::persisted`](crate::request_resolver::persisted) caches through, as Effect's
//! `RequestResolver.persisted` does. They live in memory or, with `sql-sqlite`, in a database.

use std::collections::HashMap;
use std::error::Error as StdError;
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures_core::future::BoxFuture;
use serde::Deserialize;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::{Exit, clock};

pub mod key_value_store;
pub(crate) mod rate_limiter;
#[cfg(feature = "sql-sqlite")]
mod sql;

pub use key_value_store::{KeyValueStore, KeyValueStoreError};
pub use rate_limiter::RateLimiter;

/// Effect's `PersistenceError`: a store could not be read or written, or a value does not encode
/// or decode, which is a `SchemaError` in Effect.
#[derive(Debug)]
pub struct PersistenceError {
    pub message: String,
    pub cause: Option<Box<dyn StdError + Send + Sync>>,
}

impl PersistenceError {
    fn new(message: impl Into<String>, cause: impl StdError + Send + Sync + 'static) -> Self {
        Self {
            message: message.into(),
            cause: Some(Box::new(cause)),
        }
    }
}

impl fmt::Display for PersistenceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl StdError for PersistenceError {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        self.cause
            .as_deref()
            .map(|cause| cause as &(dyn StdError + 'static))
    }
}

pub type Result<A> = std::result::Result<A, PersistenceError>;

/// A key, its value, and when it expires in milliseconds since the epoch. Effect's stores keep
/// times so, and any `f64` compares, so a page's clock before 1970 needs no conversion.
type StoredEntry = (String, Value, Option<f64>);

/// Where the entries of every store are.
trait Backing: Send + Sync + 'static {
    /// The value of each key at `now`, in order.
    fn get_many<'a>(
        &'a self,
        store_id: &'a str,
        keys: &'a [String],
        now: f64,
    ) -> BoxFuture<'a, Result<Vec<Option<Value>>>>;
    /// The last of two entries with one key stays.
    fn set_many<'a>(
        &'a self,
        store_id: &'a str,
        entries: Vec<StoredEntry>,
    ) -> BoxFuture<'a, Result<()>>;
    fn remove<'a>(&'a self, store_id: &'a str, key: &'a str) -> BoxFuture<'a, Result<()>>;
    fn clear<'a>(&'a self, store_id: &'a str) -> BoxFuture<'a, Result<()>>;
}

/// Stores grouped by store id, in memory ([`memory`](Self::memory)) or in SQLite (`sql`). Clones
/// share the stores, so a host that serves them to a page (`@rsfx/platform-tauri`'s
/// `TauriPersistence`) and its own Rust read and write the same entries.
///
/// ```ignore
/// use std::time::Duration;
/// use rsfx::Exit;
/// use rsfx::persistence::BackingPersistence;
///
/// let projects = BackingPersistence::memory().make("modrinth/projects");
/// let found: Exit<String, String> = Exit::succeed("Sodium".into());
/// projects.set_exit("project:AANobbMI", &found, Some(Duration::from_secs(300))).await?;
/// assert_eq!(projects.get_exit("project:AANobbMI").await?, Some(found));
/// ```
#[derive(Clone)]
pub struct BackingPersistence {
    backing: Arc<dyn Backing>,
}

impl BackingPersistence {
    /// Effect's `Persistence.layerBackingMemory`. It never fails.
    pub fn memory() -> Self {
        Self::over(Memory::default())
    }

    fn over(backing: impl Backing) -> Self {
        Self {
            backing: Arc::new(backing),
        }
    }

    /// The store `store_id`, as Effect's `make(storeId)`: every call with the same id shares it.
    pub fn make(&self, store_id: &str) -> BackingPersistenceStore {
        BackingPersistenceStore {
            backing: Arc::clone(&self.backing),
            store_id: Arc::from(store_id),
        }
    }
}

/// One store: JSON values by key, each with an optional expiry, as Effect's
/// `BackingPersistenceStore`. An entry past its expiry is never answered, and neither is one
/// whose JSON is broken.
///
/// A key is the request's `PrimaryKey`, and a value is its `Exit` as `Persistable.serializeExit`
/// encodes it, which [`get_exit`](Self::get_exit) and [`set_exit`](Self::set_exit) read and write.
#[derive(Clone)]
pub struct BackingPersistenceStore {
    backing: Arc<dyn Backing>,
    store_id: Arc<str>,
}

impl BackingPersistenceStore {
    pub async fn get(&self, key: &str) -> Result<Option<Value>> {
        Ok(self.get_many(&[key.to_owned()]).await?.pop().flatten())
    }

    /// The value of each of `keys`, in order.
    pub async fn get_many(&self, keys: &[String]) -> Result<Vec<Option<Value>>> {
        self.get_many_at(keys, millis(clock::now())).await
    }

    /// [`get_many`](Self::get_many) at `now`, in milliseconds since the epoch. A caller that keeps
    /// its own clock, as a page does, reads with it, as Effect's stores read with the caller's
    /// `Clock`.
    pub async fn get_many_at(&self, keys: &[String], now: f64) -> Result<Vec<Option<Value>>> {
        if keys.is_empty() {
            return Ok(Vec::new());
        }
        self.backing.get_many(&self.store_id, keys, now).await
    }

    /// Sets `key` for `ttl` from now, or until removed with `None`.
    pub async fn set(
        &self,
        key: impl Into<String>,
        value: Value,
        ttl: Option<Duration>,
    ) -> Result<()> {
        self.set_many(vec![(key.into(), value, ttl)]).await
    }

    /// Sets every entry or, when it fails, none. See [`set`](Self::set).
    pub async fn set_many(&self, entries: Vec<(String, Value, Option<Duration>)>) -> Result<()> {
        let now = millis(clock::now());
        let entries = entries
            .into_iter()
            .map(|(key, value, ttl)| (key, value, ttl.map(|ttl| now + duration_millis(ttl))))
            .collect();
        self.set_many_until(entries).await
    }

    /// [`set_many`](Self::set_many) with the time each entry expires, in milliseconds on the
    /// caller's clock (see [`get_many_at`](Self::get_many_at)).
    pub async fn set_many_until(&self, entries: Vec<(String, Value, Option<f64>)>) -> Result<()> {
        if entries.is_empty() {
            return Ok(());
        }
        self.backing.set_many(&self.store_id, entries).await
    }

    pub async fn remove(&self, key: &str) -> Result<()> {
        self.backing.remove(&self.store_id, key).await
    }

    pub async fn clear(&self) -> Result<()> {
        self.backing.clear(&self.store_id).await
    }

    /// The `Exit` stored for `key`. An entry that doesn't decode as one is an error, as Effect's
    /// `PersistenceStore.get` fails with a `SchemaError`.
    pub async fn get_exit<A: DeserializeOwned, E: DeserializeOwned>(
        &self,
        key: &str,
    ) -> Result<Option<Exit<A, E>>> {
        let value = self.get(key).await?;
        value
            .map(serde_json::from_value)
            .transpose()
            .map_err(|error| {
                PersistenceError::new(format!("Failed to decode the value of key {key}"), error)
            })
    }

    /// Stores `exit` for `key`, encoded as Effect's `Persistable.serializeExit` encodes it. A zero
    /// `ttl` stores nothing, as Effect's `Persistence` skips it.
    pub async fn set_exit<A: Serialize, E: Serialize>(
        &self,
        key: impl Into<String>,
        exit: &Exit<A, E>,
        ttl: Option<Duration>,
    ) -> Result<()> {
        let entry = encode_exit(key.into(), exit, ttl)?;
        self.set_many(entry.into_iter().collect()).await
    }
}

/// `None` when a zero `ttl` keeps `exit` out of the store.
fn encode_exit<A: Serialize, E: Serialize>(
    key: String,
    exit: &Exit<A, E>,
    ttl: Option<Duration>,
) -> Result<Option<(String, Value, Option<Duration>)>> {
    if ttl.is_some_and(|ttl| ttl.is_zero()) {
        return Ok(None);
    }
    match serde_json::to_value(exit) {
        Ok(value) => Ok(Some((key, value, ttl))),
        Err(error) => Err(PersistenceError::new(
            format!("Failed to encode the value of key {key}"),
            error,
        )),
    }
}

#[derive(Default)]
struct Memory {
    stores: Mutex<HashMap<String, MemoryStore>>,
}

type MemoryStore = HashMap<String, (Value, Option<f64>)>;

impl Backing for Memory {
    fn get_many<'a>(
        &'a self,
        store_id: &'a str,
        keys: &'a [String],
        now: f64,
    ) -> BoxFuture<'a, Result<Vec<Option<Value>>>> {
        let mut stores = lock(&self.stores);
        let mut get = |key: &String| {
            let store = stores.get_mut(store_id)?;
            let (value, expires) = store.get(key)?;
            if expires.is_none_or(|expires| expires > now) {
                return Some(value.clone());
            }
            store.remove(key);
            None
        };
        let values = keys.iter().map(&mut get).collect();
        Box::pin(async move { Ok(values) })
    }

    fn set_many<'a>(
        &'a self,
        store_id: &'a str,
        entries: Vec<StoredEntry>,
    ) -> BoxFuture<'a, Result<()>> {
        lock(&self.stores)
            .entry(store_id.to_owned())
            .or_default()
            .extend(
                entries
                    .into_iter()
                    .map(|(key, value, expires)| (key, (value, expires))),
            );
        Box::pin(async { Ok(()) })
    }

    fn remove<'a>(&'a self, store_id: &'a str, key: &'a str) -> BoxFuture<'a, Result<()>> {
        if let Some(store) = lock(&self.stores).get_mut(store_id) {
            store.remove(key);
        }
        Box::pin(async { Ok(()) })
    }

    fn clear<'a>(&'a self, store_id: &'a str) -> BoxFuture<'a, Result<()>> {
        lock(&self.stores).remove(store_id);
        Box::pin(async { Ok(()) })
    }
}

/// A request's key in a store, as Effect's `PrimaryKey`. Effect's store keeps the value of
/// `PrimaryKey.value`, so a request both languages cache must give the same string in both.
pub trait PrimaryKey {
    fn primary_key(&self) -> String;
}

/// A request whose result a store keeps, as Effect's `Persistable`: its key, and the types of its
/// `Exit`, which serde encodes as the request's `success` and `error` schemas do.
pub trait Persistable: PrimaryKey {
    type Success: Serialize + DeserializeOwned;
    type Error: Serialize + DeserializeOwned;
}

/// The `Exit` a [`Persistable`] request ends with.
pub type PersistableExit<K> = Exit<<K as Persistable>::Success, <K as Persistable>::Error>;

/// Typed stores over a [`BackingPersistence`], as Effect's `Persistence.layer`.
#[derive(Clone)]
pub struct Persistence {
    backing: BackingPersistence,
}

impl Persistence {
    pub fn new(backing: BackingPersistence) -> Self {
        Self { backing }
    }

    /// The store `store_id` for requests `K`, as Effect's `make({ storeId, timeToLive })`.
    /// `time_to_live` picks how long each result stays: `None` until removed, zero not at all.
    pub fn make<K: Persistable>(
        &self,
        store_id: &str,
        time_to_live: impl Fn(&PersistableExit<K>, &K) -> Option<Duration> + Send + Sync + 'static,
    ) -> PersistenceStore<K> {
        PersistenceStore {
            backing: self.backing.make(store_id),
            time_to_live: Arc::new(time_to_live),
        }
    }
}

type TimeToLive<K> = dyn Fn(&PersistableExit<K>, &K) -> Option<Duration> + Send + Sync;

/// A store of `K`'s results, as Effect's `PersistenceStore`.
pub struct PersistenceStore<K: Persistable> {
    backing: BackingPersistenceStore,
    time_to_live: Arc<TimeToLive<K>>,
}

impl<K: Persistable> Clone for PersistenceStore<K> {
    fn clone(&self) -> Self {
        Self {
            backing: self.backing.clone(),
            time_to_live: Arc::clone(&self.time_to_live),
        }
    }
}

impl<K: Persistable> PersistenceStore<K> {
    /// See [`get_many`](Self::get_many).
    pub async fn get(&self, key: &K) -> Result<Option<PersistableExit<K>>> {
        let mut exits = self.get_many(std::slice::from_ref(key)).await?;
        Ok(exits.pop().flatten())
    }

    /// The `Exit` of each of `keys`, in order. An entry that no longer decodes is removed and
    /// missed, as Effect's `getMany` does.
    pub async fn get_many(&self, keys: &[K]) -> Result<Vec<Option<PersistableExit<K>>>> {
        let keys: Vec<_> = keys.iter().map(K::primary_key).collect();
        let values = self.backing.get_many(&keys).await?;
        let mut undecodable = Vec::new();
        let exits = keys
            .iter()
            .zip(values)
            .map(|(key, value)| {
                let exit = PersistableExit::<K>::deserialize(value?).ok();
                if exit.is_none() {
                    undecodable.push(key);
                }
                exit
            })
            .collect();
        for key in undecodable {
            // The entry is missed either way.
            let _ = self.backing.remove(key).await;
        }
        Ok(exits)
    }

    pub async fn set(&self, key: &K, exit: &PersistableExit<K>) -> Result<()> {
        let ttl = (self.time_to_live)(exit, key);
        self.backing.set_exit(key.primary_key(), exit, ttl).await
    }

    /// Stores each `Exit` its time to live keeps. One that does not encode fails them all, as
    /// Effect's `setMany` does.
    pub async fn set_many(&self, entries: &[(K, PersistableExit<K>)]) -> Result<()> {
        let entries = entries
            .iter()
            .filter_map(|(key, exit)| {
                let ttl = (self.time_to_live)(exit, key);
                encode_exit(key.primary_key(), exit, ttl).transpose()
            })
            .collect::<Result<_>>()?;
        self.backing.set_many(entries).await
    }

    pub async fn remove(&self, key: &K) -> Result<()> {
        self.backing.remove(&key.primary_key()).await
    }

    pub async fn clear(&self) -> Result<()> {
        self.backing.clear().await
    }
}

/// Whole milliseconds since the epoch, as `Date.now()`.
fn millis(time: SystemTime) -> f64 {
    match time.duration_since(UNIX_EPOCH) {
        Ok(after) => after.as_millis() as f64,
        Err(before) => -(before.duration().as_nanos().div_ceil(1_000_000) as f64),
    }
}

/// Exact for whole milliseconds, which seconds as an `f64` are not.
fn duration_millis(duration: Duration) -> f64 {
    duration.as_millis() as f64 + f64::from(duration.subsec_nanos() % 1_000_000) / 1e6
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poison| poison.into_inner())
}

#[cfg(test)]
pub(crate) mod tests {
    use serde_json::json;
    use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

    use super::*;

    /// An empty one of each kind.
    pub async fn backings() -> Vec<BackingPersistence> {
        vec![
            BackingPersistence::memory(),
            #[cfg(feature = "sql-sqlite")]
            BackingPersistence::sql(sql::tests::open(":memory:").await)
                .await
                .unwrap(),
        ]
    }

    /// `backing`, and a message after each write it stored.
    pub fn watched(backing: BackingPersistence) -> (BackingPersistence, UnboundedReceiver<()>) {
        let (stored, writes) = unbounded_channel();
        let backing = backing.backing;
        (
            BackingPersistence::over(Watched { backing, stored }),
            writes,
        )
    }

    /// Waits for the next write of a [`watched`] backing.
    pub async fn written(writes: &mut UnboundedReceiver<()>) {
        clock::timeout(Duration::from_secs(10), writes.recv())
            .await
            .expect("a write is stored");
    }

    struct Watched {
        backing: Arc<dyn Backing>,
        stored: UnboundedSender<()>,
    }

    impl Backing for Watched {
        fn get_many<'a>(
            &'a self,
            store_id: &'a str,
            keys: &'a [String],
            now: f64,
        ) -> BoxFuture<'a, Result<Vec<Option<Value>>>> {
            self.backing.get_many(store_id, keys, now)
        }

        fn set_many<'a>(
            &'a self,
            store_id: &'a str,
            entries: Vec<StoredEntry>,
        ) -> BoxFuture<'a, Result<()>> {
            Box::pin(async move {
                self.backing.set_many(store_id, entries).await?;
                let _ = self.stored.send(());
                Ok(())
            })
        }

        fn remove<'a>(&'a self, store_id: &'a str, key: &'a str) -> BoxFuture<'a, Result<()>> {
            self.backing.remove(store_id, key)
        }

        fn clear<'a>(&'a self, store_id: &'a str) -> BoxFuture<'a, Result<()>> {
            self.backing.clear(store_id)
        }
    }

    /// One whose every call fails.
    pub fn broken() -> BackingPersistence {
        BackingPersistence::over(Broken)
    }

    struct Broken;

    fn fail<'a, A: Send + 'a>() -> BoxFuture<'a, Result<A>> {
        Box::pin(async { Err(PersistenceError::new("broken", fmt::Error)) })
    }

    impl Backing for Broken {
        fn get_many<'a>(
            &'a self,
            _: &'a str,
            _: &'a [String],
            _: f64,
        ) -> BoxFuture<'a, Result<Vec<Option<Value>>>> {
            fail()
        }

        fn set_many<'a>(&'a self, _: &'a str, _: Vec<StoredEntry>) -> BoxFuture<'a, Result<()>> {
            fail()
        }

        fn remove<'a>(&'a self, _: &'a str, _: &'a str) -> BoxFuture<'a, Result<()>> {
            fail()
        }

        fn clear<'a>(&'a self, _: &'a str) -> BoxFuture<'a, Result<()>> {
            fail()
        }
    }

    fn keys(keys: &[&str]) -> Vec<String> {
        keys.iter().map(|&key| key.to_owned()).collect()
    }

    /// Effect's `BackingPersistenceTest`, and what its SQL suite tests of every store.
    async fn backing_contract(backing: &BackingPersistence) {
        // Ids that extend "cache" by concatenation, a colon or a glob.
        let ids = ["cache", "cacheusers", "cache:users", "c*"];
        let stores = ids.map(|id| backing.make(id));
        for (store, id) in stores.iter().zip(ids) {
            store
                .set("1", json!({ "storeId": id }), None)
                .await
                .unwrap();
        }
        let left = async || {
            let mut left = Vec::new();
            for (store, id) in stores.iter().zip(ids) {
                match store.get("1").await.unwrap() {
                    Some(value) => {
                        assert_eq!(value, json!({ "storeId": id }));
                        left.push(id);
                    }
                    None => continue,
                }
            }
            left
        };
        stores[0].clear().await.unwrap();
        assert_eq!(left().await, ["cacheusers", "cache:users", "c*"]);
        stores[3].clear().await.unwrap();
        assert_eq!(left().await, ["cacheusers", "cache:users"]);

        let pairs = [
            ("a", "bc"),
            ("ab", "c"),
            ("a", "b:c"),
            ("a:b", "c"),
            ("a%3Ab", "c"),
        ];
        for (id, key) in pairs {
            let store = backing.make(id);
            store.set(key, json!([id, key]), None).await.unwrap();
        }
        for (id, key) in pairs {
            assert_eq!(
                backing.make(id).get(key).await.unwrap(),
                Some(json!([id, key])),
                "distinct store and key pairs do not alias"
            );
        }

        let store = backing.clone().make("many");
        let (alice, bob) = (json!({ "name": "Alice" }), json!({ "name": "Bob" }));
        store
            .set_many(vec![
                ("key1".into(), bob.clone(), None),
                ("key2".into(), bob.clone(), None),
                ("it's".into(), json!({ "n": 1.5, "s": "\"é\n" }), None),
                ("key1".into(), alice.clone(), None),
            ])
            .await
            .unwrap();
        assert_eq!(
            store
                .get_many(&keys(&["key2", "nope", "it's", "key1", "key1"]))
                .await
                .unwrap(),
            [
                Some(bob),
                None,
                Some(json!({ "n": 1.5, "s": "\"é\n" })),
                Some(alice.clone()),
                Some(alice.clone())
            ],
            "getMany keeps the order and the last write of a key"
        );
        store.remove("key2").await.unwrap();
        assert_eq!(
            store.get_many(&keys(&["key1", "key2"])).await.unwrap(),
            [Some(alice), None]
        );

        let victim = backing.make("sqli_victim");
        victim.set("secret", json!({}), None).await.unwrap();
        let probe = "') OR store_id='sqli_victim' AND ('1'='1";
        assert_eq!(
            store.get_many(&keys(&["secret", probe])).await.unwrap(),
            [None, None]
        );
    }

    /// Expiry on a clock near `epoch`, as Effect's "expires" tests and a page's `TestClock` need it.
    async fn expiry_contract(backing: &BackingPersistence, epoch: f64) {
        let store = backing.make("expiry");
        let entry = |key: &str, expires| (key.to_owned(), json!(key), Some(expires));
        store
            .set_many_until(vec![
                entry("k", epoch + 1005.0),
                entry("early", epoch - 5000.0),
                entry("far", 1e300),
            ])
            .await
            .unwrap();
        let at = async |key: &str, now| {
            let found = store.get_many_at(&keys(&[key]), now).await.unwrap();
            found[0].is_some()
        };
        assert!(at("early", epoch - 10_000.0).await);
        assert!(!at("early", epoch - 5000.0).await);
        assert!(at("k", epoch + 1004.0).await);
        assert!(!at("k", epoch + 1005.0).await);
        assert!(at("far", 1e299).await);

        let before = millis(clock::now());
        let ttl = Duration::from_secs(10);
        store.set("ttl", json!(1), Some(ttl)).await.unwrap();
        let after = millis(clock::now());
        assert!(at("ttl", before + 9_999.0).await);
        assert!(!at("ttl", after + 10_000.0).await);
    }

    #[tokio::test]
    async fn every_backing_is_effects_backing_persistence() {
        for backing in backings().await {
            backing_contract(&backing).await;
        }
    }

    #[tokio::test]
    async fn an_entry_expires_at_its_time_on_any_clock() {
        expiry_contract(&BackingPersistence::memory(), 0.0).await;
        // SQLite's cleanup deletes what has expired on the program's own clock.
        for backing in backings().await {
            expiry_contract(&backing, 4e12).await;
        }
    }

    #[tokio::test]
    async fn exits_round_trip_and_a_zero_ttl_stores_nothing() {
        let store = BackingPersistence::memory().make("a");
        let failed: Exit<i64, String> = Exit::fail("NotFound".into());
        store.set_exit("k", &failed, None).await.unwrap();
        assert_eq!(store.get_exit("k").await.unwrap(), Some(failed));
        let one = Exit::<i64, String>::succeed(1);
        store
            .set_exit("zero", &one, Some(Duration::ZERO))
            .await
            .unwrap();
        assert_eq!(store.get("zero").await.unwrap(), None);
        store.set("bad", json!(1), None).await.unwrap();
        assert!(store.get_exit::<i64, String>("bad").await.is_err());
    }

    struct GetProject(&'static str);

    impl PrimaryKey for GetProject {
        fn primary_key(&self) -> String {
            format!("GetProject:{}", self.0)
        }
    }

    impl Persistable for GetProject {
        type Success = String;
        type Error = String;
    }

    #[tokio::test]
    async fn a_typed_store_keys_by_primary_key_and_keeps_effects_encoding() {
        let backing = BackingPersistence::memory();
        let raw = backing.make("projects");
        let store = Persistence::new(backing).make("projects", |exit, _: &GetProject| {
            (!exit.is_success()).then_some(Duration::ZERO)
        });
        store
            .set_many(&[
                (GetProject("a"), Exit::succeed("Sodium".into())),
                (GetProject("b"), Exit::fail("NotFound".into())),
            ])
            .await
            .unwrap();
        assert_eq!(
            raw.get("GetProject:a").await.unwrap(),
            Some(json!({ "_tag": "Success", "value": "Sodium" }))
        );
        assert_eq!(store.get(&GetProject("b")).await.unwrap(), None);
    }

    #[tokio::test]
    async fn an_entry_that_no_longer_decodes_is_missed_and_removed() {
        for backing in backings().await {
            let raw = backing.make("projects");
            let store = Persistence::new(backing).make("projects", |_, _: &GetProject| None);
            let sodium = Exit::succeed("Sodium".to_owned());
            store.set(&GetProject("a"), &sodium).await.unwrap();
            raw.set("GetProject:c", json!(1), None).await.unwrap();
            assert_eq!(
                store
                    .get_many(&[GetProject("c"), GetProject("a")])
                    .await
                    .unwrap(),
                [None, Some(sodium)]
            );
            assert_eq!(raw.get("GetProject:c").await.unwrap(), None);
        }
    }
}
