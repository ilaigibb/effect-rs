//! `effect/Semaphore`: permits that bound how much runs at once.

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard};
use std::task::{Context, Poll, Waker};

use crate::Scope;

/// Permits taken and given back, as Effect's `Semaphore`. A queued request waits for the first
/// release that leaves room for it; a smaller one behind it may go first meanwhile. Dropping a
/// wait leaves the queue, and dropping [`with_permits`](Self::with_permits) gives its permits
/// back, so neither leaks one.
#[derive(Clone)]
pub struct Semaphore(Arc<Mutex<State>>);

struct State {
    permits: usize,
    // Signed: a release past what was taken, or a smaller `resize`, is allowed, as in Effect.
    taken: isize,
    waiters: Vec<Waiter>,
    next_id: u64,
}

struct Waiter {
    id: u64,
    permits: usize,
    waker: Waker,
}

impl State {
    fn free(&self) -> isize {
        self.permits as isize - self.taken
    }

    /// The first queued request the free permits cover.
    fn first_available(&self) -> Option<u64> {
        let free = self.free();
        self.waiters
            .iter()
            .find(|waiter| waiter.permits as isize <= free)
            .map(|waiter| waiter.id)
    }

    /// Wakes every queued request the free permits cover, as one release in Effect does.
    fn release(&mut self, n: isize) -> usize {
        self.taken -= n;
        let mut remaining = self.free();
        for waiter in &self.waiters {
            if waiter.permits as isize <= remaining {
                remaining -= waiter.permits as isize;
                waiter.waker.wake_by_ref();
            }
        }
        self.free().max(0) as usize
    }
}

impl Semaphore {
    /// `Semaphore.make`.
    pub fn new(permits: usize) -> Self {
        Self(Arc::new(Mutex::new(State {
            permits,
            taken: 0,
            waiters: Vec::new(),
            next_id: 0,
        })))
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(|poison| poison.into_inner())
    }

    /// `Semaphore.take`: waits for `permits`, then answers how many it took.
    pub fn take(&self, permits: usize) -> Take<'_> {
        Take {
            semaphore: self,
            permits,
            queued: None,
        }
    }

    /// `Semaphore.takeScoped`: takes `permits` until `scope` closes.
    pub async fn take_scoped(&self, permits: usize, scope: &Scope) {
        self.take(permits).await;
        let semaphore = self.clone();
        scope.add_finalizer(async move {
            semaphore.release(permits);
        });
    }

    /// `Semaphore.takeIfAvailable`: takes `permits` only if they are free now.
    pub fn take_if_available(&self, permits: usize) -> bool {
        let mut state = self.state();
        if state.free() < permits as isize {
            return false;
        }
        state.taken += permits as isize;
        true
    }

    /// `Semaphore.release`: gives back `permits`, and answers how many are free.
    pub fn release(&self, permits: usize) -> usize {
        self.state().release(permits as isize)
    }

    /// `Semaphore.releaseAll`: gives back every taken permit, and answers how many are free.
    pub fn release_all(&self) -> usize {
        let mut state = self.state();
        let taken = state.taken;
        state.release(taken)
    }

    /// `Semaphore.resize`: changes the total. Permits already taken stay taken.
    pub fn resize(&self, permits: usize) {
        let mut state = self.state();
        state.permits = permits;
        if state.free() >= 0 {
            state.release(0);
        }
    }

    /// `Semaphore.withPermits`: runs `work` holding `permits`, given back however it ends.
    pub async fn with_permits<F: Future>(&self, permits: usize, work: F) -> F::Output {
        self.take(permits).await;
        let _held = Held(self, permits);
        work.await
    }

    /// `Semaphore.withPermit`.
    pub async fn with_permit<F: Future>(&self, work: F) -> F::Output {
        self.with_permits(1, work).await
    }

    /// `Semaphore.withPermitsIfAvailable`: runs `work` only if `permits` are free now.
    pub async fn with_permits_if_available<F: Future>(
        &self,
        permits: usize,
        work: F,
    ) -> Option<F::Output> {
        if !self.take_if_available(permits) {
            return None;
        }
        let _held = Held(self, permits);
        Some(work.await)
    }
}

struct Held<'a>(&'a Semaphore, usize);

impl Drop for Held<'_> {
    fn drop(&mut self) {
        self.0.release(self.1);
    }
}

/// The future of [`Semaphore::take`].
pub struct Take<'a> {
    semaphore: &'a Semaphore,
    permits: usize,
    queued: Option<u64>,
}

impl Future for Take<'_> {
    type Output = usize;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<usize> {
        let permits = self.permits;
        let mut state = self.semaphore.state();
        let ready = match self.queued {
            None => state.free() >= permits as isize && state.first_available().is_none(),
            Some(id) => state.first_available() == Some(id),
        };
        if ready {
            state.taken += permits as isize;
            if let Some(id) = self.queued.take() {
                state.waiters.retain(|waiter| waiter.id != id);
                state.release(0);
            }
            return Poll::Ready(permits);
        }
        match self.queued {
            Some(id) => {
                if let Some(waiter) = state.waiters.iter_mut().find(|waiter| waiter.id == id) {
                    waiter.waker.clone_from(cx.waker());
                }
            }
            None => {
                let id = state.next_id;
                state.next_id += 1;
                state.waiters.push(Waiter {
                    id,
                    permits,
                    waker: cx.waker().clone(),
                });
                drop(state);
                self.queued = Some(id);
            }
        }
        Poll::Pending
    }
}

impl Drop for Take<'_> {
    fn drop(&mut self) {
        if let Some(id) = self.queued {
            let mut state = self.semaphore.state();
            state.waiters.retain(|waiter| waiter.id != id);
            state.release(0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    async fn settle() {
        for _ in 0..10 {
            tokio::task::yield_now().await;
        }
    }

    #[tokio::test(start_paused = true)]
    async fn take_admits_requests_in_fifo_order_when_a_holder_immediately_reacquires() {
        let semaphore = Semaphore::new(1);
        let asked = Arc::new(Mutex::new(0));
        let admitted = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&admitted);
        let using = move |semaphore: Semaphore| {
            let (asked, admitted) = (Arc::clone(&asked), Arc::clone(&admitted));
            async move {
                let ticket = {
                    let mut asked = asked.lock().unwrap();
                    *asked += 1;
                    *asked - 1
                };
                semaphore
                    .with_permit(async {
                        admitted.lock().unwrap().push(ticket);
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    })
                    .await;
            }
        };
        let chained = tokio::spawn({
            let use_it = using.clone();
            let semaphore = semaphore.clone();
            async move {
                for _ in 0..3 {
                    use_it(semaphore.clone()).await;
                }
            }
        });
        let others: Vec<_> = (1..=3)
            .map(|at| {
                let work = using(semaphore.clone());
                tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_millis(at)).await;
                    work.await;
                })
            })
            .collect();
        chained.await.unwrap();
        for other in others {
            other.await.unwrap();
        }
        assert_eq!(*seen.lock().unwrap(), [0, 1, 2, 3, 4, 5]);
    }

    #[tokio::test]
    async fn admits_queued_requests_covered_by_a_release() {
        let semaphore = Semaphore::new(2);
        semaphore.take(2).await;
        let waiters: Vec<_> = (0..2)
            .map(|_| {
                let semaphore = semaphore.clone();
                tokio::spawn(async move { semaphore.take(1).await })
            })
            .collect();
        settle().await;
        assert_eq!(semaphore.release(2), 2);
        for waiter in waiters {
            assert_eq!(waiter.await.unwrap(), 1);
        }
        assert!(!semaphore.take_if_available(1));
    }

    #[tokio::test]
    async fn a_smaller_request_overtakes_a_larger_one_that_does_not_fit() {
        let semaphore = Semaphore::new(2);
        semaphore.take(1).await;
        let large = tokio::spawn({
            let semaphore = semaphore.clone();
            async move { semaphore.take(2).await }
        });
        settle().await;
        assert_eq!(semaphore.take(1).await, 1);
        assert!(!large.is_finished());
        semaphore.release(2);
        assert_eq!(large.await.unwrap(), 2);
    }

    #[tokio::test]
    async fn a_zero_permit_request_queues_behind_an_eligible_one() {
        let semaphore = Semaphore::new(1);
        semaphore.take(1).await;
        let mut positive = Box::pin(semaphore.take(1));
        assert!(futures_poll(&mut positive).is_pending());
        semaphore.release(1);
        let mut zero = Box::pin(semaphore.take(0));
        assert!(futures_poll(&mut zero).is_pending());
        assert_eq!(positive.await, 1);
        assert_eq!(zero.await, 0);
        semaphore.release(1);
        assert!(semaphore.take_if_available(1));
        assert!(!semaphore.take_if_available(1));
    }

    fn futures_poll<F: Future + Unpin>(future: &mut F) -> Poll<F::Output> {
        Pin::new(future).poll(&mut Context::from_waker(Waker::noop()))
    }

    #[tokio::test]
    async fn take_interruption_does_not_leak_permits() {
        let semaphore = Semaphore::new(0);
        let mut waiter = Box::pin(semaphore.take(1));
        assert!(futures_poll(&mut waiter).is_pending());
        semaphore.release(1);
        drop(waiter);
        assert_eq!(
            semaphore.with_permits_if_available(1, async {}).await,
            Some(())
        );
    }

    #[tokio::test]
    async fn with_permits_interruption_does_not_leak_permits() {
        let semaphore = Semaphore::new(1);
        let mut acquired = false;
        let mut waiter = Box::pin(semaphore.with_permits(2, async { acquired = true }));
        assert!(futures_poll(&mut waiter).is_pending());
        drop(waiter);
        assert!(!acquired);
        assert_eq!(
            semaphore.with_permits_if_available(1, async {}).await,
            Some(())
        );
        semaphore.with_permits(1, async { acquired = true }).await;
        assert!(acquired);
    }

    #[tokio::test]
    async fn with_permits_gives_its_permits_back_when_dropped_while_running() {
        let semaphore = Semaphore::new(1);
        let mut holder = Box::pin(semaphore.with_permit(std::future::pending::<()>()));
        assert!(futures_poll(&mut holder).is_pending());
        assert!(!semaphore.take_if_available(1));
        drop(holder);
        assert!(semaphore.take_if_available(1));
    }

    #[tokio::test]
    async fn take_if_available_acquires_permits_when_they_are_available() {
        let semaphore = Semaphore::new(2);
        assert!(semaphore.take_if_available(2));
        assert!(!semaphore.take_if_available(1));
        assert_eq!(semaphore.release(2), 2);
    }

    #[tokio::test]
    async fn take_if_available_returns_immediately_when_permits_are_unavailable() {
        let semaphore = Semaphore::new(1);
        semaphore.take(1).await;
        assert!(!semaphore.take_if_available(1));
        semaphore.release(1);
        assert!(semaphore.take_if_available(1));
    }

    #[tokio::test]
    async fn take_scoped_holds_permits_until_the_scope_closes() {
        let semaphore = Semaphore::new(2);
        let scope = Scope::new();
        semaphore.take_scoped(2, &scope).await;
        assert!(!semaphore.take_if_available(1));
        scope.close().await;
        assert!(semaphore.take_if_available(2));
    }

    #[tokio::test]
    async fn take_scoped_takes_no_permits_when_interrupted_while_waiting() {
        let semaphore = Semaphore::new(1);
        semaphore.take(1).await;
        let scope = Scope::new();
        let mut waiter = Box::pin(semaphore.take_scoped(1, &scope));
        assert!(futures_poll(&mut waiter).is_pending());
        drop(waiter);
        semaphore.release(1);
        assert!(semaphore.take_if_available(1));
    }

    #[tokio::test]
    async fn release_resize_and_release_all_answer_the_free_permits() {
        let semaphore = Semaphore::new(1);
        assert_eq!(semaphore.take(1).await, 1);
        assert_eq!(semaphore.release(1), 1);
        semaphore.resize(2);
        assert_eq!(semaphore.with_permit(async { 1 }).await, 1);
        assert_eq!(semaphore.with_permits(2, async { 2 }).await, 2);
        assert_eq!(
            semaphore.with_permits_if_available(1, async { "ok" }).await,
            Some("ok")
        );
        assert_eq!(semaphore.release_all(), 2);
    }

    #[tokio::test]
    async fn resize_wakes_a_request_that_now_fits() {
        let semaphore = Semaphore::new(1);
        let large = tokio::spawn({
            let semaphore = semaphore.clone();
            async move { semaphore.take(2).await }
        });
        settle().await;
        semaphore.resize(2);
        assert_eq!(large.await.unwrap(), 2);
    }
}
