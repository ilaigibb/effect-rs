//! `effect/PartitionedSemaphore`: permits shared fairly between keys.

use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::hash::Hash;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard};
use std::task::{Context, Poll, Waker};

/// Permits that keys share, as Effect's `PartitionedSemaphore`. While requests wait, the keys take
/// turns, so a key with a long queue cannot starve the others. Within a key, the first to ask is
/// first.
///
/// A waiting request keeps the permits it was given until it has all of them, so a large one is
/// never overtaken for good. Dropping a wait, or [`with_permits`](Self::with_permits), gives back
/// what it holds.
///
/// A key goes to the back of the line once a request of it is served, or gives up with some of its
/// permits. Effect visits keys in the order they came
/// instead, where keys that keep leaving and coming back can postpone an older one forever.
///
/// ```ignore
/// use rsfx::PartitionedSemaphore;
///
/// // Eight downloads at once, and every host gets its share of them.
/// let downloads = PartitionedSemaphore::new(8);
/// let body = downloads.with_permit("cdn.example.com", fetch(url)).await;
/// ```
pub struct PartitionedSemaphore<K> {
    capacity: usize,
    state: Arc<Mutex<State<K>>>,
}

impl<K> Clone for PartitionedSemaphore<K> {
    fn clone(&self) -> Self {
        Self {
            capacity: self.capacity,
            state: Arc::clone(&self.state),
        }
    }
}

/// Free permits and waiting requests never exist together: a request takes what is free before it
/// waits, and a release goes to whoever waits.
struct State<K> {
    available: usize,
    /// The keys that wait, by their place in line. The first request of the first key is served
    /// until it has all its permits.
    line: BTreeMap<u64, Partition<K>>,
    /// Where each key is in `line`.
    places: HashMap<K, u64>,
    next_id: u64,
}

struct Partition<K> {
    key: K,
    /// By when they asked; never empty.
    waiters: BTreeMap<u64, Waiter>,
}

struct Waiter {
    /// The permits it still needs, never zero.
    missing: usize,
    waker: Waker,
}

/// What left the queue. Dropped, and woken, only after the lock is released: a key or a waker may
/// run code that uses the semaphore.
struct Left<K> {
    waiter: Waiter,
    _partition: Option<(K, Partition<K>)>,
}

impl<K: Eq + Hash + Clone> State<K> {
    fn next_id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    fn enqueue(&mut self, key: &K, waiter: Waiter) -> u64 {
        let id = self.next_id();
        // Clones the key only to keep it: dropping a clone here would run its code under the lock.
        let place = self.places.get(key).copied().unwrap_or_else(|| {
            self.places.insert(key.clone(), id);
            id
        });
        let partition = self.line.entry(place).or_insert_with(|| Partition {
            key: key.clone(),
            waiters: BTreeMap::new(),
        });
        partition.waiters.insert(id, waiter);
        id
    }

    fn waiter(&mut self, key: &K, id: u64) -> Option<&mut Waiter> {
        let place = self.places.get(key)?;
        self.line.get_mut(place)?.waiters.get_mut(&id)
    }

    fn remove(&mut self, key: &K, id: u64) -> Option<Left<K>> {
        let place = *self.places.get(key)?;
        let partition = self.line.get_mut(&place)?;
        let waiter = partition.waiters.remove(&id)?;
        let emptied = partition.waiters.is_empty();
        let _partition = emptied.then(|| self.leave_line(place)).flatten();
        Some(Left { waiter, _partition })
    }

    fn leave_line(&mut self, place: u64) -> Option<(K, Partition<K>)> {
        let partition = self.line.remove(&place)?;
        let (key, _) = self.places.remove_entry(&partition.key)?;
        Some((key, partition))
    }

    /// Ends the turn of the key at `place`.
    fn move_to_back(&mut self, place: u64) {
        let back = self.next_id();
        if let Some(partition) = self.line.remove(&place) {
            if let Some(place) = self.places.get_mut(&partition.key) {
                *place = back;
            }
            self.line.insert(back, partition);
        }
    }

    /// Hands `permits` to those who wait, and keeps the rest free. Answers who has them all.
    fn release(&mut self, mut permits: usize, capacity: usize) -> Vec<Left<K>> {
        let mut served = Vec::new();
        while permits > 0
            && let Some(mut first) = self.line.first_entry()
            && let Some(mut waiter) = first.get_mut().waiters.first_entry()
        {
            let granted = waiter.get().missing.min(permits);
            waiter.get_mut().missing -= granted;
            permits -= granted;
            if waiter.get().missing > 0 {
                break;
            }
            let waiter = waiter.remove();
            let place = *first.key();
            let _partition = if first.get().waiters.is_empty() {
                self.leave_line(place)
            } else {
                self.move_to_back(place);
                None
            };
            served.push(Left { waiter, _partition });
        }
        self.available = self.available.saturating_add(permits).min(capacity);
        served
    }
}

impl<K: Eq + Hash + Clone> PartitionedSemaphore<K> {
    /// `PartitionedSemaphore.make({ permits })`.
    pub fn new(permits: usize) -> Self {
        Self {
            capacity: permits,
            state: Arc::new(Mutex::new(State {
                available: permits,
                line: BTreeMap::new(),
                places: HashMap::new(),
                next_id: 0,
            })),
        }
    }

    fn state(&self) -> MutexGuard<'_, State<K>> {
        self.state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }

    /// `PartitionedSemaphore.capacity`: how many permits there are.
    pub fn capacity(&self) -> usize {
        self.capacity
    }

    /// `PartitionedSemaphore.available`: how many permits are free now.
    pub fn available(&self) -> usize {
        self.state().available
    }

    /// `PartitionedSemaphore.take`: waits for `permits` in the queue of `key`. More than there are
    /// waits forever.
    pub fn take(&self, key: K, permits: usize) -> TakePartitioned<'_, K> {
        TakePartitioned {
            semaphore: self,
            key,
            permits,
            state: TakeState::Asking,
        }
    }

    /// `PartitionedSemaphore.release`: gives back `permits`, and answers how many are free.
    pub fn release(&self, permits: usize) -> usize {
        self.release_locked(self.state(), permits)
    }

    fn release_locked(&self, mut state: MutexGuard<'_, State<K>>, permits: usize) -> usize {
        let served = state.release(permits, self.capacity);
        let available = state.available;
        drop(state);
        for left in served {
            left.waiter.waker.wake();
        }
        available
    }

    /// `PartitionedSemaphore.withPermits`: runs `work` holding `permits`, given back however it
    /// ends.
    pub async fn with_permits<F: Future>(&self, key: K, permits: usize, work: F) -> F::Output {
        self.take(key, permits).await;
        let _held = Held(self, permits);
        work.await
    }

    /// `PartitionedSemaphore.withPermit`.
    pub async fn with_permit<F: Future>(&self, key: K, work: F) -> F::Output {
        self.with_permits(key, 1, work).await
    }

    /// `PartitionedSemaphore.withPermitsIfAvailable`: runs `work` only if `permits` are free now.
    pub async fn with_permits_if_available<F: Future>(
        &self,
        permits: usize,
        work: F,
    ) -> Option<F::Output> {
        {
            let mut state = self.state();
            state.available = state.available.checked_sub(permits)?;
        }
        let _held = Held(self, permits);
        Some(work.await)
    }
}

struct Held<'a, K: Eq + Hash + Clone>(&'a PartitionedSemaphore<K>, usize);

impl<K: Eq + Hash + Clone> Drop for Held<'_, K> {
    fn drop(&mut self) {
        self.0.release(self.1);
    }
}

/// The future of [`PartitionedSemaphore::take`].
pub struct TakePartitioned<'a, K: Eq + Hash + Clone> {
    semaphore: &'a PartitionedSemaphore<K>,
    key: K,
    permits: usize,
    state: TakeState,
}

#[derive(Clone, Copy)]
enum TakeState {
    Asking,
    /// In the queue under this id, until it has every permit.
    Waiting(u64),
    Done,
}

// Nothing in it is ever pinned.
impl<K: Eq + Hash + Clone> Unpin for TakePartitioned<'_, K> {}

impl<K: Eq + Hash + Clone> Future for TakePartitioned<'_, K> {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        let this = &mut *self;
        // Declared before the lock, so what it replaces is dropped after it.
        let mut waker = cx.waker().clone();
        let mut state = this.semaphore.state();
        match this.state {
            TakeState::Asking if this.permits > this.semaphore.capacity => return Poll::Pending,
            TakeState::Asking => {
                let taken = state.available.min(this.permits);
                state.available -= taken;
                let missing = this.permits - taken;
                if missing > 0 {
                    let id = state.enqueue(&this.key, Waiter { missing, waker });
                    this.state = TakeState::Waiting(id);
                    return Poll::Pending;
                }
            }
            TakeState::Waiting(id) => {
                if let Some(waiter) = state.waiter(&this.key, id) {
                    std::mem::swap(&mut waiter.waker, &mut waker);
                    return Poll::Pending;
                }
            }
            TakeState::Done => panic!("`take` polled after it completed"),
        }
        this.state = TakeState::Done;
        Poll::Ready(())
    }
}

impl<K: Eq + Hash + Clone> Drop for TakePartitioned<'_, K> {
    fn drop(&mut self) {
        if let TakeState::Waiting(id) = self.state {
            let mut state = self.semaphore.state();
            let left = state.remove(&self.key, id);
            // Served but not polled since: it has them all.
            let missing = left.as_ref().map_or(0, |left| left.waiter.missing);
            let held = self.permits - missing;
            // What it was given was its key's turn. If the key kept its place, large requests that
            // keep giving up would hand their permits to each other forever.
            if missing > 0
                && held > 0
                && let Some(place) = state.places.get(&self.key).copied()
            {
                state.move_to_back(place);
            }
            self.semaphore.release_locked(state, held);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn poll<F: Future + Unpin>(future: &mut F) -> Poll<F::Output> {
        Pin::new(future).poll(&mut Context::from_waker(Waker::noop()))
    }

    /// Requests that all wait, in the order given.
    fn waiting<'a>(
        semaphore: &'a PartitionedSemaphore<&'static str>,
        requests: &[(&'static str, usize)],
    ) -> Vec<TakePartitioned<'a, &'static str>> {
        requests
            .iter()
            .map(|(key, permits)| {
                let mut take = semaphore.take(key, *permits);
                assert!(poll(&mut take).is_pending());
                take
            })
            .collect()
    }

    /// Releases one permit at a time, and answers which request each completed.
    fn order(
        semaphore: &PartitionedSemaphore<&'static str>,
        mut takes: Vec<TakePartitioned<'_, &'static str>>,
        releases: usize,
    ) -> Vec<Option<usize>> {
        let mut left: Vec<usize> = (0..takes.len()).collect();
        (0..releases)
            .map(|_| {
                semaphore.release(1);
                let at = left.iter().position(|at| poll(&mut takes[*at]).is_ready());
                at.map(|at| left.remove(at))
            })
            .collect()
    }

    #[tokio::test]
    async fn keys_take_turns_and_each_key_is_first_come_first_served() {
        let semaphore = PartitionedSemaphore::new(1);
        semaphore.take("holder", 1).await;
        let takes = waiting(
            &semaphore,
            &[("a", 1), ("a", 1), ("a", 1), ("b", 1), ("c", 1), ("b", 1)],
        );
        let order: Vec<_> = order(&semaphore, takes, 6).into_iter().flatten().collect();
        assert_eq!(order, [0, 3, 4, 1, 5, 2]);
    }

    #[tokio::test]
    async fn a_key_that_comes_later_waits_for_its_turn() {
        let semaphore = PartitionedSemaphore::new(1);
        semaphore.take("holder", 1).await;
        let mut takes = waiting(&semaphore, &[("a", 1), ("a", 1), ("b", 1)]);
        semaphore.release(1);
        assert!(poll(&mut takes[0]).is_ready());
        takes.extend(waiting(&semaphore, &[("c", 1)]));
        takes.remove(0);
        // `a` was served, so it is behind `b`, but not behind `c`, which came after.
        assert_eq!(order(&semaphore, takes, 3), [Some(1), Some(0), Some(2)]);
    }

    #[tokio::test]
    async fn keys_that_keep_coming_back_do_not_starve_an_older_one() {
        let semaphore = PartitionedSemaphore::new(1);
        semaphore.take("holder", 1).await;
        let mut old = waiting(&semaphore, &[("old", 1), ("old", 1)]);
        let mut others = waiting(&semaphore, &[("x", 1), ("y", 1)]);
        semaphore.release(1);
        assert!(poll(&mut old.remove(0)).is_ready());
        let mut turns = 0;
        while poll(&mut old[0]).is_pending() {
            turns += 1;
            assert!(turns < 5, "`old` never got its second turn");
            semaphore.release(1);
            for (at, key) in ["x", "y"].into_iter().enumerate() {
                if poll(&mut others[at]).is_ready() {
                    others[at] = semaphore.take(key, 1);
                    assert!(poll(&mut others[at]).is_pending());
                }
            }
        }
        assert_eq!(turns, 3);
    }

    #[tokio::test]
    async fn keys_and_wakers_are_dropped_and_woken_outside_the_lock() {
        type Shared = PartitionedSemaphore<Key>;
        /// Uses the semaphore as it goes, which would deadlock under its lock.
        #[derive(Clone)]
        struct Key(&'static str, std::sync::Weak<Mutex<Option<Shared>>>);
        impl Key {
            fn touch(&self) {
                if let Some(shared) = self.1.upgrade()
                    && let Ok(shared) = shared.try_lock()
                    && let Some(semaphore) = &*shared
                {
                    semaphore.available();
                }
            }
        }
        impl PartialEq for Key {
            fn eq(&self, other: &Self) -> bool {
                self.0 == other.0
            }
        }
        impl Eq for Key {}
        impl Hash for Key {
            fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
                self.0.hash(state);
            }
        }
        impl Drop for Key {
            fn drop(&mut self) {
                self.touch();
            }
        }
        impl std::task::Wake for Key {
            fn wake(self: Arc<Self>) {
                self.touch();
            }
        }

        let semaphore = Shared::new(1);
        let shared = Arc::new(Mutex::new(Some(semaphore.clone())));
        let key = |name| Key(name, Arc::downgrade(&shared));
        let mut takes: Vec<_> = ["held", "a", "a", "b"]
            .map(|name| semaphore.take(key(name), 1))
            .into();
        for round in ["first", "second"] {
            for take in takes.iter_mut().skip(usize::from(round == "second")) {
                let waker = Waker::from(Arc::new(key(round)));
                let _ = Pin::new(take).poll(&mut Context::from_waker(&waker));
            }
        }
        semaphore.release(1);
        drop(takes);
        assert_eq!(semaphore.available(), 1);
        shared.lock().unwrap().take();
    }

    #[tokio::test]
    async fn a_large_request_keeps_what_it_was_given_until_it_has_it_all() {
        let semaphore = PartitionedSemaphore::new(3);
        semaphore.take("holder", 2).await;
        // The first takes the free permit too, so it needs two more.
        let takes = waiting(&semaphore, &[("large", 3), ("small", 1)]);
        assert_eq!(semaphore.available(), 0);
        assert_eq!(order(&semaphore, takes, 3), [None, Some(0), Some(1)]);
    }

    #[tokio::test]
    async fn waiters_for_every_permit_in_different_partitions_do_not_deadlock() {
        let semaphore = PartitionedSemaphore::new(2);
        semaphore.take("holder", 2).await;
        let tasks: Vec<_> = ["x", "y"]
            .map(|key| {
                let semaphore = semaphore.clone();
                tokio::spawn(async move { semaphore.with_permits(key, 2, async {}).await })
            })
            .into();
        tokio::task::yield_now().await;
        semaphore.release(2);
        for task in tasks {
            task.await.unwrap();
        }
        assert_eq!(semaphore.available(), 2);
    }

    #[tokio::test]
    async fn dropping_a_partly_served_wait_gives_back_what_it_had() {
        let semaphore = PartitionedSemaphore::new(4);
        semaphore.take("a", 3).await;
        let takes = waiting(&semaphore, &[("b", 3)]);
        semaphore.release(1);
        assert_eq!(semaphore.available(), 0);
        drop(takes);
        assert_eq!(semaphore.available(), 2);
        assert_eq!(semaphore.release(2), 4);
    }

    #[tokio::test]
    async fn large_requests_that_give_up_do_not_starve_a_small_one() {
        let semaphore = PartitionedSemaphore::new(3);
        semaphore.take("job", 1).await;
        let mut takes = waiting(&semaphore, &[("big", 3), ("small", 1), ("big", 3)]);
        drop(takes.remove(0));
        assert!(poll(&mut takes[0]).is_ready());
        assert!(poll(&mut takes[1]).is_pending());
    }

    #[tokio::test]
    async fn giving_up_before_any_permit_keeps_the_place_of_the_key() {
        let semaphore = PartitionedSemaphore::new(1);
        semaphore.take("job", 1).await;
        let mut takes = waiting(&semaphore, &[("a", 1), ("b", 1), ("a", 1)]);
        drop(takes.remove(0));
        assert_eq!(order(&semaphore, takes, 2), [Some(1), Some(0)]);
    }

    #[tokio::test]
    async fn dropping_a_served_wait_passes_its_permit_on() {
        for key in ["other", "same"] {
            let semaphore = PartitionedSemaphore::new(1);
            semaphore.take("holder", 1).await;
            let mut takes = waiting(&semaphore, &[("same", 1), (key, 1)]);
            semaphore.release(1);
            drop(takes.remove(0));
            assert!(poll(&mut takes[0]).is_ready());
            assert_eq!(semaphore.available(), 0);
        }
    }

    #[tokio::test]
    async fn dropping_a_completed_take_keeps_its_permits() {
        let semaphore = PartitionedSemaphore::new(1);
        semaphore.take("a", 1).await;
        let mut takes = waiting(&semaphore, &[("b", 1)]);
        semaphore.release(1);
        assert!(poll(&mut takes[0]).is_ready());
        drop(takes);
        assert_eq!(semaphore.available(), 0);
    }

    #[tokio::test]
    async fn zero_permits_never_wait_and_too_many_always_do() {
        let semaphore = PartitionedSemaphore::new(1);
        semaphore.take("a", 1).await;
        assert!(poll(&mut semaphore.take("a", 0)).is_ready());
        let mut takes = waiting(&semaphore, &[("a", 2)]);
        assert_eq!(semaphore.release(1), 1);
        assert!(poll(&mut takes[0]).is_pending());
        drop(takes);
        assert_eq!(semaphore.available(), 1);
        // A release past what was taken adds none.
        assert_eq!(semaphore.release(5), 1);
    }

    #[tokio::test]
    async fn with_permits_if_available_runs_only_when_they_are_free() {
        let semaphore = PartitionedSemaphore::new(1);
        let nested = semaphore.with_permits_if_available(1, async {
            assert_eq!(semaphore.available(), 0);
            semaphore.with_permits_if_available(1, async {}).await
        });
        assert_eq!(nested.await, Some(None));
        semaphore.take("a", 1).await;
        assert_eq!(
            semaphore.with_permits_if_available(0, async {}).await,
            Some(())
        );
    }

    /// Permits in use, until dropped.
    struct Running<'a>(&'a AtomicUsize, usize);

    impl Drop for Running<'_> {
        fn drop(&mut self) {
            self.0.fetch_sub(self.1, Ordering::SeqCst);
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn no_permit_is_lost_or_made_up_under_contention() {
        let semaphore = PartitionedSemaphore::new(3);
        let running = Arc::new(AtomicUsize::new(0));
        let tasks: Vec<_> = (0..2000_usize)
            .map(|n| {
                let (semaphore, running) = (semaphore.clone(), Arc::clone(&running));
                tokio::spawn(async move {
                    let permits = n % 3 + 1;
                    let work = semaphore.with_permits(n % 7, permits, async {
                        let before = running.fetch_add(permits, Ordering::SeqCst);
                        let _running = Running(&running, permits);
                        assert!(before + permits <= 3);
                        tokio::task::yield_now().await;
                    });
                    // Some give up, while they wait or while they run.
                    if n % 5 == 0 {
                        tokio::select! { biased; () = tokio::task::yield_now() => {}, () = work => {} }
                    } else {
                        work.await;
                    }
                })
            })
            .collect();
        for task in tasks {
            task.await.unwrap();
        }
        let state = semaphore.state();
        assert_eq!((state.available, state.places.len()), (3, 0));
        assert!(state.line.is_empty());
    }
}
