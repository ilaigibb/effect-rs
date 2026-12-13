//! `effect/persistence`: stores of encoded request results with time limits, which
//! [`request_resolver::persisted`](crate::request_resolver::persisted) caches through, as Effect's
//! `RequestResolver.persisted` does.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::Deserialize;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::{Exit, clock};

pub mod key_value_store;
pub(crate) mod rate_limiter;

pub use key_value_store::{KeyValueStore, KeyValueStoreError};
pub use rate_limiter::RateLimiter;

/// Stores grouped by store id, in memory, as Effect's `Persistence.layerBackingMemory`. Clones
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
/// projects.set_exit("project:AANobbMI", &found, Some(Duration::from_secs(300))).unwrap();
/// assert_eq!(projects.get_exit("project:AANobbMI").unwrap(), Some(found));
/// ```
#[derive(Clone, Default)]
pub struct BackingPersistence {
    stores: Arc<Mutex<HashMap<String, BackingPersistenceStore>>>,
}

impl BackingPersistence {
    pub fn memory() -> Self {
        Self::default()
    }

    /// The store `store_id`, as Effect's `make(storeId)`: every call with the same id shares it.
    pub fn make(&self, store_id: &str) -> BackingPersistenceStore {
        lock(&self.stores)
            .entry(store_id.to_owned())
            .or_default()
            .clone()
    }
}

/// One store: JSON values by key, each with an optional expiry, as Effect's
/// `BackingPersistenceStore`. An entry read after it expires is gone.
///
/// A key is the request's `PrimaryKey`, and a value is its `Exit` as `Persistable.serializeExit`
/// encodes it, which [`get_exit`](Self::get_exit) and [`set_exit`](Self::set_exit) read and write.
#[derive(Clone, Default)]
pub struct BackingPersistenceStore {
    entries: Arc<Mutex<HashMap<String, Entry>>>,
}

struct Entry {
    value: Value,
    /// Milliseconds since the epoch, as Effect's stores keep it: any `f64` compares, so a caller's
    /// clock before 1970 or a time no `SystemTime` holds needs no conversion.
    expires: Option<f64>,
}

impl BackingPersistenceStore {
    pub fn get(&self, key: &str) -> Option<Value> {
        self.get_at(key, millis(clock::now()))
    }

    /// The value of `key` at `now`, in milliseconds since the epoch. A caller that keeps its own
    /// clock, as a page does, reads with it, as Effect's stores read with the caller's `Clock`.
    pub fn get_at(&self, key: &str, now: f64) -> Option<Value> {
        self.read_at(key, now, |value| Some(value.clone()))
    }

    /// Reads `key` with `read` under the store's lock, and removes the entry if `read` gives
    /// nothing, so a write racing in between is never the one removed.
    fn read_at<T>(&self, key: &str, now: f64, read: impl FnOnce(&Value) -> Option<T>) -> Option<T> {
        let mut entries = lock(&self.entries);
        let entry = entries.get(key)?;
        let found = entry
            .expires
            .is_none_or(|expires| expires > now)
            .then(|| read(&entry.value))
            .flatten();
        if found.is_none() {
            entries.remove(key);
        }
        found
    }

    /// Sets `key` for `ttl` from now, or until removed with `None`.
    pub fn set(&self, key: impl Into<String>, value: Value, ttl: Option<Duration>) {
        let now = millis(clock::now());
        self.set_until(key, value, ttl.map(|ttl| now + ttl.as_secs_f64() * 1000.0));
    }

    /// Sets `key` until `expires`, in milliseconds on the caller's clock (see
    /// [`get_at`](Self::get_at)).
    pub fn set_until(&self, key: impl Into<String>, value: Value, expires: Option<f64>) {
        lock(&self.entries).insert(key.into(), Entry { value, expires });
    }

    pub fn remove(&self, key: &str) {
        lock(&self.entries).remove(key);
    }

    pub fn clear(&self) {
        lock(&self.entries).clear();
    }

    /// The `Exit` stored for `key`. An entry that doesn't decode as one is an error, as Effect's
    /// `PersistenceStore.get` fails with a `SchemaError`.
    pub fn get_exit<A: DeserializeOwned, E: DeserializeOwned>(
        &self,
        key: &str,
    ) -> Result<Option<Exit<A, E>>, serde_json::Error> {
        self.get(key).map(serde_json::from_value).transpose()
    }

    /// Stores `exit` for `key`, encoded as Effect's `Persistable.serializeExit` encodes it. A zero
    /// `ttl` stores nothing, as Effect's `Persistence` skips it.
    pub fn set_exit<A: Serialize, E: Serialize>(
        &self,
        key: impl Into<String>,
        exit: &Exit<A, E>,
        ttl: Option<Duration>,
    ) -> Result<(), serde_json::Error> {
        if ttl.is_some_and(|ttl| ttl.is_zero()) {
            return Ok(());
        }
        self.set(key, serde_json::to_value(exit)?, ttl);
        Ok(())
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
    /// An entry that no longer decodes is removed and missed, as Effect's `getMany` does.
    pub fn get(&self, key: &K) -> Option<PersistableExit<K>> {
        self.backing
            .read_at(&key.primary_key(), millis(clock::now()), |value| {
                PersistableExit::<K>::deserialize(value).ok()
            })
    }

    pub fn set(&self, key: &K, exit: &PersistableExit<K>) -> Result<(), serde_json::Error> {
        let ttl = (self.time_to_live)(exit, key);
        self.backing.set_exit(key.primary_key(), exit, ttl)
    }

    pub fn remove(&self, key: &K) {
        self.backing.remove(&key.primary_key());
    }

    pub fn clear(&self) {
        self.backing.clear();
    }
}

fn millis(time: SystemTime) -> f64 {
    match time.duration_since(UNIX_EPOCH) {
        Ok(after) => after.as_secs_f64() * 1000.0,
        Err(before) => -before.duration().as_secs_f64() * 1000.0,
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poison| poison.into_inner())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn stores_of_one_id_share_entries_and_others_dont() {
        let persistence = BackingPersistence::memory();
        persistence.make("a").set("k", json!(1), None);
        assert_eq!(persistence.clone().make("a").get("k"), Some(json!(1)));
        assert_eq!(persistence.make("b").get("k"), None);
        persistence.make("a").clear();
        assert_eq!(persistence.make("a").get("k"), None);
    }

    #[test]
    fn an_entry_expires_at_its_time_on_any_clock() {
        let store = BackingPersistence::memory().make("a");
        store.set_until("k", json!("v"), Some(1005.0));
        store.set_until("early", json!("v"), Some(-5000.0));
        store.set_until("far", json!("v"), Some(1e300));
        assert_eq!(store.get_at("k", 1004.0), Some(json!("v")));
        assert_eq!(store.get_at("early", -10_000.0), Some(json!("v")));
        assert_eq!(store.get_at("far", 1e299), Some(json!("v")));
        assert_eq!(store.get_at("k", 1005.0), None);
        // Gone, not hidden: an earlier clock no longer sees it.
        assert_eq!(store.get_at("k", 0.0), None);
    }

    #[test]
    fn exits_round_trip_and_a_zero_ttl_stores_nothing() {
        let store = BackingPersistence::memory().make("a");
        let failed: Exit<i64, String> = Exit::fail("NotFound".into());
        store.set_exit("k", &failed, None).unwrap();
        assert_eq!(store.get_exit("k").unwrap(), Some(failed));
        store
            .set_exit(
                "zero",
                &Exit::<i64, String>::succeed(1),
                Some(Duration::ZERO),
            )
            .unwrap();
        assert_eq!(store.get("zero"), None);
        store.set("bad", json!(1), None);
        assert!(store.get_exit::<i64, String>("bad").is_err());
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

    #[test]
    fn a_typed_store_keys_by_primary_key_and_keeps_effects_encoding() {
        let backing = BackingPersistence::memory();
        let store = Persistence::new(backing.clone()).make("projects", |exit, _: &GetProject| {
            (!exit.is_success()).then_some(Duration::ZERO)
        });
        store
            .set(&GetProject("a"), &Exit::succeed("Sodium".into()))
            .unwrap();
        store
            .set(&GetProject("b"), &Exit::fail("NotFound".into()))
            .unwrap();
        assert_eq!(
            backing.make("projects").get("GetProject:a"),
            Some(json!({ "_tag": "Success", "value": "Sodium" }))
        );
        assert_eq!(store.get(&GetProject("b")), None);

        backing.make("projects").set("GetProject:c", json!(1), None);
        assert_eq!(store.get(&GetProject("c")), None);
        assert_eq!(backing.make("projects").get("GetProject:c"), None);
    }
}
