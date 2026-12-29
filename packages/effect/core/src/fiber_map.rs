//! `effect/FiberMap`: running fibers by key, interrupted together.

use std::collections::{HashMap, hash_map};
use std::future::Future;
use std::hash::Hash;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};

use tokio::sync::Notify;

use crate::{Cause, Exit, Fiber, FiberId, InterruptHandle, Never, Reason, Scope, new_fiber_id};

/// How a [`FiberMap`] or a [`FiberHandle`](crate::FiberHandle) takes in a fiber.
#[derive(Clone, Copy, Debug, Default)]
pub struct Options {
    /// Keep the fiber already running there and skip the new one.
    pub only_if_missing: bool,
    /// Make `join` fail when anyone but the map itself interrupts the fiber.
    pub propagate_interruption: bool,
}

/// Effect's `FiberMap`: at most one current fiber per key. A fiber leaves the map once it has
/// ended, finalizers included, and before its own `join` resolves.
///
/// Clones share one map. Dropping the last one interrupts every fiber without waiting. A fiber that
/// holds a clone of its own map keeps the map alive, so [`close`](Self::close) that one, or tie it
/// to a scope with [`make`](Self::make).
pub struct FiberMap<K, E = Never>(Arc<Inner<K, E>>);

struct Inner<K, E> {
    /// Who the map's own interrupts name, as Effect's `internalFiberId`.
    id: FiberId,
    state: Mutex<State<K, E>>,
    /// Notified after a fiber left the map, and after the map closed.
    changed: Notify,
}

struct State<K, E> {
    closed: bool,
    backing: HashMap<K, InterruptHandle>,
    /// The fibers in `backing`, and the replaced or closed ones that still run their cleanup.
    fibers: HashMap<FiberId, Owned>,
    failure: Option<Cause<E>>,
}

struct Owned {
    fiber: InterruptHandle,
    /// How many [`Entry`]s the fiber has: `set` can give one fiber several keys.
    entries: usize,
}

impl<K, E> Inner<K, E> {
    fn state(&self) -> MutexGuard<'_, State<K, E>> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    async fn until<T>(&self, mut ready: impl FnMut(&State<K, E>) -> Option<T>) -> T {
        loop {
            // Made before the look at the state, so it catches a change right after it.
            let changed = self.changed.notified();
            let value = ready(&self.state());
            if let Some(value) = value {
                return value;
            }
            changed.await;
        }
    }

    async fn interrupt_all(&self, fibers: Vec<InterruptHandle>) {
        for fiber in &fibers {
            fiber.interrupt_as(Some(self.id));
        }
        for fiber in fibers {
            self.until(|state| (!state.fibers.contains_key(&fiber.id())).then_some(()))
                .await;
        }
    }
}

impl<K, E> Drop for Inner<K, E> {
    fn drop(&mut self) {
        for owned in self.state().fibers.values() {
            owned.fiber.interrupt_as(Some(self.id));
        }
    }
}

/// A fiber's place in the map, given up when dropped, even unfinished by a runtime shutting down.
struct Entry<K: Eq + Hash, E> {
    map: Weak<Inner<K, E>>,
    key: K,
    fiber: FiberId,
    propagate_interruption: bool,
    failure: Option<Cause<E>>,
}

impl<K: Eq + Hash, E: Clone> Entry<K, E> {
    fn finish<A>(mut self, exit: &Exit<A, E>) {
        if let Exit::Failure { cause } = exit
            && self.reports(cause)
        {
            self.failure = Some(cause.clone());
        }
    }

    fn reports(&self, cause: &Cause<E>) -> bool {
        if !self.propagate_interruption {
            return !cause.is_interrupted_only();
        }
        self.map.upgrade().is_some_and(|map| {
            !cause.reasons.iter().any(|reason| {
                matches!(reason, Reason::Interrupt { fiber_id: Some(id) } if *id == map.id)
            })
        })
    }
}

impl<K: Eq + Hash, E> Drop for Entry<K, E> {
    fn drop(&mut self) {
        let Some(map) = self.map.upgrade() else {
            return;
        };
        // A key, or a finalizer the fiber never ran, may use the map as it drops: do it unlocked.
        let _removed = {
            let mut state = map.state();
            let mut owned = None;
            if let hash_map::Entry::Occupied(mut fiber) = state.fibers.entry(self.fiber) {
                fiber.get_mut().entries -= 1;
                if fiber.get().entries == 0 {
                    owned = Some(fiber.remove());
                }
            }
            let current = state.backing.get(&self.key);
            let keyed = if current.is_some_and(|current| current.id() == self.fiber) {
                state.backing.remove_entry(&self.key)
            } else {
                None
            };
            if !state.closed && state.failure.is_none() {
                state.failure = self.failure.take();
            }
            (owned, keyed)
        };
        map.changed.notify_waiters();
    }
}

impl<K, E> Clone for FiberMap<K, E> {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

impl<K, E> Default for FiberMap<K, E>
where
    K: Eq + Hash + Clone + Send + 'static,
    E: Clone + Send + 'static,
{
    fn default() -> Self {
        Self::new()
    }
}

impl<K, E> FiberMap<K, E>
where
    K: Eq + Hash + Clone + Send + 'static,
    E: Clone + Send + 'static,
{
    /// A map that lives until its last clone is dropped or it is [closed](Self::close).
    pub fn new() -> Self {
        Self(Arc::new(Inner {
            id: new_fiber_id(),
            state: Mutex::new(State {
                closed: false,
                backing: HashMap::new(),
                fibers: HashMap::new(),
                failure: None,
            }),
            changed: Notify::new(),
        }))
    }

    /// `FiberMap.make`: a map `scope` [closes](Self::close) when it closes.
    pub fn make(scope: &Scope) -> Self {
        let map = Self::new();
        let owned = map.clone();
        scope.add_finalizer(async move { owned.close().await });
        map
    }

    /// `FiberMap.run`: runs `future` as the fiber of `key`, interrupting the one it replaces
    /// without waiting for it. Dropping the returned `Fiber` leaves it running in the map.
    pub fn run<A, F>(&self, key: K, future: F) -> Fiber<A, E>
    where
        A: Send + 'static,
        F: Future<Output = Result<A, E>> + Send + 'static,
    {
        self.run_with(key, future, Options::default())
    }

    /// [`run`](Self::run) with options. When it is skipped, or the map is closed, the returned
    /// fiber is already interrupted and nothing of `future` runs, not even the finalizer of an
    /// [`ensuring`](crate::ensuring) around it. So acquire what it cleans up inside `future`.
    pub fn run_with<A, F>(&self, key: K, future: F, options: Options) -> Fiber<A, E>
    where
        A: Send + 'static,
        F: Future<Output = Result<A, E>> + Send + 'static,
    {
        self.run_as(InterruptHandle::new(), key, future, options)
    }

    pub(crate) fn run_as<A, F>(
        &self,
        fiber: InterruptHandle,
        key: K,
        future: F,
        options: Options,
    ) -> Fiber<A, E>
    where
        A: Send + 'static,
        F: Future<Output = Result<A, E>> + Send + 'static,
    {
        // Installed before it starts: spawning runs the caller's code, which may use the map.
        let entry = self.install(key, &fiber, options);
        if entry.is_none() {
            fiber.skip(self.0.id);
        }
        Fiber::spawn_as(fiber, future, move |exit| {
            if let Some(entry) = entry {
                entry.finish(exit);
            }
        })
    }

    /// `FiberMap.set`: gives `key` a fiber that already runs, as [`run`](Self::run) does.
    pub fn set<A: Send + 'static>(&self, key: K, fiber: Fiber<A, E>) {
        self.set_with(key, fiber, Options::default());
    }

    /// [`set`](Self::set) with options. A skipped fiber is interrupted.
    pub fn set_with<A: Send + 'static>(&self, key: K, fiber: Fiber<A, E>, options: Options) {
        if let Some(entry) = self.install(key, &fiber.handle(), options) {
            Fiber::<_, Never>::spawn(async move {
                entry.finish(&fiber.join().await);
                Ok(())
            });
        }
    }

    /// Makes `fiber` the one of `key`. `None` if the map does not take it, and then interrupts it
    /// unless the map already has it there. Panics outside a runtime, before it changes anything.
    fn install(&self, key: K, fiber: &InterruptHandle, options: Options) -> Option<Entry<K, E>> {
        let _ = tokio::runtime::Handle::current();
        let entry_key = key.clone();
        let previous = {
            let mut state = self.0.state();
            let current = state.backing.get(&key);
            if current.is_some_and(|current| current.id() == fiber.id()) {
                return None;
            }
            if state.closed || (options.only_if_missing && current.is_some()) {
                drop(state);
                fiber.interrupt_as(Some(self.0.id));
                return None;
            }
            let owned = state.fibers.entry(fiber.id()).or_insert_with(|| Owned {
                fiber: fiber.clone(),
                entries: 0,
            });
            owned.entries += 1;
            // `insert` alone would drop the second key while locked.
            let previous = state.backing.remove_entry(&key);
            state.backing.insert(key, fiber.clone());
            previous
        };
        if let Some((_, previous)) = &previous {
            previous.interrupt_as(Some(self.0.id));
        }
        Some(Entry {
            map: Arc::downgrade(&self.0),
            key: entry_key,
            fiber: fiber.id(),
            propagate_interruption: options.propagate_interruption,
            failure: None,
        })
    }

    /// `FiberMap.get`: the current fiber of `key`.
    pub fn get(&self, key: &K) -> Option<InterruptHandle> {
        self.0.state().backing.get(key).cloned()
    }

    /// `FiberMap.has`.
    pub fn has(&self, key: &K) -> bool {
        self.0.state().backing.contains_key(key)
    }

    /// `FiberMap.size`: how many keys have a fiber, none once the map is closed.
    pub fn size(&self) -> usize {
        self.0.state().backing.len()
    }

    /// `FiberMap.remove`: interrupts the fiber of `key` and waits for its cleanup.
    pub async fn remove(&self, key: &K) {
        let fiber = self.get(key);
        self.0.interrupt_all(fiber.into_iter().collect()).await;
    }

    /// `FiberMap.clear`: [`remove`](Self::remove) for every key. The map stays open.
    pub async fn clear(&self) {
        let fibers = self.0.state().backing.values().cloned().collect();
        self.0.interrupt_all(fibers).await;
    }

    /// What closing the scope of [`make`](Self::make) does: takes no more fibers, interrupts every
    /// one, replaced ones included, and waits for their cleanup.
    pub async fn close(&self) {
        let (keyed, fibers) = {
            let mut state = self.0.state();
            state.closed = true;
            let fibers = state.fibers.values().map(|owned| owned.fiber.clone());
            let fibers = fibers.collect();
            (std::mem::take(&mut state.backing), fibers)
        };
        drop(keyed);
        self.0.changed.notify_waiters();
        self.0.interrupt_all(fibers).await;
    }

    /// `FiberMap.join`: waits for the first failure that is not an interrupt, or until the map has
    /// closed. The other fibers keep running after a failure.
    pub async fn join(&self) -> Exit<(), E> {
        self.0
            .until(|state| match &state.failure {
                Some(cause) => Some(Exit::Failure {
                    cause: cause.clone(),
                }),
                None => (state.closed && state.fibers.is_empty()).then_some(Exit::succeed(())),
            })
            .await
    }

    /// `FiberMap.awaitEmpty`: waits until no key has a fiber, so at once when the map is closed.
    pub async fn await_empty(&self) {
        self.0
            .until(|state| state.backing.is_empty().then_some(()))
            .await;
    }
}
