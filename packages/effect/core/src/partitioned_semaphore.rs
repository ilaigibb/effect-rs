//! `effect/PartitionedSemaphore`: permits shared fairly between keys.

use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::hash::Hash;
use std::ops::Bound::{Excluded, Unbounded};
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard};
use std::task::{Context, Poll, Waker};

/// Permits that keys share, as Effect's `PartitionedSemaphore`. While requests wait, each key gets
/// a turn, so a key with a long queue cannot starve the others. Within a key, the first to ask is
/// first.
///
/// A waiting request keeps the permits it was given until it has all of them, so a large one is
/// never overtaken for good. Dropping a wait, or [`with_permits`](Self::with_permits), gives back
/// what it holds.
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
    /// The keys that wait, by when they began to.
    partitions: BTreeMap<u64, Partition<K>>,
    keys: HashMap<K, u64>,
    /// The partition whose turn was last.
    last_turn: u64,
    /// The request that has some of its permits, which is served before the next turn.
    partial: Option<Position>,
    next_id: u64,
}

struct Partition<K> {
    key: K,
    waiters: BTreeMap<u64, Waiter>,
}

struct Waiter {
    /// The permits it still needs, never zero.
    missing: usize,
    waker: Waker,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Position {
    partition: u64,
    waiter: u64,
}

impl<K: Eq + Hash + Clone> State<K> {
    fn next_id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    fn waiter(&mut self, at: Position) -> Option<&mut Waiter> {
        let partition = self.partitions.get_mut(&at.partition)?;
        partition.waiters.get_mut(&at.waiter)
    }

    fn enqueue(&mut self, key: K, waiter: Waiter) -> Position {
        let id = self.next_id();
        let partition = match self.keys.get(&key) {
            Some(partition) => *partition,
            None => {
                self.keys.insert(key.clone(), id);
                let waiters = BTreeMap::new();
                self.partitions.insert(id, Partition { key, waiters });
                id
            }
        };
        let waiters = self.partitions.get_mut(&partition).map(|p| &mut p.waiters);
        waiters.expect("a key's partition").insert(id, waiter);
        Position {
            partition,
            waiter: id,
        }
    }

    fn remove(&mut self, at: Position) -> Option<Waiter> {
        let partition = self.partitions.get_mut(&at.partition)?;
        let waiter = partition.waiters.remove(&at.waiter)?;
        if partition.waiters.is_empty()
            && let Some(partition) = self.partitions.remove(&at.partition)
        {
            self.keys.remove(&partition.key);
        }
        if self.partial == Some(at) {
            self.partial = None;
        }
        Some(waiter)
    }

    /// The request to serve: the one already begun, or the first of the next partition.
    fn next_turn(&mut self) -> Option<Position> {
        if self.partial.is_some() {
            return self.partial;
        }
        let after = (Excluded(self.last_turn), Unbounded);
        let (id, partition) = self
            .partitions
            .range(after)
            .next()
            .or_else(|| self.partitions.first_key_value())?;
        self.last_turn = *id;
        Some(Position {
            partition: *id,
            waiter: *partition.waiters.first_key_value()?.0,
        })
    }

    /// Hands `permits` to those who wait, and keeps the rest free. Answers whom to wake.
    fn release(&mut self, mut permits: usize, capacity: usize) -> Vec<Waker> {
        let mut woken = Vec::new();
        while permits > 0
            && let Some(at) = self.next_turn()
            && let Some(waiter) = self.waiter(at)
        {
            let granted = waiter.missing.min(permits);
            waiter.missing -= granted;
            permits -= granted;
            if waiter.missing > 0 {
                self.partial = Some(at);
            } else if let Some(waiter) = self.remove(at) {
                woken.push(waiter.waker);
            }
        }
        self.available = self.available.saturating_add(permits).min(capacity);
        woken
    }
}

impl<K: Eq + Hash + Clone> PartitionedSemaphore<K> {
    /// `PartitionedSemaphore.make({ permits })`.
    pub fn new(permits: usize) -> Self {
        Self {
            capacity: permits,
            state: Arc::new(Mutex::new(State {
                available: permits,
                partitions: BTreeMap::new(),
                keys: HashMap::new(),
                last_turn: 0,
                partial: None,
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
            permits,
            state: TakeState::Asking(key),
        }
    }

    /// `PartitionedSemaphore.release`: gives back `permits`, and answers how many are free.
    pub fn release(&self, permits: usize) -> usize {
        let mut state = self.state();
        let woken = state.release(permits, self.capacity);
        let available = state.available;
        // A waker may run code that asks this semaphore again.
        drop(state);
        woken.into_iter().for_each(Waker::wake);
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
    permits: usize,
    state: TakeState<K>,
}

enum TakeState<K> {
    Asking(K),
    Waiting(Position),
    Done,
}

// Nothing in it is ever pinned.
impl<K: Eq + Hash + Clone> Unpin for TakePartitioned<'_, K> {}

impl<K: Eq + Hash + Clone> Future for TakePartitioned<'_, K> {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        let (semaphore, permits) = (self.semaphore, self.permits);
        match std::mem::replace(&mut self.state, TakeState::Done) {
            TakeState::Asking(key) if permits > semaphore.capacity => {
                self.state = TakeState::Asking(key);
                Poll::Pending
            }
            TakeState::Asking(key) => {
                let mut state = semaphore.state();
                let taken = state.available.min(permits);
                state.available -= taken;
                if taken == permits {
                    return Poll::Ready(());
                }
                let waiter = Waiter {
                    missing: permits - taken,
                    waker: cx.waker().clone(),
                };
                let at = state.enqueue(key, waiter);
                drop(state);
                self.state = TakeState::Waiting(at);
                Poll::Pending
            }
            TakeState::Waiting(at) => {
                // A request leaves the queue once it has every permit.
                if let Some(waiter) = semaphore.state().waiter(at) {
                    waiter.waker.clone_from(cx.waker());
                    self.state = TakeState::Waiting(at);
                    return Poll::Pending;
                }
                Poll::Ready(())
            }
            TakeState::Done => panic!("`take` polled after it completed"),
        }
    }
}

impl<K: Eq + Hash + Clone> Drop for TakePartitioned<'_, K> {
    fn drop(&mut self) {
        if let TakeState::Waiting(at) = self.state {
            let missing = self.semaphore.state().remove(at).map(|w| w.missing);
            self.semaphore.release(self.permits - missing.unwrap_or(0));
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
        // `b` and `c` go before the second turn of `a`.
        assert_eq!(order(&semaphore, takes, 3), [Some(1), Some(2), Some(0)]);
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
        assert_eq!((state.available, state.keys.len()), (3, 0));
        assert!(state.partitions.is_empty() && state.partial.is_none());
    }
}
