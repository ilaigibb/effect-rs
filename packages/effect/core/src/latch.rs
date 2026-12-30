//! `effect/Latch`: a gate that tasks wait at until it opens.

use std::future::Future;
use std::mem;

use tokio::sync::watch;

/// Effect's `Latch`. [`open`](Self::open) lets everyone through until [`close`](Self::close), and
/// [`release`](Self::release) lets through only who waits now. A wait that was let through stays
/// so, even if the latch closes before its task runs. Clones share one latch.
#[derive(Clone)]
pub struct Latch(watch::Sender<State>);

struct State {
    open: bool,
    /// How many times the waiting tasks were let through.
    releases: u64,
}

impl Latch {
    /// `Latch.make`.
    pub fn new(open: bool) -> Self {
        Self(watch::Sender::new(State { open, releases: 0 }))
    }

    /// `Latch.open`: answers whether this call opened it.
    pub fn open(&self) -> bool {
        self.0.send_if_modified(|state| {
            let opens = !mem::replace(&mut state.open, true);
            state.releases += u64::from(opens);
            opens
        })
    }

    /// `Latch.release`: lets the tasks waiting now through and stays closed. Answers `false` when
    /// the latch is open.
    pub fn release(&self) -> bool {
        self.0.send_if_modified(|state| {
            state.releases += u64::from(!state.open);
            !state.open
        })
    }

    /// `Latch.close`: answers whether this call closed it.
    pub fn close(&self) -> bool {
        let mut closed = false;
        self.0.send_if_modified(|state| {
            closed = mem::replace(&mut state.open, false);
            // Nobody waits for a latch to close.
            false
        });
        closed
    }

    /// `Latch.isOpen`.
    pub fn is_open(&self) -> bool {
        self.0.borrow().open
    }

    /// `Latch.await`, whose name is a keyword here: returns once the latch is open, or was opened
    /// or released since this first ran.
    pub async fn wait(&self) {
        let mut state = self.0.subscribe();
        // tokio may answer `Pending` before it looks, and the latch may close until it does.
        let (was_open, since) = {
            let state = state.borrow();
            (state.open, state.releases)
        };
        let _ = state
            .wait_for(|state| was_open || state.open || state.releases != since)
            .await;
    }

    /// `Latch.whenOpen`: [`wait`](Self::wait), then `work`.
    pub async fn when_open<F: Future>(&self, work: F) -> F::Output {
        self.wait().await;
        work.await
    }
}

#[cfg(test)]
mod tests {
    use std::pin::pin;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::task::{Context, Poll, Waker};
    use std::time::Duration;

    use super::*;

    fn poll<F: Future>(future: std::pin::Pin<&mut F>) -> Poll<F::Output> {
        future.poll(&mut Context::from_waker(Waker::noop()))
    }

    #[test]
    fn release_wakes_current_waiters_and_keeps_the_latch_closed() {
        let latch = Latch::new(false);
        let mut waiter = pin!(latch.wait());
        assert!(poll(waiter.as_mut()).is_pending());
        assert!(latch.release());
        assert!(poll(waiter).is_ready());
        assert!(!latch.is_open());
        assert!(poll(pin!(latch.wait())).is_pending());
    }

    #[test]
    fn open_and_close_answer_whether_they_changed_the_latch() {
        let latch = Latch::new(false);
        assert!(!latch.close());
        assert!(latch.open());
        assert!(latch.is_open());
        assert!(!latch.open());
        assert!(!latch.release());
        assert!(poll(pin!(latch.wait())).is_ready());
        assert!(latch.close());
        assert!(!latch.is_open());
        assert!(Latch::new(true).is_open());
    }

    #[test]
    fn open_then_close_does_not_resume_waiters_registered_after_close() {
        let latch = Latch::new(false);
        let mut before = pin!(latch.wait());
        assert!(poll(before.as_mut()).is_pending());
        latch.open();
        latch.close();
        let mut after = pin!(latch.wait());
        assert!(poll(after.as_mut()).is_pending());
        assert!(poll(before).is_ready());
        assert!(poll(after).is_pending());
    }

    #[tokio::test]
    async fn a_wait_that_first_ran_on_an_open_latch_ends_once_it_closed() {
        let latch = Latch::new(true);
        while tokio::task::coop::has_budget_remaining() {
            assert!(poll(pin!(latch.wait())).is_ready());
        }
        let mut wait = pin!(latch.wait());
        assert!(poll(wait.as_mut()).is_pending());
        latch.close();
        tokio::time::timeout(Duration::from_secs(5), wait)
            .await
            .expect("the latch was open");
    }

    #[test]
    fn a_second_release_covers_the_waiters_since_the_first() {
        let latch = Latch::new(false);
        let mut first = pin!(latch.wait());
        assert!(poll(first.as_mut()).is_pending());
        latch.release();
        let mut second = pin!(latch.wait());
        assert!(poll(second.as_mut()).is_pending());
        latch.release();
        assert!(poll(first).is_ready());
        assert!(poll(second).is_ready());
    }

    #[test]
    fn a_dropped_wait_leaves_nothing_behind() {
        let latch = Latch::new(false);
        {
            let mut waiting = pin!(latch.wait());
            assert!(poll(waiting.as_mut()).is_pending());
            assert_eq!(latch.0.receiver_count(), 1);
        }
        assert_eq!(latch.0.receiver_count(), 0);
        {
            let mut released = pin!(latch.wait());
            assert!(poll(released.as_mut()).is_pending());
            latch.release();
        }
        assert_eq!(latch.0.receiver_count(), 0);
        assert!(poll(pin!(latch.wait())).is_pending());
    }

    #[tokio::test]
    async fn when_open_runs_its_work_only_once_open() {
        let latch = Latch::new(false);
        let mut ran = false;
        {
            let mut work = pin!(latch.when_open(async { ran = true }));
            assert!(poll(work.as_mut()).is_pending());
        }
        assert!(!ran);
        let waiting = tokio::spawn({
            let latch = latch.clone();
            async move { latch.when_open(async { 7 }).await }
        });
        tokio::task::yield_now().await;
        latch.open();
        assert_eq!(waiting.await.unwrap(), 7);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn no_waiter_misses_an_open_that_closes_at_once() {
        let test = async {
            for _ in 0..2_000 {
                let latch = Latch::new(false);
                let waiting = Arc::new(AtomicUsize::new(0));
                let waiters: Vec<_> = (0..3)
                    .map(|_| {
                        let (latch, waiting) = (latch.clone(), Arc::clone(&waiting));
                        tokio::spawn(async move {
                            let mut wait = pin!(latch.wait());
                            let first =
                                std::future::poll_fn(|cx| Poll::Ready(wait.as_mut().poll(cx)))
                                    .await;
                            waiting.fetch_add(1, Ordering::SeqCst);
                            if first.is_pending() {
                                wait.await;
                            }
                        })
                    })
                    .collect();
                while waiting.load(Ordering::SeqCst) < 3 {
                    tokio::task::yield_now().await;
                }
                latch.open();
                latch.close();
                for waiter in waiters {
                    waiter.await.unwrap();
                }
            }
        };
        tokio::time::timeout(Duration::from_secs(60), test)
            .await
            .expect("a wakeup was lost");
    }
}
