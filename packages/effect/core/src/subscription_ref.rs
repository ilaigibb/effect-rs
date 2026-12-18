//! `effect/SubscriptionRef`: a value that publishes every change.

use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard};
use std::task::{Context, Poll};

use futures_core::Stream;
use tokio::sync::mpsc;

/// A value whose changes are published, as Effect's `SubscriptionRef`. [`changes`] streams the
/// value now, then every new value, so a streaming RPC that returns it serves an Effect UI
/// `Subscription` "the data now, then every change":
///
/// ```ignore
/// let todos = SubscriptionRef::new(Vec::new());
/// server.handle_stream(move |_: TodosChanges, _| todos.changes().map(Ok))
/// ```
///
/// Clones share one value. Updates apply one at a time, and each subscriber sees every one of them
/// in order, as Effect's unbounded `PubSub` delivers them. Dropping a [`Changes`] stream, which an
/// RPC server does when the client cancels, unsubscribes it.
///
/// [`changes`]: SubscriptionRef::changes
pub struct SubscriptionRef<A> {
    shared: Arc<Mutex<Shared<A>>>,
}

struct Shared<A> {
    value: A,
    subscribers: Vec<mpsc::UnboundedSender<A>>,
}

impl<A> Clone for SubscriptionRef<A> {
    fn clone(&self) -> Self {
        Self {
            shared: Arc::clone(&self.shared),
        }
    }
}

impl<A: Clone + Send + 'static> SubscriptionRef<A> {
    pub fn new(value: A) -> Self {
        Self {
            shared: Arc::new(Mutex::new(Shared {
                value,
                subscribers: Vec::new(),
            })),
        }
    }

    pub fn get(&self) -> A {
        self.lock().value.clone()
    }

    pub fn set(&self, value: A) {
        self.update(|current| *current = value);
    }

    /// Changes the value in place and publishes it, answering what `f` returns. Effect's `update`
    /// and `modify` in one. `f` must not use this ref, whose lock it runs under.
    pub fn update<B>(&self, f: impl FnOnce(&mut A) -> B) -> B {
        let mut shared = self.lock();
        let answer = f(&mut shared.value);
        shared.publish();
        answer
    }

    /// Sets the value `f` answers and publishes it; when `f` answers `None`, nothing changes and
    /// nothing is published. Effect's `updateSome`. `f` must not use this ref, whose lock it runs
    /// under.
    pub fn update_some(&self, f: impl FnOnce(&A) -> Option<A>) {
        let mut shared = self.lock();
        if let Some(value) = f(&shared.value) {
            shared.value = value;
            shared.publish();
        }
    }

    /// The value now, then each new value.
    pub fn changes(&self) -> Changes<A> {
        let (sender, receiver) = mpsc::unbounded_channel();
        let mut shared = self.lock();
        let _ = sender.send(shared.value.clone());
        shared
            .subscribers
            .retain(|subscriber| !subscriber.is_closed());
        shared.subscribers.push(sender);
        Changes {
            receiver,
            _source: self.clone(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Shared<A>> {
        // A panic in `update`'s closure leaves the value as it got; Effect has no poisoning either.
        self.shared
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }
}

impl<A: Clone> Shared<A> {
    fn publish(&mut self) {
        let Self { value, subscribers } = self;
        subscribers.retain(|subscriber| subscriber.send(value.clone()).is_ok());
    }
}

/// [`SubscriptionRef::changes`]. It never ends on its own: it keeps its ref alive.
pub struct Changes<A> {
    receiver: mpsc::UnboundedReceiver<A>,
    _source: SubscriptionRef<A>,
}

impl<A> Stream for Changes<A> {
    type Item = A;

    fn poll_next(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Option<A>> {
        self.receiver.poll_recv(context)
    }
}

#[cfg(test)]
mod tests {
    use std::future::poll_fn;

    use super::*;

    async fn next<A>(changes: &mut Changes<A>) -> Option<A> {
        poll_fn(|context| Pin::new(&mut *changes).poll_next(context)).await
    }

    #[tokio::test]
    async fn changes_start_with_the_value_then_see_every_update() {
        let list = SubscriptionRef::new(vec!["a"]);
        let mut changes = list.changes();
        list.update(|items| items.push("b"));
        list.set(vec![]);
        assert_eq!(next(&mut changes).await, Some(vec!["a"]));
        assert_eq!(next(&mut changes).await, Some(vec!["a", "b"]));
        assert_eq!(next(&mut changes).await, Some(vec![]));
        assert_eq!(list.update(|items| items.len()), 0);
    }

    #[tokio::test]
    async fn update_some_publishes_only_a_new_value() {
        let count = SubscriptionRef::new(0);
        let mut changes = count.changes();
        count.update_some(|_| None);
        count.update_some(|count| Some(count + 1));
        assert_eq!(next(&mut changes).await, Some(0));
        assert_eq!(next(&mut changes).await, Some(1));
        let mut context = Context::from_waker(std::task::Waker::noop());
        assert!(Pin::new(&mut changes).poll_next(&mut context).is_pending());
    }

    #[tokio::test]
    async fn changes_outlive_the_ref() {
        let mut changes = SubscriptionRef::new(0).changes();
        assert_eq!(next(&mut changes).await, Some(0));
        let mut context = Context::from_waker(std::task::Waker::noop());
        assert!(Pin::new(&mut changes).poll_next(&mut context).is_pending());
    }

    #[tokio::test]
    async fn a_dropped_stream_unsubscribes() {
        let list = SubscriptionRef::new(0);
        let kept = list.changes();
        drop(list.changes());
        list.set(1);
        assert_eq!(list.lock().subscribers.len(), 1);
        drop(kept);
        let _ = list.changes();
        assert_eq!(list.lock().subscribers.len(), 1);
    }
}
