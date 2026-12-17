//! `effect/reactivity/Reactivity`: writes invalidate keys, and the queries that watch those keys
//! run again.

use std::cell::RefCell;
use std::collections::HashMap;
use std::fmt::{self, Display};
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard};
use std::task::{Context, Poll, ready};

use futures_core::Stream;
use tokio::sync::{Notify, mpsc};

use crate::{Exit, Fiber, InterruptHandle, Never, Reason};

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

    /// Runs `query` and again after each invalidation of any of `keys`, streaming every result,
    /// as Effect's `stream`. Nothing runs until the stream is first read. Each run goes in the
    /// stream's own fiber, never in the reader's poll, so a reader that stops pulling cannot leave
    /// a query half done. Invalidations during a run become one more run after it. Results queue
    /// until read. An `Err` ends the stream, and a query that dies makes the reader die with its
    /// defect. Dropping the stream unregisters it and interrupts a run that is going.
    pub fn stream<F, Fut, A, E>(
        &self,
        keys: impl IntoIterator<Item: Display>,
        mut query: F,
    ) -> Reactive<A, E>
    where
        F: FnMut() -> Fut + Send + 'static,
        Fut: Future<Output = Result<A, E>> + Send + 'static,
        A: Send + 'static,
        E: Send + 'static,
    {
        let reactivity = self.clone();
        let keys: Vec<String> = keys.into_iter().map(|key| key.to_string()).collect();
        let start = move || {
            let signal = Arc::new(Signal::default());
            {
                let mut handlers = lock(&reactivity.handlers);
                for key in &keys {
                    handlers
                        .entry(key.clone())
                        .or_default()
                        .push(Arc::clone(&signal));
                }
            }
            let (results, received) = mpsc::unbounded_channel();
            let invalidated = Arc::clone(&signal);
            let fiber = Fiber::<(), Never>::spawn(async move {
                loop {
                    let output = query().await;
                    let failed = output.is_err();
                    if results.send(output).is_err() || failed {
                        return Ok(());
                    }
                    // One permit, however many invalidations came: they become one run.
                    invalidated.notify.notified().await;
                }
            });
            Running {
                results: received,
                run: fiber.handle(),
                exit: Box::pin(fiber.join()),
                _registration: Registration {
                    reactivity,
                    keys,
                    signal,
                },
            }
        };
        Reactive {
            state: State::Idle(Box::new(start)),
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

impl<A, E> fmt::Debug for Reactive<A, E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let state = match &self.state {
            State::Idle(_) => "idle",
            State::Running(_) => "running",
            State::Done => "done",
        };
        f.debug_struct("Reactive")
            .field("state", &state)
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

/// Starts one stream's next run when any of its keys is invalidated.
#[derive(Default)]
struct Signal {
    notify: Notify,
}

impl Signal {
    fn invalidate(&self) {
        self.notify.notify_one();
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

/// [`Reactivity::stream`].
pub struct Reactive<A, E> {
    state: State<A, E>,
}

enum State<A, E> {
    /// Not read yet: the first read registers the keys and starts the first run.
    Idle(Box<dyn FnOnce() -> Running<A, E> + Send>),
    Running(Running<A, E>),
    Done,
}

struct Running<A, E> {
    results: mpsc::UnboundedReceiver<Result<A, E>>,
    run: InterruptHandle,
    exit: Pin<Box<dyn Future<Output = Exit<(), Never>> + Send>>,
    _registration: Registration,
}

impl<A, E> Stream for Reactive<A, E> {
    type Item = Result<A, E>;

    fn poll_next(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        if matches!(this.state, State::Idle(_))
            && let State::Idle(start) = std::mem::replace(&mut this.state, State::Done)
        {
            this.state = State::Running(start());
        }
        let State::Running(running) = &mut this.state else {
            return Poll::Ready(None);
        };
        if let Some(result) = ready!(running.results.poll_recv(context)) {
            return Poll::Ready(Some(result));
        }
        // The runs ended: on an `Err`, or with the fiber's defect, which Effect's queue fails with.
        let exit = ready!(running.exit.as_mut().poll(context));
        this.state = State::Done;
        if let Exit::Failure { cause } = exit
            && let Reason::Die { defect } = cause.squash()
        {
            crate::die(defect)
        }
        Poll::Ready(None)
    }
}

impl<A, E> Drop for Running<A, E> {
    fn drop(&mut self) {
        self.run.interrupt();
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
    use std::task::Waker;
    use std::time::Duration;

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
    async fn invalidations_during_a_run_are_one_more_run() {
        let reactivity = Reactivity::new();
        let (runs, query) = counter();
        let mut stream = std::pin::pin!(reactivity.stream(["todos"], query));
        assert_eq!(next(&mut stream).await, Some(Ok(1)));
        // The first starts a run; the rest land before it ends, as in Effect's `pending`.
        for _ in 0..100 {
            reactivity.invalidate(["todos"]);
        }
        assert_eq!(next(&mut stream).await, Some(Ok(2)));
        assert_eq!(next(&mut stream).await, Some(Ok(3)));
        tokio::task::yield_now().await;
        assert!(poll_now(&mut stream).is_pending());
        assert_eq!(runs.load(Ordering::SeqCst), 3);
    }

    #[tokio::test]
    async fn a_run_finishes_while_the_reader_waits() {
        // One permit, as a database with one connection.
        let connection = Arc::new(tokio::sync::Semaphore::new(1));
        let held = Arc::clone(&connection);
        let reactivity = Reactivity::new();
        let mut stream = std::pin::pin!(reactivity.stream(["todos"], move || {
            let held = Arc::clone(&held);
            async move {
                let _permit = held.acquire().await.unwrap();
                tokio::task::yield_now().await;
                Ok::<_, ()>(())
            }
        }));
        assert_eq!(next(&mut stream).await, Some(Ok(())));
        reactivity.invalidate(["todos"]);
        // The reader pulls once, then waits on something else, as a server waits for an Ack.
        assert!(poll_now(&mut stream).is_pending());
        let acquired = tokio::time::timeout(Duration::from_secs(5), connection.acquire()).await;
        assert!(acquired.is_ok(), "the run kept the connection");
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

    #[tokio::test]
    async fn a_dropped_stream_unregisters() {
        let reactivity = Reactivity::new();
        let mut kept = reactivity.stream(["todos"], counter().1);
        let mut dropped = reactivity.stream(["todos", "settings"], counter().1);
        let _ = poll_now(&mut kept);
        let _ = poll_now(&mut dropped);
        drop(dropped);
        assert_eq!(lock(&reactivity.handlers).len(), 1);
        drop(kept);
        assert!(lock(&reactivity.handlers).is_empty());
    }

    // No runtime: making a stream starts nothing, as Effect's stream starts when it is run.
    #[test]
    fn nothing_runs_until_the_stream_is_read() {
        let reactivity = Reactivity::new();
        let (runs, query) = counter();
        let stream = reactivity.stream(["todos"], query);
        reactivity.invalidate(["todos"]);
        assert!(lock(&reactivity.handlers).is_empty());
        drop(stream);
        assert_eq!(runs.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn a_query_that_dies_makes_the_reader_die() {
        let reactivity = Reactivity::new();
        let mut stream = reactivity.stream(["todos"], || async {
            panic!("boom");
            #[allow(unreachable_code)] // -- gives the query its result type
            Ok::<(), ()>(())
        });
        let exit = Fiber::<_, Never>::spawn(async move { Ok(next(&mut stream).await) })
            .join()
            .await;
        assert_eq!(exit, Exit::die(crate::Defect::error("Error", "boom")));
    }
}
