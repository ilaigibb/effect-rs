//! `effect`'s FiberMap, FiberSet and FiberHandle tests, and what only Rust has: drops, threads and
//! runtimes that shut down.

// Users name this crate `rsfx` through the facade, and derive output does too.
extern crate rsfx_core as rsfx;

use std::future::{Future, pending};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, mpsc};
use std::time::Duration;

use rsfx::fiber_map::Options;
use rsfx::{
    Defect, Exit, Fiber, FiberHandle, FiberMap, FiberSet, Never, Scope, ensuring, uninterruptible,
};
use tokio::sync::{Barrier, Notify, oneshot};
use tokio::time::{sleep, timeout};

const ONLY_IF_MISSING: Options = Options {
    only_if_missing: true,
    propagate_interruption: false,
};
const PROPAGATE: Options = Options {
    only_if_missing: false,
    propagate_interruption: true,
};

async fn never<E>() -> Result<(), E> {
    pending().await
}

/// Fails the test instead of hanging it.
async fn soon<F: Future>(future: F) -> F::Output {
    timeout(Duration::from_secs(10), future)
        .await
        .expect("still waiting")
}

fn interrupted<A, E>(exit: &Exit<A, E>) -> bool {
    matches!(exit, Exit::Failure { cause } if cause.is_interrupted_only())
}

#[derive(Clone, Default)]
struct Counter(Arc<AtomicUsize>);

impl Counter {
    fn get(&self) -> usize {
        self.0.load(Ordering::SeqCst)
    }

    /// A job that never ends and counts its cleanup, which takes a few turns.
    fn job<E: Send + 'static>(&self) -> impl Future<Output = Result<(), E>> + Send + 'static {
        let count = self.0.clone();
        ensuring(never(), async move {
            for _ in 0..3 {
                tokio::task::yield_now().await;
            }
            count.fetch_add(1, Ordering::SeqCst);
        })
    }
}

/// Counts when dropped, so a test sees a future go away.
struct CountDrop(Arc<AtomicUsize>);

impl Drop for CountDrop {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

#[tokio::test]
async fn closing_the_scope_waits_for_every_cleanup() {
    let cleaned = Counter::default();
    let scope = Scope::new();
    let map = FiberMap::<usize>::make(&scope);
    let set = FiberSet::<Never>::make(&scope);
    let handle = FiberHandle::<Never>::make(&scope);
    for key in 0..10 {
        map.run(key, cleaned.job());
        set.run(cleaned.job());
    }
    handle.run(cleaned.job());
    assert_eq!((map.size(), set.size()), (10, 10));

    soon(scope.close()).await;
    assert_eq!(cleaned.get(), 21);
    assert_eq!((map.size(), set.size()), (0, 0));
    assert!(handle.get().is_none());
}

#[tokio::test]
async fn closing_waits_for_a_replaced_fiber() {
    let events = Arc::new(Mutex::new(Vec::new()));
    let release = Arc::new(Notify::new());
    let (started_tx, started) = oneshot::channel();
    let scope = Scope::new();
    scope.add_finalizer({
        let events = events.clone();
        async move { events.lock().unwrap().push("resource released") }
    });
    let map = FiberMap::<&str>::make(&scope);
    let previous = map.run(
        "key",
        ensuring(
            async move {
                started_tx.send(()).unwrap();
                never().await
            },
            {
                let (events, release) = (events.clone(), release.clone());
                async move {
                    release.notified().await;
                    events.lock().unwrap().push("cleanup done");
                }
            },
        ),
    );
    started.await.unwrap();
    map.run("key", never());

    let closing = tokio::spawn(async move { scope.close().await });
    tokio::task::yield_now().await;
    assert!(!closing.is_finished());
    release.notify_one();
    soon(closing).await.unwrap();
    assert!(interrupted(&previous.join().await));
    assert_eq!(
        *events.lock().unwrap(),
        ["cleanup done", "resource released"]
    );
}

#[tokio::test]
async fn a_fiber_started_by_a_finalizer_belongs_to_the_map() {
    let scope = Scope::new();
    let map = FiberMap::<&str>::make(&scope);
    let (second_tx, second) = oneshot::channel();
    let cleanup = {
        let map = map.clone();
        async move {
            let _ = second_tx.send(map.run("key", never()));
        }
    };
    let first = map.run("key", ensuring(never(), cleanup));
    let replacement = map.run("key", never());
    assert!(interrupted(&soon(first.join()).await));
    // The finalizer's fiber replaced the replacement.
    assert!(interrupted(&soon(replacement.join()).await));
    let second = second.await.unwrap();
    assert_eq!(map.get(&"key").unwrap().id(), second.id());

    soon(scope.close()).await;
    assert!(interrupted(&soon(second.join()).await));
}

#[tokio::test]
async fn a_late_finish_keeps_the_replacement() {
    let map = FiberMap::<&str>::new();
    let release = Arc::new(Notify::new());
    let (started_tx, started) = oneshot::channel();
    let previous = map.run("key", {
        let release = release.clone();
        uninterruptible(async move {
            started_tx.send(()).unwrap();
            release.notified().await;
            Ok(())
        })
    });
    started.await.unwrap();
    // As Effect's "clear does not remove a newer fiber installed while interrupting".
    let clearing = tokio::spawn({
        let map = map.clone();
        async move { map.clear().await }
    });
    tokio::task::yield_now().await;
    let next = map.run("key", never());
    release.notify_one();
    soon(clearing).await.unwrap();
    assert!(interrupted(&previous.join().await));
    assert_eq!(map.get(&"key").unwrap().id(), next.id());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_fiber_is_gone_once_its_join_resolves() {
    let map = FiberMap::<usize>::new();
    for key in 0..200 {
        let fiber = map.run(key, async move { Ok(key) });
        assert_eq!(soon(fiber.join()).await, Exit::succeed(key));
        assert!(!map.has(&key));
    }
    for key in 0..200 {
        map.run(key, async { Ok(()) });
    }
    soon(map.await_empty()).await;
    assert_eq!(map.size(), 0);
}

#[tokio::test]
async fn remove_waits_for_the_cleanup_of_its_key_only() {
    let cleaned = Counter::default();
    let map = FiberMap::<&str>::new();
    // Dropping the returned fiber detaches it.
    drop(map.run("a", cleaned.job()));
    map.run("b", cleaned.job());
    // The first is interrupted before it starts, the second while it runs.
    soon(map.remove(&"a")).await;
    assert_eq!(cleaned.get(), 1);
    assert!(!map.has(&"a") && map.has(&"b"));
    soon(map.remove(&"missing")).await;
    soon(map.remove(&"b")).await;
    assert_eq!(cleaned.get(), 2);
}

#[tokio::test]
async fn a_fiber_can_remove_itself() {
    let map = FiberMap::<&str>::new();
    let reached = Arc::new(AtomicUsize::new(0));
    let fiber = map.run("key", {
        let (map, reached) = (map.clone(), reached.clone());
        async move {
            map.remove(&"key").await;
            reached.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    });
    assert!(interrupted(&soon(fiber.join()).await));
    assert_eq!(reached.load(Ordering::SeqCst), 0);
    assert_eq!(map.size(), 0);
}

#[tokio::test]
async fn only_if_missing_keeps_the_fiber_that_runs() {
    let map = FiberMap::<&str>::new();
    let handle = FiberHandle::<Never>::new();
    let first = map.run("key", never());
    let kept = handle.run(never());

    let polled = Arc::new(AtomicUsize::new(0));
    let job = || {
        let polled = polled.clone();
        async move {
            polled.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    };
    let skipped = map.run_with("key", job(), ONLY_IF_MISSING);
    assert!(interrupted(&soon(skipped.join()).await));
    let skipped = handle.run_with(job(), ONLY_IF_MISSING);
    assert!(interrupted(&soon(skipped.join()).await));
    let (cleaned_tx, cleaned) = oneshot::channel();
    let running = Fiber::spawn(ensuring(never(), async { cleaned_tx.send(()).unwrap() }));
    map.set_with("key", running, ONLY_IF_MISSING);
    soon(cleaned).await.unwrap();

    assert_eq!(polled.load(Ordering::SeqCst), 0);
    assert_eq!(map.get(&"key").unwrap().id(), first.id());
    assert_eq!(handle.get().unwrap().id(), kept.id());
    let other = map.run_with("other", job(), ONLY_IF_MISSING);
    assert_eq!(soon(other.join()).await, Exit::succeed(()));
}

#[tokio::test]
async fn a_refused_run_leaves_the_running_jobs_resource_alone() {
    let cleaned = Counter::default();
    let map = FiberMap::<&str>::new();
    let set = FiberSet::<Never>::new();
    let handle = FiberHandle::<Never>::new();
    map.run("key", never());
    handle.run(never());
    soon(set.close()).await;
    let mut refused = vec![
        map.run_with("key", cleaned.job(), ONLY_IF_MISSING),
        handle.run_with(cleaned.job(), ONLY_IF_MISSING),
        set.run(cleaned.job()),
    ];
    soon(map.close()).await;
    refused.push(map.run("key", cleaned.job()));
    for fiber in refused {
        assert!(interrupted(&soon(fiber.join()).await));
    }
    assert_eq!(cleaned.get(), 0);
}

#[test]
fn a_fiber_under_two_keys_leaves_both() {
    let build = || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
    };
    // The task that frees "b" runs only when `watchers` does, so after the fiber has left "a".
    let (fibers, watchers) = (build(), build());
    let map = FiberMap::<&str>::new();
    let fiber = fibers.block_on(async { map.run("a", never()) });
    {
        let _guard = watchers.enter();
        map.set("b", fiber);
    }
    let mut removing = std::pin::pin!(map.remove(&"b"));
    fibers.block_on(async {
        while map.has(&"a") {
            assert!(timeout(Duration::ZERO, &mut removing).await.is_err());
        }
        let removed = timeout(Duration::ZERO, &mut removing).await;
        assert!(removed.is_err(), "removed, but \"b\" is still there");
    });
    watchers.block_on(soon(removing));
    assert_eq!(map.size(), 0);
    fibers.block_on(async {
        let next = map.run_with("b", async { Ok(7) }, ONLY_IF_MISSING);
        assert_eq!(soon(next.join()).await, Exit::succeed(7));
    });
}

#[tokio::test]
async fn setting_the_same_fiber_again_changes_nothing() {
    let map = FiberMap::<&str>::new();
    let set = FiberSet::<Never>::new();
    let fiber = map.run("key", never());
    let id = fiber.id();
    map.set("key", fiber);
    set.add(set.run(never()));
    tokio::task::yield_now().await;
    assert_eq!(map.get(&"key").unwrap().id(), id);
    assert_eq!(set.size(), 1);
}

#[tokio::test]
async fn a_set_fiber_is_owned_like_one_the_map_ran() {
    let cleaned = Counter::default();
    let map = FiberMap::<&str, &str>::new();
    map.set("job", Fiber::spawn(cleaned.job()));
    map.set("job", Fiber::spawn(cleaned.job()));
    soon(map.remove(&"job")).await;
    soon(map.close()).await;
    assert_eq!(cleaned.get(), 2);

    let set = FiberSet::<&str>::new();
    set.add(Fiber::spawn(async { Err::<(), _>("fail") }));
    assert_eq!(soon(set.join()).await, Exit::fail("fail"));
    assert_eq!(set.size(), 0);
}

#[tokio::test]
async fn a_closed_map_takes_no_fiber() {
    let map = FiberMap::<&str>::new();
    soon(map.close()).await;
    let ran = map.run("key", async { Ok(()) });
    assert!(interrupted(&soon(ran.join()).await));
    let cleaned = Counter::default();
    let (done_tx, done) = oneshot::channel();
    map.set(
        "key",
        Fiber::spawn(ensuring(cleaned.job(), async move {
            done_tx.send(()).unwrap();
        })),
    );
    soon(done).await.unwrap();
    assert_eq!(map.size(), 0);
    assert_eq!(soon(map.join()).await, Exit::succeed(()));
}

#[tokio::test]
async fn join_reports_the_first_failure_and_leaves_the_rest_running() {
    let map = FiberMap::<&str, &str>::new();
    let release = Arc::new(Notify::new());
    let sibling = map.run("a", {
        let release = release.clone();
        async move {
            release.notified().await;
            Ok("done")
        }
    });
    let first = map.run("b", async { Err::<(), _>("fail") });
    soon(first.join()).await;
    let second = map.run("c", async { Err::<(), _>("ignored") });
    soon(second.join()).await;
    assert_eq!(soon(map.join()).await, Exit::fail("fail"));

    release.notify_one();
    assert_eq!(soon(sibling.join()).await, Exit::succeed("done"));
    let next = map.run("d", async { Ok(1) });
    assert_eq!(soon(next.join()).await, Exit::succeed(1));
}

#[tokio::test]
async fn join_reports_a_panic_and_succeeds_once_closed() {
    let handle = FiberHandle::<Never>::new();
    handle.run::<(), _>(async { panic!("boom") });
    assert_eq!(
        soon(handle.join()).await,
        Exit::die(Defect::error("Error", "boom"))
    );

    let set = FiberSet::<Never>::new();
    set.run(never());
    let joining = tokio::spawn({
        let set = set.clone();
        async move { set.join().await }
    });
    tokio::task::yield_now().await;
    assert!(!joining.is_finished());
    soon(set.close()).await;
    assert_eq!(soon(joining).await.unwrap(), Exit::succeed(()));
}

#[tokio::test]
async fn only_someone_elses_interrupt_propagates() {
    let map = FiberMap::<&str>::new();
    // By default no interrupt fails `join`.
    soon(map.run("a", never()).interrupt()).await;
    // The map's own interrupts never do: a replacement, `remove` and `clear`.
    let replaced = map.run_with("a", never(), PROPAGATE);
    map.run_with("a", never(), PROPAGATE);
    soon(replaced.join()).await;
    soon(map.remove(&"a")).await;
    map.run_with("a", never(), PROPAGATE);
    soon(map.clear()).await;
    let mut joining = std::pin::pin!(map.join());
    let pending =
        std::future::poll_fn(|cx| std::task::Poll::Ready(joining.as_mut().poll(cx).is_pending()));
    assert!(pending.await);

    let outside = map.run_with("a", never(), PROPAGATE);
    soon(outside.interrupt()).await;
    assert_eq!(soon(joining).await, Exit::interrupt(None));
}

#[tokio::test(start_paused = true)]
async fn await_empty_waits_for_the_last_fiber() {
    let map = FiberMap::<u64>::new();
    let set = FiberSet::<Never>::new();
    let handle = FiberHandle::<Never>::new();
    for key in 1..=4 {
        map.run(key, async move {
            sleep(Duration::from_millis(key * 250)).await;
            Ok(())
        });
    }
    set.run(async {
        sleep(Duration::from_millis(1000)).await;
        Ok(())
    });
    handle.run(async {
        sleep(Duration::from_millis(1000)).await;
        Ok(())
    });
    let empty = async { tokio::join!(map.await_empty(), set.await_empty(), handle.await_empty()) };
    let start = tokio::time::Instant::now();
    empty.await;
    assert_eq!(start.elapsed().as_millis(), 1000);
    map.await_empty().await;
}

#[tokio::test]
async fn dropping_the_last_clone_interrupts_every_fiber() {
    let cleaned = Counter::default();
    let map = FiberMap::<usize>::new();
    let fibers: Vec<_> = (0..3).map(|key| map.run(key, cleaned.job())).collect();
    let clone = map.clone();
    drop(map);
    tokio::task::yield_now().await;
    assert_eq!(clone.size(), 3);
    drop(clone);
    for fiber in fibers {
        assert!(interrupted(&soon(fiber.join()).await));
    }
    assert_eq!(cleaned.get(), 3);
}

#[tokio::test]
async fn a_scope_keeps_its_map_until_it_closes() {
    let cleaned = Counter::default();
    let scope = Scope::new();
    let fiber = FiberMap::<&str>::make(&scope).run("key", cleaned.job());
    let mut ended = std::pin::pin!(fiber.join());
    assert!(
        timeout(Duration::from_millis(1), &mut ended).await.is_err(),
        "the fiber ended with the map's last handle"
    );
    soon(scope.close()).await;
    assert_eq!(cleaned.get(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_runs_of_one_key_leave_one_running() {
    for options in [Options::default(), ONLY_IF_MISSING] {
        let map = FiberMap::<&str>::new();
        let barrier = Arc::new(Barrier::new(8));
        let callers: Vec<_> = (0..8)
            .map(|_| {
                let (map, barrier) = (map.clone(), barrier.clone());
                tokio::spawn(async move {
                    barrier.wait().await;
                    map.run_with("key", never(), options)
                })
            })
            .collect();
        let mut fibers = Vec::new();
        for caller in callers {
            fibers.push(caller.await.unwrap());
        }
        let current = map.get(&"key").unwrap().id();
        let position = fibers.iter().position(|fiber| fiber.id() == current);
        let survivor = fibers.swap_remove(position.unwrap());
        for fiber in fibers {
            assert!(interrupted(&soon(fiber.join()).await));
        }
        assert_eq!(map.get(&"key").unwrap().id(), survivor.id());
        soon(map.close()).await;
        assert!(interrupted(&soon(survivor.join()).await));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nothing_outlives_a_close_that_races_with_runs() {
    for _ in 0..50 {
        let map = FiberMap::<usize>::new();
        let made = Arc::new(AtomicUsize::new(0));
        let dropped = Arc::new(AtomicUsize::new(0));
        let callers: Vec<_> = (0..4)
            .map(|caller| {
                let (map, made, dropped) = (map.clone(), made.clone(), dropped.clone());
                tokio::spawn(async move {
                    let mut fibers = Vec::new();
                    for key in 0..10 {
                        made.fetch_add(1, Ordering::SeqCst);
                        let held = CountDrop(dropped.clone());
                        fibers.push(map.run(caller * 10 + key, async move {
                            let _held = held;
                            never().await
                        }));
                    }
                    fibers
                })
            })
            .collect();
        soon(map.close()).await;
        for caller in callers {
            for fiber in caller.await.unwrap() {
                assert!(interrupted(&soon(fiber.join()).await));
            }
        }
        assert_eq!(made.load(Ordering::SeqCst), dropped.load(Ordering::SeqCst));
    }
}

/// A runtime that shuts down drops its tasks unfinished, and a waiter elsewhere must not hang.
#[tokio::test]
async fn a_runtime_shutting_down_releases_waiters() {
    let map = FiberMap::<&str>::new();
    let other = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .build()
        .unwrap();
    let started = Arc::new(Barrier::new(3));
    let stuck = || {
        let started = started.clone();
        uninterruptible(async move {
            started.wait().await;
            never().await
        })
    };
    {
        let _guard = other.enter();
        map.run("ran", stuck());
        map.set("set", Fiber::spawn(stuck()));
    }
    soon(started.wait()).await;
    let mut removing = std::pin::pin!(map.remove(&"ran"));
    assert!(
        timeout(Duration::from_millis(1), &mut removing)
            .await
            .is_err()
    );
    other.shutdown_background();
    soon(removing).await;
    soon(map.await_empty()).await;
    soon(map.close()).await;
    assert_eq!(soon(map.join()).await, Exit::succeed(()));
}

#[test]
fn running_outside_a_runtime_leaves_the_map_as_it_was() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let map = FiberMap::<&str>::new();
    let fiber = runtime.block_on(async { map.run("key", never()) });
    let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| map.run("key", never())));
    assert!(ran.is_err());
    assert_eq!(map.get(&"key").unwrap().id(), fiber.id());
}

/// Runs `test` on a thread of its own, since a deadlock would also hang a runtime's timeout.
fn without_deadlock(test: impl FnOnce() + Send + 'static) {
    let (done_tx, done) = mpsc::channel();
    let thread = std::thread::spawn(move || {
        test();
        let _ = done_tx.send(());
    });
    if let Err(mpsc::RecvTimeoutError::Timeout) = done.recv_timeout(Duration::from_secs(10)) {
        panic!("deadlocked");
    }
    thread.join().unwrap();
}

/// Uses the map as it drops.
struct Guard(FiberMap<&'static str>);

impl Drop for Guard {
    fn drop(&mut self) {
        self.0.size();
    }
}

#[test]
fn a_finalizer_dropped_with_its_runtime_may_use_the_map() {
    without_deadlock(|| {
        let build = || {
            tokio::runtime::Builder::new_current_thread()
                .build()
                .unwrap()
        };
        let (fibers, watchers) = (build(), build());
        let map = FiberMap::<&str>::new();
        let guard = Guard(map.clone());
        let (cleaning_tx, cleaning) = oneshot::channel();
        // Its inner cleanup never ends, so the outer one still waits in the fiber with the guard.
        let fiber = fibers.block_on(async {
            Fiber::spawn(ensuring(
                ensuring(never(), async move {
                    cleaning_tx.send(()).unwrap();
                    pending().await
                }),
                async move { drop(guard) },
            ))
        });
        fiber.handle().interrupt();
        fibers.block_on(cleaning).unwrap();
        watchers.block_on(async {
            map.set("key", fiber);
            tokio::task::yield_now().await;
        });
        // Leaves the map holding the last reference to the fiber.
        drop(fibers);
        drop(watchers);
        assert_eq!(map.size(), 0);
    });
}

/// A key that uses its map as it drops.
#[derive(Clone)]
struct Key(Arc<OnceLock<FiberMap<Key>>>);

impl PartialEq for Key {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl Eq for Key {}

impl std::hash::Hash for Key {
    fn hash<H: std::hash::Hasher>(&self, _: &mut H) {}
}

impl Drop for Key {
    fn drop(&mut self) {
        if let Some(map) = self.0.get() {
            map.size();
        }
    }
}

#[test]
fn a_dropped_key_may_use_the_map() {
    without_deadlock(|| {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        runtime.block_on(async {
            let map = FiberMap::<Key>::new();
            let key = Key(Arc::default());
            assert!(key.0.set(map.clone()).is_ok());
            map.run(key.clone(), never());
            map.run(key.clone(), never());
            map.remove(&key).await;
            map.run(key.clone(), never());
            map.close().await;
        });
    });
}
