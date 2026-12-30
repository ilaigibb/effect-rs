// Users name this crate `rsfx` through the facade, and derive output does too.
extern crate rsfx_core as rsfx;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use rsfx::tracer::{self, Span};
use rsfx::{Cause, Defect, Exit, Fiber, Never, Reason, Scope, die, ensuring, uninterruptible};
use tokio::sync::{Notify, oneshot};

async fn never() -> Result<(), Never> {
    std::future::pending().await
}

#[tokio::test]
async fn interrupt_waits_for_the_ensuring_finalizer() {
    let (started_tx, started) = oneshot::channel();
    let release = Arc::new(Notify::new());
    let finalized = Arc::new(AtomicUsize::new(0));
    let fiber = Fiber::spawn({
        let (release, finalized) = (release.clone(), finalized.clone());
        ensuring(
            async move {
                started_tx.send(()).unwrap();
                never().await
            },
            async move {
                release.notified().await;
                finalized.fetch_add(1, Ordering::SeqCst);
            },
        )
    });
    let fiber_id = fiber.id();
    started.await.unwrap();

    let interrupt = tokio::spawn(fiber.interrupt());
    tokio::task::yield_now().await;
    assert!(
        !interrupt.is_finished(),
        "interrupt returned before cleanup finished"
    );
    assert_eq!(finalized.load(Ordering::SeqCst), 0);

    release.notify_one();
    let exit = interrupt.await.unwrap();
    assert_eq!(finalized.load(Ordering::SeqCst), 1);
    assert_eq!(
        exit,
        Exit::interrupt(None),
        "fiber {fiber_id} was interrupted from outside any fiber"
    );
}

#[tokio::test]
async fn interrupting_a_fiber_that_has_not_started_waits_for_its_finalizers() {
    let order = Arc::new(std::sync::Mutex::new(Vec::new()));
    let push = |entry: &'static str| {
        let order = order.clone();
        async move {
            tokio::task::yield_now().await;
            order.lock().unwrap().push(entry)
        }
    };
    let fiber = Fiber::spawn(ensuring(ensuring(never(), push("inner")), push("outer")));
    fiber.interrupt().await;
    assert_eq!(*order.lock().unwrap(), ["inner", "outer"]);
}

#[tokio::test]
async fn finalizers_run_last_first_and_once_on_success() {
    let order = Arc::new(std::sync::Mutex::new(Vec::new()));
    let push = |entry: &'static str| {
        let order = order.clone();
        async move { order.lock().unwrap().push(entry) }
    };
    let exit = Fiber::spawn(ensuring(
        ensuring(async { Ok::<_, Never>(7) }, push("inner")),
        push("outer"),
    ))
    .join()
    .await;
    assert_eq!(exit, Exit::succeed(7));
    assert_eq!(*order.lock().unwrap(), ["inner", "outer"]);
}

#[tokio::test]
async fn an_interrupt_inside_an_uninterruptible_region_lands_when_it_ends() {
    let (started_tx, started) = oneshot::channel();
    let release = Arc::new(Notify::new());
    let completed = Arc::new(AtomicUsize::new(0));
    let fiber = Fiber::spawn({
        let (release, completed) = (release.clone(), completed.clone());
        async move {
            uninterruptible(async {
                started_tx.send(()).unwrap();
                release.notified().await;
                completed.fetch_add(1, Ordering::SeqCst);
            })
            .await;
            Ok::<_, Never>("done")
        }
    });
    started.await.unwrap();
    let interrupt = tokio::spawn(fiber.interrupt());
    tokio::task::yield_now().await;
    assert!(!interrupt.is_finished());

    release.notify_one();
    // Effect reports the interrupt once the region ends, even with nothing left to run.
    assert_eq!(interrupt.await.unwrap(), Exit::interrupt(None));
    assert_eq!(completed.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn interrupting_from_a_fiber_names_it() {
    let target = Fiber::spawn(never());
    let target_handle = target.handle();
    let interrupter = Fiber::spawn(async move {
        target_handle.interrupt();
        Ok::<_, Never>(rsfx::fiber_id().unwrap())
    });
    let Exit::Success {
        value: interrupter_id,
    } = interrupter.join().await
    else {
        panic!()
    };
    assert_eq!(target.join().await, Exit::interrupt(Some(interrupter_id)));
}

#[tokio::test]
async fn panics_are_defects() {
    let crash = Fiber::spawn(async {
        if true {
            panic!("secret")
        }
        Ok::<(), Never>(())
    })
    .join()
    .await;
    assert_eq!(crash, Exit::die(Defect::error("Error", "secret")));

    let died = Fiber::spawn(async { die("boom") as Result<(), Never> })
        .join()
        .await;
    assert_eq!(died, Exit::die("boom"));
}

#[tokio::test]
async fn a_panicking_finalizer_is_a_defect() {
    let cleanup = || Defect::error("Error", "cleanup");
    // Inline, a panic replaces the result, as panics do in Rust.
    let exit = Fiber::spawn(ensuring(async { Err::<(), _>("failed") }, async {
        panic!("cleanup")
    }))
    .join()
    .await;
    assert_eq!(exit, Exit::die(cleanup()));

    // After an interrupt the fiber runs the finalizer and keeps both reasons, as Effect does.
    let (started_tx, started) = oneshot::channel();
    let fiber = Fiber::spawn(ensuring(
        async move {
            started_tx.send(()).unwrap();
            never().await
        },
        async { panic!("cleanup") },
    ));
    started.await.unwrap();
    let Exit::Failure { cause } = fiber.interrupt().await else {
        panic!()
    };
    assert_eq!(cause, Cause::interrupt(None).combine(Cause::die(cleanup())));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn interrupt_leaves_no_task_or_finalizer_behind() {
    let metrics = tokio::runtime::Handle::current().metrics();
    let baseline = metrics.num_alive_tasks();
    let finalized = Arc::new(AtomicUsize::new(0));
    let fibers: Vec<_> = (0..50)
        .map(|_| {
            let finalized = finalized.clone();
            Fiber::spawn(ensuring(never(), async move {
                tokio::task::yield_now().await;
                finalized.fetch_add(1, Ordering::SeqCst);
            }))
        })
        .collect();
    for fiber in fibers {
        let Exit::Failure { cause } = fiber.interrupt().await else {
            panic!()
        };
        assert!(cause.is_interrupted_only());
    }
    assert_eq!(finalized.load(Ordering::SeqCst), 50);
    // Tokio wakes a task's joiner before it releases the task, which another worker may still be
    // doing; a task left behind is never released.
    let released = tokio::time::timeout(Duration::from_secs(5), async {
        while metrics.num_alive_tasks() != baseline {
            tokio::task::yield_now().await;
        }
    });
    assert!(
        released.await.is_ok(),
        "{} tasks alive",
        metrics.num_alive_tasks()
    );
    // Nothing still holds the finalizer counter: every finalizer future was dropped.
    assert_eq!(Arc::strong_count(&finalized), 1);
}

#[tokio::test]
async fn ensuring_outside_a_fiber_still_finalizes_when_dropped() {
    let span = Span::root();
    let (done_tx, done) = oneshot::channel();
    let future = ensuring(never(), async move {
        done_tx.send(tracer::current_span()).unwrap()
    });
    let dropped = tokio::time::timeout(Duration::from_millis(1), future);
    tracer::with_span(span.clone(), dropped).await.unwrap_err();
    assert_eq!(done.await.unwrap(), Some(span));
}

#[test]
fn a_dropped_ensuring_drops_its_work_before_its_finalizer() {
    struct Leaves(&'static str, Arc<std::sync::Mutex<Vec<&'static str>>>);

    impl Drop for Leaves {
        fn drop(&mut self) {
            self.1.lock().unwrap().push(self.0);
        }
    }

    let order = Arc::new(std::sync::Mutex::new(Vec::new()));
    let work = Leaves("work", order.clone());
    let finalizer = Leaves("finalizer", order.clone());
    // No runtime here, so the finalizer is dropped too, on the spot.
    drop(ensuring(async move { drop(work) }, async move {
        drop(finalizer)
    }));
    assert_eq!(*order.lock().unwrap(), ["work", "finalizer"]);
}

#[tokio::test]
async fn scope_closes_last_first_and_only_once() {
    let order = Arc::new(std::sync::Mutex::new(Vec::new()));
    let scope = Scope::new();
    for entry in ["a", "b"] {
        let order = order.clone();
        scope.add_finalizer(async move { order.lock().unwrap().push(entry) });
    }
    scope.close().await;
    scope.close().await;
    assert_eq!(*order.lock().unwrap(), ["b", "a"]);
    assert!(scope.is_closed());
}

#[tokio::test]
async fn a_finalizer_added_to_a_closed_scope_runs_in_the_callers_span() {
    let span = Span::root();
    let scope = Scope::new();
    scope.close().await;
    let (done_tx, done) = oneshot::channel();
    tracer::with_span(span.clone(), async {
        scope.add_finalizer(async move { done_tx.send(tracer::current_span()).unwrap() })
    })
    .await;
    assert_eq!(done.await.unwrap(), Some(span));
}

#[test]
fn squash_prefers_failures_then_defects() {
    let cause = Cause::interrupt(None)
        .combine(Cause::die("d"))
        .combine(Cause::fail(1));
    assert_eq!(cause.clone().squash(), Reason::Fail { error: 1 });
    assert_eq!(
        Cause::<i32>::interrupt(Some(3))
            .combine(Cause::die("d"))
            .squash(),
        Reason::Die { defect: "d".into() }
    );
}

/// As Effect's `fork`, a fiber runs in the span of the code that started it.
#[tokio::test]
async fn a_fiber_runs_in_the_span_it_was_started_in() {
    let span = Span::root();
    let fiber = tracer::with_span(span.clone(), async {
        Fiber::<_, Never>::spawn(async { Ok(tracer::current_span()) })
    })
    .await;
    assert_eq!(fiber.join().await, Exit::succeed(Some(span)));
}

/// Effect runs an interrupted fiber's finalizers in the span its `ensuring` was in.
#[tokio::test]
async fn an_interrupted_finalizer_runs_in_the_span_it_was_registered_in() {
    let (outer, inner) = (Span::root(), Span::root());
    let (started_tx, started) = oneshot::channel();
    let (done_tx, done) = oneshot::channel();
    let body = tracer::with_span(
        inner.clone(),
        ensuring(
            async move {
                started_tx.send(()).unwrap();
                never().await
            },
            async move { done_tx.send(tracer::current_span()).unwrap() },
        ),
    );
    let fiber = tracer::with_span(outer, async { Fiber::spawn(body) }).await;
    started.await.unwrap();
    fiber.interrupt().await;
    assert_eq!(done.await.unwrap(), Some(inner));
}
