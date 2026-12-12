//! `effect/reactivity/Reactivity`: writes invalidate keys, and the queries that watch those keys
//! run again.

use std::cell::RefCell;
use std::collections::HashMap;
use std::fmt::{self, Display};
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard};
use std::task::{Context, Poll, Waker};

use futures_core::Stream;

/// Connects writes to the reads that depend on them, as Effect's `Reactivity`. A write
/// [`invalidate`]s keys; a [`stream`] on any of those keys runs its query again and yields the
/// new result. It caches nothing itself.
///
/// ```ignore
/// let reactivity = Reactivity::new();
/// let settings = reactivity.stream(["settings"], move || load(sql.clone()));
/// reactivity.mutation(["settings"], save(&sql, next)).await?;
/// ```
///
/// Keys are strings, as Effect's `["settings"]`; numbers become their text, as in Effect. Effect's
/// record form `{ users: [1] }` is the keys `["users", "users:1"]`. Clones share one registry.
/// It lives in one process: a TypeScript screen watches a key through a stream RPC that serves
/// [`stream`], never by invalidating across the wire.
///
/// [`invalidate`]: Reactivity::invalidate
/// [`stream`]: Reactivity::stream
#[derive(Clone, Default)]
pub struct Reactivity {
    handlers: Arc<Mutex<HashMap<String, Vec<Arc<Signal>>>>>,
}

tokio::task_local! {
    /// The keys a transaction invalidated, held back until it commits.
    static DEFERRED: Deferred;
}

struct Deferred {
    reactivity: usize,
    keys: RefCell<Vec<String>>,
}

impl Reactivity {
    pub fn new() -> Self {
        Self::default()
    }

    fn id(&self) -> usize {
        Arc::as_ptr(&self.handlers) as usize
    }

    /// Runs every query on any of `keys` again. Inside [`SqlClient::with_transaction`] on a client
    /// with this `Reactivity`, it waits for the commit and is dropped on rollback, as in Effect.
    ///
    /// [`SqlClient::with_transaction`]: crate::sql::SqlClient::with_transaction
    pub fn invalidate(&self, keys: impl IntoIterator<Item: Display>) {
        let keys: Vec<String> = keys.into_iter().map(|key| key.to_string()).collect();
        if DEFERRED.try_with(|deferred| deferred.reactivity == self.id()) == Ok(true) {
            DEFERRED.with(|deferred| deferred.keys.borrow_mut().extend(keys));
            return;
        }
        let signals: Vec<Arc<Signal>> = {
            let handlers = lock(&self.handlers);
            keys.iter()
                .filter_map(|key| handlers.get(key))
                .flatten()
                .cloned()
                .collect()
        };
        for signal in signals {
            signal.invalidate();
        }
    }

    /// Runs `effect`, then invalidates `keys` if it succeeded, as Effect's `mutation`.
    pub async fn mutation<A, E>(
        &self,
        keys: impl IntoIterator<Item: Display>,
        effect: impl Future<Output = Result<A, E>>,
    ) -> Result<A, E> {
        let value = effect.await?;
        self.invalidate(keys);
        Ok(value)
    }

    /// Runs `query` now and again after each invalidation of any of `keys`, streaming every result,
    /// as Effect's `stream`. Invalidations while a run is going, or before the next result is
    /// pulled, become one more run, so a slow reader skips stale results but always gets the
    /// last. An `Err` ends the stream. Dropping the stream unregisters it.
    pub fn stream<F, Fut, A, E>(
        &self,
        keys: impl IntoIterator<Item: Display>,
        query: F,
    ) -> Reactive<F, Fut>
    where
        F: FnMut() -> Fut,
        Fut: Future<Output = Result<A, E>>,
    {
        let signal = Arc::new(Signal {
            state: Mutex::new(SignalState {
                dirty: true,
                waker: None,
            }),
        });
        let keys: Vec<String> = keys.into_iter().map(|key| key.to_string()).collect();
        {
            let mut handlers = lock(&self.handlers);
            for key in &keys {
                handlers
                    .entry(key.clone())
                    .or_default()
                    .push(Arc::clone(&signal));
            }
        }
        Reactive {
            query,
            running: None,
            ended: false,
            registration: Registration {
                reactivity: self.clone(),
                keys,
                signal,
            },
        }
    }

    /// Runs `body` with this `Reactivity`'s invalidations held back, and answers them with its
    /// output, for a transaction to run once it has committed.
    #[cfg_attr(not(feature = "sql"), allow(dead_code))]
    pub(crate) async fn defer<F: Future>(&self, body: F) -> (F::Output, Vec<String>) {
        let deferred = Deferred {
            reactivity: self.id(),
            keys: RefCell::default(),
        };
        let mut body = std::pin::pin!(DEFERRED.scope(deferred, body));
        let output = (&mut body).await;
        let keys = body
            .as_mut()
            .take_value()
            .map(|deferred| deferred.keys.into_inner())
            .unwrap_or_default();
        (output, keys)
    }
}

impl<F, Fut> fmt::Debug for Reactive<F, Fut> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Reactive")
            .field("keys", &self.registration.keys)
            .finish_non_exhaustive()
    }
}

impl fmt::Debug for Reactivity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Reactivity")
            .field("keys", &lock(&self.handlers).len())
            .finish()
    }
}

/// Wakes one stream when any of its keys is invalidated.
struct Signal {
    state: Mutex<SignalState>,
}

struct SignalState {
    /// Invalidated since the last run started.
    dirty: bool,
    waker: Option<Waker>,
}

impl Signal {
    fn invalidate(&self) {
        let waker = {
            let mut state = lock(&self.state);
            state.dirty = true;
            state.waker.take()
        };
        if let Some(waker) = waker {
            waker.wake();
        }
    }
}

/// Removes a stream's signal from its keys when the stream is dropped.
struct Registration {
    reactivity: Reactivity,
    keys: Vec<String>,
    signal: Arc<Signal>,
}

impl Drop for Registration {
    fn drop(&mut self) {
        let mut handlers = lock(&self.reactivity.handlers);
        for key in &self.keys {
            if let Some(signals) = handlers.get_mut(key) {
                signals.retain(|signal| !Arc::ptr_eq(signal, &self.signal));
                if signals.is_empty() {
                    handlers.remove(key);
                }
            }
        }
    }
}

pin_project_lite::pin_project! {
    /// [`Reactivity::stream`].
    pub struct Reactive<F, Fut> {
        query: F,
        #[pin]
        running: Option<Fut>,
        ended: bool,
        registration: Registration,
    }
}

impl<F, Fut, A, E> Stream for Reactive<F, Fut>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<A, E>>,
{
    type Item = Result<A, E>;

    fn poll_next(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let mut this = self.project();
        if *this.ended {
            return Poll::Ready(None);
        }
        if this.running.is_none() {
            {
                let mut state = lock(&this.registration.signal.state);
                if !state.dirty {
                    match &mut state.waker {
                        Some(waker) => waker.clone_from(context.waker()),
                        None => state.waker = Some(context.waker().clone()),
                    }
                    return Poll::Pending;
                }
                // Cleared before the run starts, so a write during the run runs it again.
                state.dirty = false;
            }
            this.running.set(Some((this.query)()));
        }
        let running = this
            .running
            .as_mut()
            .as_pin_mut()
            .expect("a run was started");
        let Poll::Ready(output) = running.poll(context) else {
            return Poll::Pending;
        };
        this.running.set(None);
        *this.ended = output.is_err();
        Poll::Ready(Some(output))
    }
}

// A panicking query leaves the registry as it was; Effect has no poisoning either.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poison| poison.into_inner())
}

#[cfg(test)]
mod tests {
    use std::future::{poll_fn, ready};
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    fn poll_now<S: Stream + Unpin>(stream: &mut S) -> Poll<Option<S::Item>> {
        Pin::new(stream).poll_next(&mut Context::from_waker(Waker::noop()))
    }

    async fn next<S: Stream + Unpin>(stream: &mut S) -> Option<S::Item> {
        poll_fn(|context| Pin::new(&mut *stream).poll_next(context)).await
    }

    /// A query that answers how many times it has run.
    fn counter() -> (
        Arc<AtomicUsize>,
        impl FnMut() -> std::future::Ready<Result<usize, ()>>,
    ) {
        let runs = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&runs);
        (runs, move || {
            ready(Ok(counted.fetch_add(1, Ordering::SeqCst) + 1))
        })
    }

    #[tokio::test]
    async fn the_result_now_then_one_per_invalidation() {
        let reactivity = Reactivity::new();
        let (_, query) = counter();
        let mut stream = std::pin::pin!(reactivity.stream(["todos"], query));
        assert_eq!(next(&mut stream).await, Some(Ok(1)));
        assert!(poll_now(&mut stream).is_pending());
        reactivity.invalidate(["todos"]);
        assert_eq!(next(&mut stream).await, Some(Ok(2)));
    }

    #[tokio::test]
    async fn other_keys_do_not_run_it_again() {
        let reactivity = Reactivity::new();
        let (runs, query) = counter();
        let mut stream = std::pin::pin!(reactivity.stream(["todos", "todos:1"], query));
        assert_eq!(next(&mut stream).await, Some(Ok(1)));
        reactivity.invalidate(["settings", "todos:2"]);
        assert!(poll_now(&mut stream).is_pending());
        assert_eq!(runs.load(Ordering::SeqCst), 1);
        reactivity.invalidate(["todos:1"]);
        assert_eq!(next(&mut stream).await, Some(Ok(2)));
    }

    #[tokio::test]
    async fn invalidations_before_the_next_pull_are_one_run() {
        let reactivity = Reactivity::new();
        let (runs, query) = counter();
        let mut stream = std::pin::pin!(reactivity.stream(["todos"], query));
        assert_eq!(next(&mut stream).await, Some(Ok(1)));
        for _ in 0..100 {
            reactivity.invalidate(["todos"]);
        }
        assert_eq!(next(&mut stream).await, Some(Ok(2)));
        assert!(poll_now(&mut stream).is_pending());
        assert_eq!(runs.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn an_invalidation_during_a_run_runs_it_again() {
        let reactivity = Reactivity::new();
        let during = reactivity.clone();
        let mut runs = 0;
        let mut stream = std::pin::pin!(reactivity.stream(["todos"], move || {
            runs += 1;
            let during = during.clone();
            async move {
                // The write lands after the query started reading.
                if runs == 1 {
                    during.invalidate(["todos"]);
                }
                Ok::<_, ()>(runs)
            }
        }));
        assert_eq!(next(&mut stream).await, Some(Ok(1)));
        assert_eq!(next(&mut stream).await, Some(Ok(2)));
        assert!(poll_now(&mut stream).is_pending());
    }

    #[tokio::test]
    async fn a_failure_ends_the_stream() {
        let reactivity = Reactivity::new();
        let mut stream =
            std::pin::pin!(reactivity.stream(["todos"], || ready(Err::<(), _>("gone"))));
        assert_eq!(next(&mut stream).await, Some(Err("gone")));
        reactivity.invalidate(["todos"]);
        assert_eq!(next(&mut stream).await, None);
    }

    #[tokio::test]
    async fn a_mutation_invalidates_only_when_it_succeeds() {
        let reactivity = Reactivity::new();
        let (_, query) = counter();
        let mut stream = std::pin::pin!(reactivity.stream(["todos"], query));
        assert_eq!(next(&mut stream).await, Some(Ok(1)));
        let failed = reactivity
            .mutation(["todos"], ready(Err::<(), _>(())))
            .await;
        assert_eq!(failed, Err(()));
        assert!(poll_now(&mut stream).is_pending());
        reactivity
            .mutation(["todos"], ready(Ok::<_, ()>(())))
            .await
            .unwrap();
        assert_eq!(next(&mut stream).await, Some(Ok(2)));
    }

    #[tokio::test]
    async fn deferred_keys_wait_for_the_caller() {
        let reactivity = Reactivity::new();
        let other = Reactivity::new();
        let (_, query) = counter();
        let mut stream = std::pin::pin!(reactivity.stream(["todos"], query));
        let mut other_stream = std::pin::pin!(other.stream(["todos"], counter().1));
        assert_eq!(next(&mut stream).await, Some(Ok(1)));
        assert_eq!(next(&mut other_stream).await, Some(Ok(1)));
        let ((), keys) = reactivity
            .defer(async {
                reactivity.invalidate(["todos"]);
                other.invalidate(["todos"]);
            })
            .await;
        assert!(poll_now(&mut stream).is_pending());
        // Only the deferring `Reactivity` holds its keys back.
        assert_eq!(next(&mut other_stream).await, Some(Ok(2)));
        reactivity.invalidate(keys);
        assert_eq!(next(&mut stream).await, Some(Ok(2)));
    }

    #[test]
    fn a_dropped_stream_unregisters() {
        let reactivity = Reactivity::new();
        let kept = reactivity.stream(["todos"], counter().1);
        drop(reactivity.stream(["todos", "settings"], counter().1));
        assert_eq!(lock(&reactivity.handlers).len(), 1);
        drop(kept);
        assert!(lock(&reactivity.handlers).is_empty());
    }
}
