//! `effect/FiberHandle`: one running fiber, replaced by the next.

use std::future::Future;

pub use crate::fiber_map::Options;
use crate::{Exit, Fiber, FiberMap, InterruptHandle, Never, Scope};

/// Effect's `FiberHandle`: a [`FiberMap`] with a single key.
pub struct FiberHandle<E = Never>(FiberMap<(), E>);

impl<E> Clone for FiberHandle<E> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

impl<E: Clone + Send + 'static> Default for FiberHandle<E> {
    fn default() -> Self {
        Self::new()
    }
}

impl<E: Clone + Send + 'static> FiberHandle<E> {
    /// See [`FiberMap::new`].
    pub fn new() -> Self {
        Self(FiberMap::new())
    }

    /// `FiberHandle.make`: a handle `scope` closes when it closes.
    pub fn make(scope: &Scope) -> Self {
        Self(FiberMap::make(scope))
    }

    /// `FiberHandle.run`: interrupts the fiber it replaces without waiting for it. Dropping the
    /// returned `Fiber` leaves it running in the handle.
    pub fn run<A, F>(&self, future: F) -> Fiber<A, E>
    where
        A: Send + 'static,
        F: Future<Output = Result<A, E>> + Send + 'static,
    {
        self.0.run((), future)
    }

    /// [`run`](Self::run) with options. See [`FiberMap::run_with`] for a skipped one.
    pub fn run_with<A, F>(&self, future: F, options: Options) -> Fiber<A, E>
    where
        A: Send + 'static,
        F: Future<Output = Result<A, E>> + Send + 'static,
    {
        self.0.run_with((), future, options)
    }

    /// `FiberHandle.set`: takes in a fiber that already runs, as [`run`](Self::run) does.
    pub fn set<A: Send + 'static>(&self, fiber: Fiber<A, E>) {
        self.0.set((), fiber);
    }

    /// [`set`](Self::set) with options. A skipped fiber is interrupted.
    pub fn set_with<A: Send + 'static>(&self, fiber: Fiber<A, E>, options: Options) {
        self.0.set_with((), fiber, options);
    }

    /// `FiberHandle.get`: the current fiber.
    pub fn get(&self) -> Option<InterruptHandle> {
        self.0.get(&())
    }

    /// `FiberHandle.clear`: interrupts the fiber and waits for its cleanup. The handle stays open.
    pub async fn clear(&self) {
        self.0.clear().await;
    }

    /// See [`FiberMap::close`].
    pub async fn close(&self) {
        self.0.close().await;
    }

    /// `FiberHandle.join`. See [`FiberMap::join`]. Unlike in Effect, a failure while the handle
    /// closes does not count, as in a `FiberMap`.
    pub async fn join(&self) -> Exit<(), E> {
        self.0.join().await
    }

    /// `FiberHandle.awaitEmpty`. See [`FiberMap::await_empty`].
    pub async fn await_empty(&self) {
        self.0.await_empty().await;
    }
}
