//! `effect/RcMap`: resources shared by key, looked up on first use and released once no scope
//! holds them.

use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::hash::Hash;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use tokio::sync::watch;
use tokio::task::AbortHandle;

use crate::{Defect, Scope};

type Lookup<K, A, E> =
    Box<dyn Fn(K, Scope) -> Pin<Box<dyn Future<Output = Result<A, E>> + Send>> + Send + Sync>;

/// `RcMap.make`'s options besides the lookup.
pub struct Options<K> {
    idle_time_to_live: Box<dyn Fn(&K) -> Duration + Send + Sync>,
    capacity: usize,
}

impl<K> Default for Options<K> {
    fn default() -> Self {
        Self {
            idle_time_to_live: Box::new(|_| Duration::ZERO),
            capacity: usize::MAX,
        }
    }
}

impl<K> Options<K> {
    pub fn new() -> Self {
        Self::default()
    }

    /// How long a resource no scope holds stays. `Duration::ZERO`, the default, releases it at
    /// once; `Duration::MAX` keeps it until the map closes.
    pub fn idle_time_to_live(self, ttl: Duration) -> Self {
        self.idle_time_to_live_by(move |_| ttl)
    }

    /// [`idle_time_to_live`](Self::idle_time_to_live) by key.
    pub fn idle_time_to_live_by(
        mut self,
        ttl: impl Fn(&K) -> Duration + Send + Sync + 'static,
    ) -> Self {
        self.idle_time_to_live = Box::new(ttl);
        self
    }

    /// At most this many keys, idle ones included; past it, a new key fails.
    pub fn capacity(mut self, capacity: usize) -> Self {
        self.capacity = capacity;
        self
    }
}

/// Why [`RcMap::get`] has no resource.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error<E> {
    /// The lookup failed. Its failure stays until the entry is released or invalidated.
    Failure(E),
    /// `Cause.ExceededCapacityError`: the key is new and the map is full.
    ExceededCapacity(usize),
    /// The map closed, or the entry was invalidated while its lookup ran.
    Interrupted,
}

impl<E: fmt::Display> fmt::Display for Error<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Failure(error) => error.fmt(f),
            Self::ExceededCapacity(capacity) => {
                write!(f, "RcMap attempted to exceed capacity of {capacity}")
            }
            Self::Interrupted => f.write_str("interrupted"),
        }
    }
}

impl<E: fmt::Debug + fmt::Display> std::error::Error for Error<E> {}

#[derive(Clone)]
enum Done<A, E> {
    Success(A),
    Failure(E),
    Defect(Defect),
    Interrupted,
}

struct Entry<A, E> {
    done: watch::Sender<Option<Done<A, E>>>,
    scope: Scope,
    idle_time_to_live: Duration,
    lookup: Mutex<Option<AbortHandle>>,
    // Read and written only under the map's lock.
    live: Mutex<Live>,
}

struct Live {
    ref_count: usize,
    expires_at: Duration,
    timer: Option<AbortHandle>,
}

impl<A, E> Entry<A, E> {
    fn live(&self) -> MutexGuard<'_, Live> {
        self.live
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }

    async fn close(&self) {
        if let Some(lookup) = self.lookup.lock().unwrap_or_else(|p| p.into_inner()).take() {
            lookup.abort();
        }
        self.scope.close().await;
    }
}

type Entries<K, A, E> = Option<HashMap<K, Arc<Entry<A, E>>>>;

struct Inner<K, A, E> {
    lookup: Lookup<K, A, E>,
    options: Options<K>,
    // `None` once the owner's scope closed.
    state: Mutex<Entries<K, A, E>>,
}

/// `RcMap`: [`get`](Self::get) looks a key up once and shares the resource, or its failure, with
/// every caller until the last of their scopes closes. The lookup runs on its own task in a scope
/// of the entry's, closed when the entry is released, invalidated, or the map's owner closes.
pub struct RcMap<K, A, E>(Arc<Inner<K, A, E>>);

impl<K, A, E> Clone for RcMap<K, A, E> {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

impl<K, A, E> RcMap<K, A, E>
where
    K: Hash + Eq + Clone + Send + Sync + 'static,
    A: Clone + Send + Sync + 'static,
    E: Clone + Send + Sync + 'static,
{
    /// `RcMap.make`: a map that lives until `owner` closes, releasing every entry then.
    pub fn make<F>(
        owner: &Scope,
        lookup: impl Fn(K, Scope) -> F + Send + Sync + 'static,
        options: Options<K>,
    ) -> Self
    where
        F: Future<Output = Result<A, E>> + Send + 'static,
    {
        let map = Self(Arc::new(Inner {
            lookup: Box::new(move |key, scope| Box::pin(lookup(key, scope))),
            options,
            state: Mutex::new(Some(HashMap::new())),
        }));
        let weak = Arc::downgrade(&map.0);
        owner.add_finalizer(async move {
            let Some(inner) = weak.upgrade() else { return };
            let entries = inner.state().take().unwrap_or_default();
            for entry in entries.into_values() {
                if let Some(timer) = entry.live().timer.take() {
                    timer.abort();
                }
                entry.close().await;
            }
        });
        map
    }

    /// `RcMap.get`: the resource for `key`, held until `scope` closes.
    pub async fn get(&self, key: K, scope: &Scope) -> Result<A, Error<E>> {
        let entry = {
            let mut state = self.0.state();
            let Some(map) = state.as_mut() else {
                return Err(Error::Interrupted);
            };
            match map.get(&key) {
                Some(entry) => {
                    entry.live().ref_count += 1;
                    Arc::clone(entry)
                }
                None if map.len() >= self.0.options.capacity => {
                    return Err(Error::ExceededCapacity(self.0.options.capacity));
                }
                None => {
                    let entry = self.start(key.clone());
                    map.insert(key.clone(), Arc::clone(&entry));
                    entry
                }
            }
        };
        self.hold(key, &entry, scope);
        settled(&entry).await
    }

    /// `RcMap.getOption`: [`get`](Self::get) for a key the map holds, without a lookup otherwise.
    pub async fn get_option(&self, key: K, scope: &Scope) -> Result<Option<A>, Error<E>> {
        let entry = {
            let state = self.0.state();
            let Some(entry) = state.as_ref().and_then(|map| map.get(&key)) else {
                return Ok(None);
            };
            entry.live().ref_count += 1;
            Arc::clone(entry)
        };
        self.hold(key, &entry, scope);
        settled(&entry).await.map(Some)
    }

    /// `RcMap.keys`: every key the map holds, none once it closed.
    pub fn keys(&self) -> Vec<K> {
        self.0
            .state()
            .as_ref()
            .map(|map| map.keys().cloned().collect())
            .unwrap_or_default()
    }

    /// `RcMap.has`.
    pub fn has(&self, key: &K) -> bool {
        self.0
            .state()
            .as_ref()
            .is_some_and(|map| map.contains_key(key))
    }

    /// `RcMap.invalidate`: drops `key`, so the next `get` looks it up again. The resource is
    /// released now if no scope holds it, or else when the last one closes.
    pub async fn invalidate(&self, key: &K) {
        let entry = {
            let mut state = self.0.state();
            let Some(entry) = state.as_mut().and_then(|map| map.remove(key)) else {
                return;
            };
            if entry.live().ref_count > 0 {
                return;
            }
            entry
        };
        entry.close().await;
    }

    /// `RcMap.touch`: restarts `key`'s idle time.
    pub fn touch(&self, key: &K) {
        let state = self.0.state();
        if let Some(entry) = state.as_ref().and_then(|map| map.get(key))
            && !entry.idle_time_to_live.is_zero()
        {
            entry.live().expires_at = deadline(entry.idle_time_to_live);
        }
    }

    fn start(&self, key: K) -> Arc<Entry<A, E>> {
        let (done, _) = watch::channel(None);
        let entry = Arc::new(Entry {
            done,
            scope: Scope::new(),
            idle_time_to_live: (self.0.options.idle_time_to_live)(&key),
            lookup: Mutex::new(None),
            live: Mutex::new(Live {
                ref_count: 1,
                expires_at: Duration::ZERO,
                timer: None,
            }),
        });
        let lookup = tokio::spawn((self.0.lookup)(key.clone(), entry.scope.clone()));
        *entry.lookup.lock().unwrap_or_else(|p| p.into_inner()) = Some(lookup.abort_handle());
        let (map, observed) = (self.clone(), Arc::clone(&entry));
        tokio::spawn(async move {
            let done = match lookup.await {
                Ok(Ok(value)) => Done::Success(value),
                Ok(Err(error)) => Done::Failure(error),
                Err(join) if join.is_panic() => Done::Defect(Defect::from_panic(join.into_panic())),
                Err(_) => {
                    map.remove_interrupted(&key, &observed).await;
                    Done::Interrupted
                }
            };
            observed
                .lookup
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .take();
            observed.done.send_replace(Some(done));
        });
        entry
    }

    /// Interruption is abandonment: the next `get` looks the key up again.
    async fn remove_interrupted(&self, key: &K, entry: &Arc<Entry<A, E>>) {
        {
            let mut state = self.0.state();
            let Some(map) = state.as_mut() else { return };
            if !map
                .get(key)
                .is_some_and(|current| Arc::ptr_eq(current, entry))
            {
                return;
            }
            map.remove(key);
            if entry.live().ref_count > 0 {
                return;
            }
        }
        entry.scope.close().await;
    }

    fn hold(&self, key: K, entry: &Arc<Entry<A, E>>, scope: &Scope) {
        let (map, entry) = (self.clone(), Arc::clone(entry));
        scope.add_finalizer(async move { map.release(key, entry).await });
    }

    async fn release(&self, key: K, entry: Arc<Entry<A, E>>) {
        let close = {
            let mut state = self.0.state();
            let mut live = entry.live();
            live.ref_count -= 1;
            if live.ref_count > 0 {
                return;
            }
            let ttl = entry.idle_time_to_live;
            match state.as_mut() {
                None => true,
                Some(map)
                    if !map
                        .get(&key)
                        .is_some_and(|current| Arc::ptr_eq(current, &entry)) =>
                {
                    true
                }
                Some(map) if ttl.is_zero() => {
                    map.remove(&key);
                    true
                }
                Some(_) if ttl == Duration::MAX => false,
                Some(_) => {
                    live.expires_at = deadline(ttl);
                    if live.timer.is_none() {
                        let (map, entry) = (self.clone(), Arc::clone(&entry));
                        live.timer = Some(tokio::spawn(map.expire(key, entry)).abort_handle());
                    }
                    false
                }
            }
        };
        if close {
            entry.close().await;
        }
    }

    /// The idle timer, which belongs to the map rather than to the last borrower.
    async fn expire(self, key: K, entry: Arc<Entry<A, E>>) {
        loop {
            match self.expiry(&key, &entry) {
                Expiry::Wait(remaining) => crate::clock::sleep(remaining).await,
                Expiry::Release => return entry.scope.close().await,
                Expiry::Keep => return,
            }
        }
    }

    fn expiry(&self, key: &K, entry: &Arc<Entry<A, E>>) -> Expiry {
        let mut state = self.0.state();
        let mut live = entry.live();
        let remaining = live.expires_at.saturating_sub(crate::clock::monotonic());
        if !remaining.is_zero() {
            return Expiry::Wait(remaining);
        }
        live.timer = None;
        match state.as_mut() {
            Some(map)
                if live.ref_count == 0
                    && map
                        .get(key)
                        .is_some_and(|current| Arc::ptr_eq(current, entry)) =>
            {
                map.remove(key);
                Expiry::Release
            }
            _ => Expiry::Keep,
        }
    }
}

enum Expiry {
    Wait(Duration),
    Release,
    Keep,
}

impl<K, A, E> Inner<K, A, E> {
    fn state(&self) -> MutexGuard<'_, Entries<K, A, E>> {
        self.state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }
}

fn deadline(ttl: Duration) -> Duration {
    crate::clock::monotonic().saturating_add(ttl)
}

async fn settled<A: Clone, E: Clone>(entry: &Entry<A, E>) -> Result<A, Error<E>> {
    let mut done = entry.done.subscribe();
    let done = match done.wait_for(Option::is_some).await {
        Ok(done) => done.clone().expect("waited for"),
        Err(_) => Done::Interrupted,
    };
    match done {
        Done::Success(value) => Ok(value),
        Done::Failure(error) => Err(Error::Failure(error)),
        Done::Defect(defect) => crate::die(defect),
        Done::Interrupted => Err(Error::Interrupted),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scoped;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// `Effect.scoped(RcMap.get(map, key))`.
    async fn borrow(map: &RcMap<String, String, ()>, key: &str) -> Result<String, Error<()>> {
        let map = map.clone();
        let key = key.to_owned();
        scoped(|scope| async move { map.get(key, &scope).await }).await
    }

    type Log = Arc<Mutex<Vec<String>>>;

    /// A map whose lookup answers `key:n` for its `n`th lookup and logs each release.
    fn logged(owner: &Scope, options: Options<String>) -> (RcMap<String, String, ()>, Log) {
        let log: Log = Arc::default();
        let looked = Arc::new(AtomicUsize::new(0));
        let releases = Arc::clone(&log);
        let map = RcMap::make(
            owner,
            move |key: String, scope: Scope| {
                let (log, n) = (Arc::clone(&releases), looked.fetch_add(1, Ordering::SeqCst));
                async move {
                    log.lock().unwrap().push(format!("acquire {key}"));
                    let released = key.clone();
                    scope.add_finalizer(async move {
                        log.lock().unwrap().push(format!("release {released}"));
                    });
                    Ok(format!("{key}:{n}"))
                }
            },
            options,
        );
        (map, log)
    }

    fn entries(log: &Log) -> Vec<String> {
        log.lock().unwrap().clone()
    }

    async fn settle() {
        for _ in 0..20 {
            tokio::task::yield_now().await;
        }
    }

    #[tokio::test]
    async fn deallocation() {
        let owner = Scope::new();
        let (map, log) = logged(&owner, Options::new());
        let scope = Scope::new();
        assert_eq!(map.get("foo".into(), &scope).await, Ok("foo:0".into()));
        assert_eq!(map.get("foo".into(), &scope).await, Ok("foo:0".into()));
        assert_eq!(map.get("bar".into(), &scope).await, Ok("bar:1".into()));
        assert_eq!(entries(&log), ["acquire foo", "acquire bar"]);
        scope.close().await;
        assert_eq!(
            entries(&log),
            ["acquire foo", "acquire bar", "release bar", "release foo"]
        );
        assert!(map.keys().is_empty());

        let scope = Scope::new();
        assert_eq!(map.get("baz".into(), &scope).await, Ok("baz:2".into()));
        owner.close().await;
        assert!(entries(&log).ends_with(&["release baz".into()]));
        assert_eq!(
            map.get("qux".into(), &Scope::new()).await,
            Err(Error::Interrupted)
        );
    }

    #[tokio::test(start_paused = true)]
    async fn idle_time_to_live() {
        let owner = Scope::new();
        let (map, log) = logged(
            &owner,
            Options::new().idle_time_to_live(Duration::from_secs(1)),
        );
        borrow(&map, "foo").await.unwrap();
        assert_eq!(entries(&log), ["acquire foo"]);
        tokio::time::sleep(Duration::from_millis(500)).await;
        settle().await;
        assert_eq!(entries(&log), ["acquire foo"]);
        let scope = Scope::new();
        assert_eq!(map.get("foo".into(), &scope).await, Ok("foo:0".into()));
        tokio::time::sleep(Duration::from_secs(2)).await;
        settle().await;
        assert_eq!(entries(&log), ["acquire foo"]);
        scope.close().await;
        tokio::time::sleep(Duration::from_millis(500)).await;
        settle().await;
        assert_eq!(entries(&log), ["acquire foo"]);
        tokio::time::sleep(Duration::from_millis(600)).await;
        settle().await;
        assert_eq!(entries(&log), ["acquire foo", "release foo"]);
    }

    #[tokio::test(start_paused = true)]
    async fn touch() {
        let owner = Scope::new();
        let (map, log) = logged(
            &owner,
            Options::new().idle_time_to_live(Duration::from_secs(1)),
        );
        borrow(&map, "foo").await.unwrap();
        tokio::time::sleep(Duration::from_millis(500)).await;
        map.touch(&"foo".to_owned());
        tokio::time::sleep(Duration::from_millis(500)).await;
        settle().await;
        assert_eq!(entries(&log), ["acquire foo"]);
        tokio::time::sleep(Duration::from_millis(600)).await;
        settle().await;
        assert_eq!(entries(&log), ["acquire foo", "release foo"]);
    }

    #[tokio::test(start_paused = true)]
    async fn dynamic_idle_time_to_live() {
        let owner = Scope::new();
        let options =
            Options::new().idle_time_to_live_by(|key: &String| match key.starts_with("short") {
                true => Duration::from_secs(1),
                false => Duration::from_secs(3),
            });
        let (map, log) = logged(&owner, options);
        borrow(&map, "short-a").await.unwrap();
        borrow(&map, "long-a").await.unwrap();
        tokio::time::sleep(Duration::from_millis(1500)).await;
        settle().await;
        assert!(entries(&log).contains(&"release short-a".to_owned()));
        assert!(!entries(&log).contains(&"release long-a".to_owned()));
        tokio::time::sleep(Duration::from_secs(2)).await;
        settle().await;
        assert!(entries(&log).contains(&"release long-a".to_owned()));
    }

    #[tokio::test]
    async fn capacity() {
        let owner = Scope::new();
        let (map, _) = logged(
            &owner,
            Options::new().capacity(2).idle_time_to_live(Duration::MAX),
        );
        let scope = Scope::new();
        map.get("a".into(), &scope).await.unwrap();
        map.get("b".into(), &scope).await.unwrap();
        assert_eq!(
            map.get("c".into(), &scope).await,
            Err(Error::ExceededCapacity(2))
        );
        map.invalidate(&"a".to_owned()).await;
        scope.close().await;
        assert_eq!(map.get("c".into(), &Scope::new()).await, Ok("c:2".into()));
    }

    #[tokio::test]
    async fn invalidate_releases_an_idle_entry_and_waits_for_a_held_one() {
        let owner = Scope::new();
        let (map, log) = logged(&owner, Options::new().idle_time_to_live(Duration::MAX));
        borrow(&map, "idle").await.unwrap();
        map.invalidate(&"idle".to_owned()).await;
        assert_eq!(entries(&log), ["acquire idle", "release idle"]);

        let scope = Scope::new();
        map.get("held".into(), &scope).await.unwrap();
        map.invalidate(&"held".to_owned()).await;
        assert!(!map.has(&"held".to_owned()));
        assert!(!entries(&log).contains(&"release held".to_owned()));
        assert_eq!(map.get("held".into(), &scope).await, Ok("held:2".into()));
        scope.close().await;
        // The invalidated one goes; its replacement idles on, as the map never expires it.
        let log = entries(&log);
        assert_eq!(log.iter().filter(|line| *line == "release held").count(), 1);
        assert!(map.has(&"held".to_owned()));
    }

    #[tokio::test]
    async fn get_option_returns_none_without_a_lookup_when_missing() {
        let owner = Scope::new();
        let (map, log) = logged(&owner, Options::new().idle_time_to_live(Duration::MAX));
        assert_eq!(map.get_option("foo".into(), &Scope::new()).await, Ok(None));
        assert!(entries(&log).is_empty());
        borrow(&map, "foo").await.unwrap();
        let held = {
            let map = map.clone();
            scoped(|scope| async move { map.get_option("foo".into(), &scope).await }).await
        };
        assert_eq!(held, Ok(Some("foo:0".into())));
        owner.close().await;
        assert_eq!(map.get_option("foo".into(), &Scope::new()).await, Ok(None));
    }

    #[tokio::test]
    async fn shares_an_in_flight_entry_and_a_cached_failure() {
        let owner = Scope::new();
        let (go, wait) = watch::channel(false);
        let looked = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&looked);
        let map = RcMap::make(
            &owner,
            move |_: String, _| {
                counted.fetch_add(1, Ordering::SeqCst);
                let mut wait = wait.clone();
                async move {
                    wait.wait_for(|go| *go).await.unwrap();
                    Err::<(), _>("failed")
                }
            },
            Options::new().idle_time_to_live(Duration::MAX),
        );
        let scope = Scope::new();
        let (first, second) = (map.get("k".into(), &scope), map.get("k".into(), &scope));
        go.send_replace(true);
        let (first, second) = tokio::join!(first, second);
        assert_eq!(first, Err(Error::Failure("failed")));
        assert_eq!(second, Err(Error::Failure("failed")));
        assert_eq!(
            map.get("k".into(), &scope).await,
            Err(Error::Failure("failed"))
        );
        assert_eq!(looked.load(Ordering::SeqCst), 1);
    }

    fn boom() -> Result<(), ()> {
        crate::die("boom")
    }

    #[tokio::test]
    async fn shares_a_dying_lookups_defect_with_later_borrowers() {
        let owner = Scope::new();
        let map: RcMap<String, (), ()> = RcMap::make(
            &owner,
            |_, _| async { boom() },
            Options::new().idle_time_to_live(Duration::MAX),
        );
        for _ in 0..2 {
            let map = map.clone();
            let died = tokio::spawn(async move { map.get("k".into(), &Scope::new()).await }).await;
            assert!(died.unwrap_err().is_panic());
        }
    }

    #[tokio::test]
    async fn drops_an_interrupted_lookup_and_closes_its_scope() {
        let owner = Scope::new();
        let finalized = Arc::new(AtomicUsize::new(0));
        let closed = Arc::clone(&finalized);
        let map: RcMap<String, (), ()> = RcMap::make(
            &owner,
            move |_, scope: Scope| {
                let closed = Arc::clone(&closed);
                async move {
                    scope.add_finalizer(async move {
                        closed.fetch_add(1, Ordering::SeqCst);
                    });
                    std::future::pending().await
                }
            },
            Options::new(),
        );
        let scope = Scope::new();
        let waiting = tokio::spawn({
            let (map, scope) = (map.clone(), scope.clone());
            async move { map.get("k".into(), &scope).await }
        });
        settle().await;
        map.invalidate(&"k".to_owned()).await;
        assert!(!map.has(&"k".to_owned()));
        scope.close().await;
        settle().await;
        assert_eq!(finalized.load(Ordering::SeqCst), 1);
        assert_eq!(waiting.await.unwrap(), Err(Error::Interrupted));
    }

    #[tokio::test(start_paused = true)]
    async fn an_invalidated_entrys_idle_timer_cannot_remove_its_replacement() {
        let owner = Scope::new();
        let (map, log) = logged(
            &owner,
            Options::new().idle_time_to_live(Duration::from_secs(1)),
        );
        borrow(&map, "k").await.unwrap();
        map.invalidate(&"k".to_owned()).await;
        let scope = Scope::new();
        assert_eq!(map.get("k".into(), &scope).await, Ok("k:1".into()));
        tokio::time::sleep(Duration::from_secs(2)).await;
        settle().await;
        assert!(map.has(&"k".to_owned()));
        assert_eq!(entries(&log), ["acquire k", "release k", "acquire k"]);
        scope.close().await;
    }
}
