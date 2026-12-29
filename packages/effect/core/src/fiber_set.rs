//! `effect/FiberSet`: running fibers without keys, interrupted together.

use std::future::Future;

use crate::{Exit, Fiber, FiberId, FiberMap, InterruptHandle, Never, Scope, fiber_map};

/// How a [`FiberSet`] takes in a fiber.
#[derive(Clone, Copy, Debug, Default)]
pub struct Options {
    /// Make `join` fail when anyone but the set itself interrupts the fiber.
    pub propagate_interruption: bool,
}

impl From<Options> for fiber_map::Options {
    fn from(options: Options) -> Self {
        Self {
            only_if_missing: false,
            propagate_interruption: options.propagate_interruption,
        }
    }
}

/// Effect's `FiberSet`: a [`FiberMap`] whose fibers have no key and never replace each other.
pub struct FiberSet<E = Never>(FiberMap<FiberId, E>);

impl<E> Clone for FiberSet<E> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

impl<E: Clone + Send + 'static> Default for FiberSet<E> {
    fn default() -> Self {
        Self::new()
    }
}

impl<E: Clone + Send + 'static> FiberSet<E> {
    /// See [`FiberMap::new`].
    pub fn new() -> Self {
        Self(FiberMap::new())
    }

    /// `FiberSet.make`: a set `scope` closes when it closes.
    pub fn make(scope: &Scope) -> Self {
        Self(FiberMap::make(scope))
    }

    /// `FiberSet.run`. Dropping the returned `Fiber` leaves it running in the set.
    pub fn run<A, F>(&self, future: F) -> Fiber<A, E>
    where
        A: Send + 'static,
        F: Future<Output = Result<A, E>> + Send + 'static,
    {
        self.run_with(future, Options::default())
    }

    /// [`run`](Self::run) with options. See [`FiberMap::run_with`] for a closed set.
    pub fn run_with<A, F>(&self, future: F, options: Options) -> Fiber<A, E>
    where
        A: Send + 'static,
        F: Future<Output = Result<A, E>> + Send + 'static,
    {
        let fiber = InterruptHandle::new();
        let key = fiber.id();
        self.0.run_as(fiber, key, future, options.into())
    }

    /// `FiberSet.add`: takes in a fiber that already runs.
    pub fn add<A: Send + 'static>(&self, fiber: Fiber<A, E>) {
        self.add_with(fiber, Options::default());
    }

    /// [`add`](Self::add) with options.
    pub fn add_with<A: Send + 'static>(&self, fiber: Fiber<A, E>, options: Options) {
        self.0.set_with(fiber.id(), fiber, options.into());
    }

    /// `FiberSet.size`.
    pub fn size(&self) -> usize {
        self.0.size()
    }

    /// `FiberSet.clear`: interrupts every fiber and waits for their cleanup. The set stays open.
    pub async fn clear(&self) {
        self.0.clear().await;
    }

    /// See [`FiberMap::close`].
    pub async fn close(&self) {
        self.0.close().await;
    }

    /// `FiberSet.join`. See [`FiberMap::join`].
    pub async fn join(&self) -> Exit<(), E> {
        self.0.join().await
    }

    /// `FiberSet.awaitEmpty`. See [`FiberMap::await_empty`].
    pub async fn await_empty(&self) {
        self.0.await_empty().await;
    }
}
