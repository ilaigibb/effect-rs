//! `effect/persistence`: stores of encoded request results with time limits, which Effect's
//! `RequestResolver.persisted` caches through.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::{Exit, clock};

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
        let mut entries = lock(&self.entries);
        let entry = entries.get(key)?;
        if entry.expires.is_some_and(|expires| expires <= now) {
            entries.remove(key);
            return None;
        }
        Some(entry.value.clone())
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
}
