//! `effect/Deferred`: a result set once, for everyone who waits for it.

use std::future::Future;
use std::sync::Arc;

use tokio::sync::SetOnce;

use crate::cause::fail_cause;
use crate::fiber::on_exit;
use crate::{Cause, Defect, Exit, FiberId, Never};

/// Effect's `Deferred`: tokio's [`SetOnce`] holding an [`Exit`]. The first completion wins, and
/// every method that completes it answers whether it was the first. Clones share one result.
///
/// [`complete`](Self::complete) settles it however its work ends, also when the work panics or is
/// dropped once it started. A task aborted before it ran settles nothing.
///
/// For one sender and one receiver, use tokio's `oneshot`.
pub struct Deferred<A, E = Never>(Arc<SetOnce<Exit<A, E>>>);

impl<A, E> Clone for Deferred<A, E> {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

impl<A, E> Default for Deferred<A, E> {
    fn default() -> Self {
        Self(Arc::default())
    }
}

impl<A, E> Deferred<A, E> {
    /// `Deferred.make`.
    pub fn new() -> Self {
        Self::default()
    }

    /// `Deferred.isDone`.
    pub fn is_done(&self) -> bool {
        self.0.initialized()
    }

    /// `Deferred.done`: completes it with `exit`.
    pub fn done(&self, exit: Exit<A, E>) -> bool {
        self.0.set(exit).is_ok()
    }

    /// `Deferred.succeed`.
    pub fn succeed(&self, value: A) -> bool {
        self.done(Exit::succeed(value))
    }

    /// `Deferred.fail`.
    pub fn fail(&self, error: E) -> bool {
        self.done(Exit::fail(error))
    }

    /// `Deferred.failCause`.
    pub fn fail_cause(&self, cause: Cause<E>) -> bool {
        self.done(Exit::Failure { cause })
    }

    /// `Deferred.die`.
    pub fn die(&self, defect: impl Into<Defect>) -> bool {
        self.done(Exit::die(defect))
    }

    /// `Deferred.interrupt`: interrupts everyone who waits, in the name of the caller's fiber.
    pub fn interrupt(&self) -> bool {
        self.done(Exit::interrupt(crate::fiber_id()))
    }

    /// `Deferred.interruptWith`.
    pub fn interrupt_with(&self, fiber_id: FiberId) -> bool {
        self.done(Exit::interrupt(Some(fiber_id)))
    }
}

impl<A: Clone, E: Clone> Deferred<A, E> {
    /// `Deferred.poll`: the result, if there is one.
    pub fn poll(&self) -> Option<Exit<A, E>> {
        self.0.get().cloned()
    }

    /// `Effect.exit(Deferred.await(self))`: the result as it was set, waiting for it.
    pub async fn exit(&self) -> Exit<A, E> {
        self.0.wait().await.clone()
    }

    /// `Deferred.await`, whose name is a keyword here: the value or the error, waiting for one. A
    /// defect panics, and an interrupt interrupts the caller's fiber. Outside a fiber, where
    /// nothing can be interrupted, use [`exit`](Self::exit).
    pub async fn wait(&self) -> Result<A, E> {
        match self.exit().await {
            Exit::Success { value } => Ok(value),
            Exit::Failure { cause } => fail_cause(cause).await,
        }
    }
}

impl<A: Send + Sync + 'static, E: Send + Sync + 'static> Deferred<A, E> {
    /// `Deferred.complete`: runs `work` and completes with how it ended, unless already complete.
    /// A panic is a defect, and dropping this once polled is an interrupt.
    pub async fn complete(&self, work: impl Future<Output = Result<A, E>>) -> bool {
        !self.is_done() && self.done_with(work).await
    }

    /// `Deferred.into`: [`complete`](Self::complete), but `work` runs even when already complete.
    pub async fn done_with(&self, work: impl Future<Output = Result<A, E>>) -> bool {
        let deferred = self.clone();
        on_exit(work, move |exit| deferred.done(exit)).await
    }
}

#[cfg(test)]
mod tests {
    use std::pin::{Pin, pin};
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::task::{Context, Poll, Waker};
    use std::time::Duration;

    use super::*;
    use crate::Fiber;

    fn poll<F: Future>(future: Pin<&mut F>) -> Poll<F::Output> {
        future.poll(&mut Context::from_waker(Waker::noop()))
    }

    fn waiter(deferred: &Deferred<i32, &'static str>) -> Fiber<i32, &'static str> {
        let deferred = deferred.clone();
        Fiber::spawn(async move { deferred.wait().await })
    }

    fn interrupted<A, E>(exit: &Exit<A, E>) -> bool {
        matches!(exit, Exit::Failure { cause } if cause.is_interrupted_only())
    }

    #[tokio::test]
    async fn succeed_propagates_the_value() {
        let deferred = Deferred::<_>::new();
        assert!(!deferred.is_done());
        assert_eq!(deferred.poll(), None);
        assert!(deferred.succeed(1));
        assert!(!deferred.succeed(2));
        assert!(deferred.is_done());
        assert_eq!(deferred.wait().await, Ok(1));
        assert_eq!(deferred.poll(), Some(Exit::succeed(1)));
    }

    #[tokio::test]
    async fn complete_runs_its_work_once() {
        let deferred = Deferred::<_>::new();
        let mut runs = 0;
        for first in [true, false] {
            let work = async {
                runs += 1;
                Ok(runs)
            };
            assert_eq!(deferred.complete(work).await, first);
        }
        assert_eq!(runs, 1);
        assert_eq!(deferred.wait().await, Ok(1));
        assert_eq!(deferred.wait().await, Ok(1));
    }

    #[tokio::test]
    async fn done_with_runs_its_work_even_when_complete() {
        let deferred = Deferred::<_>::new();
        deferred.succeed(1);
        let mut ran = false;
        let work = async {
            ran = true;
            Ok(2)
        };
        assert!(!deferred.done_with(work).await);
        assert!(ran);
        assert_eq!(deferred.wait().await, Ok(1));
    }

    #[tokio::test]
    async fn fail_propagates_the_failure() {
        let deferred = Deferred::<i32, _>::new();
        assert!(deferred.fail("boom"));
        assert!(!deferred.succeed(1));
        assert_eq!(deferred.wait().await, Err("boom"));
        assert_eq!(deferred.poll(), Some(Exit::fail("boom")));

        let deferred = Deferred::<i32, _>::new();
        assert!(deferred.complete(async { Err("boom") }).await);
        assert!(!deferred.complete(async { Err("boom2") }).await);
        assert_eq!(deferred.wait().await, Err("boom"));
    }

    #[tokio::test]
    async fn a_panic_in_complete_is_every_waiters_defect() {
        let deferred = Deferred::<i32, &str>::new();
        let waiting = waiter(&deferred);
        assert!(deferred.complete(async { panic!("boom") }).await);
        let defect = Exit::die(Defect::error("Error", "boom"));
        assert_eq!(deferred.poll(), Some(defect.clone()));
        assert_eq!(waiting.join().await, defect);
    }

    #[tokio::test]
    async fn an_interrupt_interrupts_every_waiter() {
        let deferred = Deferred::new();
        let waiters = [waiter(&deferred), waiter(&deferred)];
        tokio::task::yield_now().await;
        assert!(deferred.interrupt_with(7));
        assert!(!deferred.interrupt());
        assert_eq!(deferred.exit().await, Exit::interrupt(Some(7)));
        for waiter in waiters {
            assert_eq!(waiter.join().await, Exit::interrupt(Some(7)));
        }
    }

    #[tokio::test]
    async fn dropping_a_wait_leaves_the_others() {
        let deferred = Deferred::<_>::new();
        let mut live = pin!(deferred.wait());
        {
            let mut dropped = pin!(deferred.wait());
            assert!(poll(dropped.as_mut()).is_pending());
            assert!(poll(live.as_mut()).is_pending());
        }
        {
            let mut dropped_once_done = pin!(deferred.wait());
            assert!(poll(dropped_once_done.as_mut()).is_pending());
            assert!(deferred.succeed(42));
        }
        assert_eq!(live.await, Ok(42));
    }

    #[test]
    fn dropping_complete_interrupts_whoever_waits() {
        let deferred = Deferred::<i32>::new();
        drop(deferred.complete(std::future::pending()));
        assert!(!deferred.is_done(), "it never ran");
        {
            let mut completing = pin!(deferred.complete(std::future::pending()));
            assert!(poll(completing.as_mut()).is_pending());
        }
        assert_eq!(deferred.poll(), Some(Exit::interrupt(None)));
    }

    #[tokio::test]
    async fn interrupting_complete_names_the_interruptor_after_the_works_cleanup() {
        let deferred = Deferred::<i32>::new();
        let done_in_cleanup = Arc::new(Mutex::new(None));
        let completing = Fiber::<bool, Never>::spawn({
            let (deferred, seen) = (deferred.clone(), Arc::clone(&done_in_cleanup));
            async move {
                let cleanup = {
                    let deferred = deferred.clone();
                    async move { *seen.lock().unwrap() = Some(deferred.is_done()) }
                };
                let work = crate::ensuring(std::future::pending(), cleanup);
                Ok(deferred.complete(work).await)
            }
        });
        tokio::task::yield_now().await;
        completing.handle().interrupt_as(Some(7));
        assert!(interrupted(&completing.join().await));
        assert_eq!(*done_in_cleanup.lock().unwrap(), Some(false));
        assert_eq!(deferred.poll(), Some(Exit::interrupt(Some(7))));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn one_completion_wins_and_every_waiter_sees_it() {
        let test = async {
            for _ in 0..2_000 {
                let deferred = Deferred::<i32>::new();
                let won = Arc::new(AtomicBool::new(false));
                let waiters: Vec<_> = (0..3)
                    .map(|_| {
                        let deferred = deferred.clone();
                        tokio::spawn(async move { deferred.wait().await })
                    })
                    .collect();
                let setters: Vec<_> = (0..3)
                    .map(|value| {
                        let (deferred, won) = (deferred.clone(), Arc::clone(&won));
                        tokio::spawn(async move {
                            if deferred.succeed(value) {
                                assert!(!won.swap(true, Ordering::SeqCst));
                            }
                        })
                    })
                    .collect();
                for setter in setters {
                    setter.await.unwrap();
                }
                let value = deferred.wait().await;
                for waiter in waiters {
                    assert_eq!(waiter.await.unwrap(), value);
                }
            }
        };
        tokio::time::timeout(Duration::from_secs(60), test)
            .await
            .expect("a wakeup was lost");
    }
}
