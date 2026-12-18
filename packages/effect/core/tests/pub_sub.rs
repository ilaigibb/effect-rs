//! Effect's `PubSub.test.ts`, ported. Effect's type guards, its low-level atomic and NaN-count
//! tests, and its tests of a take re-run as an Effect have no Rust counterpart.

extern crate rsfx_core as rsfx;

use std::pin::pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::task::{Context, Poll, Wake, Waker};
use std::time::Duration;

use futures_core::Stream;
use rsfx::{Capacity, Exit, Fiber, Never, PubSub, Subscription};
use tokio::task::yield_now;

type Make = fn(Capacity) -> PubSub<i32>;

fn spawn<A: Send + 'static>(future: impl Future<Output = A> + Send + 'static) -> Fiber<A, Never> {
    Fiber::spawn(async move { Ok(future.await) })
}

fn interrupted<A, E>(exit: &Exit<A, E>) -> bool {
    matches!(exit, Exit::Failure { cause } if cause.has_interrupts())
}

async fn join<A: Send + 'static>(fiber: Fiber<A, Never>) -> A {
    match fiber.join().await {
        Exit::Success { value } => value,
        Exit::Failure { .. } => panic!("the fiber failed"),
    }
}

/// Takes `count` messages one at a time in a fiber, already waiting for the first.
async fn taker(subscription: Subscription<i32>, count: usize) -> Fiber<Vec<i32>, Never> {
    let fiber = spawn(async move {
        let mut taken = Vec::new();
        for _ in 0..count {
            taken.push(subscription.take().await);
        }
        taken
    });
    yield_now().await;
    fiber
}

fn range(from: i32, to: i32) -> Vec<i32> {
    (from..=to).collect()
}

fn poll<F: Future>(future: std::pin::Pin<&mut F>, waker: &Waker) -> Poll<F::Output> {
    future.poll(&mut Context::from_waker(waker))
}

/// What `future` answers without waiting.
fn now<F: Future>(future: F) -> F::Output {
    match poll(pin!(future), Waker::noop()) {
        Poll::Ready(value) => value,
        Poll::Pending => panic!("it waited"),
    }
}

/// A waker that counts its wakes.
#[derive(Default)]
struct Counted(AtomicUsize);

impl Wake for Counted {
    fn wake(self: Arc<Self>) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

/// A waker that looks at its PubSub when woken, as a scheduler may.
struct Looks(PubSub<i32>);

impl Wake for Looks {
    fn wake(self: Arc<Self>) {
        let _ = self.0.size();
    }
}

/// Runs `test` on its own thread, failing if it deadlocks.
fn finishes(test: impl FnOnce() + Send + 'static) {
    let (done, finished) = mpsc::channel();
    std::thread::spawn(move || {
        test();
        let _ = done.send(());
    });
    assert!(
        finished.recv_timeout(Duration::from_secs(5)).is_ok(),
        "it deadlocked or panicked"
    );
}

#[tokio::test]
async fn take_between_returns_a_large_backlog() {
    let values: Vec<i32> = (0..200_000).collect();
    let pubsub = PubSub::unbounded();
    let subscription = pubsub.subscribe();
    pubsub.publish_all(values.clone()).await;
    assert_eq!(subscription.take_between(1, values.len()).await, values);
}

#[tokio::test]
async fn sliding_delivers_each_retained_message_once_per_subscriber() {
    for batch in [false, true] {
        for capacity in 1..=3 {
            let pubsub = PubSub::sliding(capacity);
            let first = pubsub.subscribe();
            let second = pubsub.subscribe();
            let values = range(1, capacity as i32 + 2);
            let retained = values[values.len() - capacity..].to_vec();
            pubsub.publish_all(values).await;

            let received = if batch {
                first.take_all().await
            } else {
                let mut received = Vec::new();
                for _ in 0..capacity {
                    received.push(first.take().await);
                }
                received
            };
            let duplicate = first.take_up_to(capacity).await;
            let other = second.take_up_to(capacity).await;
            assert_eq!(
                (received, duplicate, other),
                (retained.clone(), vec![], retained)
            );
        }
    }
}

#[tokio::test]
async fn unsubscribing_after_a_slide_preserves_the_other_subscribers_messages() {
    for capacity in 1..=3 {
        let pubsub = PubSub::sliding(capacity);
        let first = pubsub.subscribe();
        let second = pubsub.subscribe();
        let values = range(1, capacity as i32 + 2);
        let retained = values[values.len() - capacity..].to_vec();
        pubsub.publish_all(values).await;
        first.take_all().await;
        drop(first);
        assert_eq!(second.take_up_to(capacity).await, retained);
    }
}

#[tokio::test]
async fn publish_all_reaches_every_subscriber() {
    for capacity in [2, 4, 3] {
        let pubsub = PubSub::bounded(capacity);
        let first = pubsub.subscribe();
        let second = pubsub.subscribe();
        pubsub.publish_all([1, 2]).await;
        assert_eq!(first.take_all().await, [1, 2]);
        assert_eq!(second.take_all().await, [1, 2]);
    }
}

#[tokio::test]
async fn sequential_publishers_and_subscribers() {
    for subscribers in [1, 2] {
        let values = range(0, 9);
        let pubsub = PubSub::bounded(10);
        let subscriptions: Vec<_> = (0..subscribers).map(|_| pubsub.subscribe()).collect();
        pubsub.publish_all(values.clone()).await;
        for subscription in subscriptions {
            assert_eq!(join(taker(subscription, values.len()).await).await, values);
        }
    }
}

/// One publisher of `range(0, 64)` and `subscribers` subscribers, each waiting before it starts.
async fn one_to(make: Make, capacity: usize, publish_all: bool, subscribers: usize) {
    let values = range(0, 64);
    let pubsub = make(capacity.into());
    let mut takers = Vec::new();
    for _ in 0..subscribers {
        takers.push(taker(pubsub.subscribe(), values.len()).await);
    }
    let publisher = pubsub.clone();
    let published = values.clone();
    spawn(async move {
        if publish_all {
            publisher.publish_all(published).await;
        } else {
            for value in published {
                publisher.publish(value).await;
            }
        }
    });
    for taker in takers {
        assert_eq!(join(taker).await, values);
    }
}

/// Two publishers, of `range(1, 64)` and its negation, and two subscribers.
async fn many_to_many(make: Make, capacity: usize, publish_all: bool) {
    let values = range(1, 64);
    let pubsub = make(capacity.into());
    let first = taker(pubsub.subscribe(), values.len() * 2).await;
    let second = taker(pubsub.subscribe(), values.len() * 2).await;
    let publish = |values: Vec<i32>| {
        let pubsub = pubsub.clone();
        spawn(async move {
            if publish_all {
                pubsub.publish_all(values).await;
            } else {
                for value in values {
                    pubsub.publish(value).await;
                }
            }
        })
    };
    let positive = publish(values.clone());
    publish(values.iter().map(|value| -value).collect());
    let negated: Vec<i32> = values.iter().map(|value| -value).collect();
    for taken in [join(first).await, join(second).await] {
        let only = |keep: fn(&i32) -> bool| taken.iter().copied().filter(keep).collect::<Vec<_>>();
        assert_eq!(only(|value| *value > 0), values);
        assert_eq!(only(|value| *value < 0), negated);
    }
    join(positive).await;
}

#[tokio::test]
async fn backpressured_concurrent_publishers_and_subscribers() {
    one_to(PubSub::bounded, 64, true, 1).await;
    one_to(PubSub::bounded, 64, true, 2).await;
    many_to_many(PubSub::bounded, 64 * 2, true).await;
}

#[tokio::test]
async fn dropping_concurrent_publishers_and_subscribers() {
    one_to(PubSub::dropping, 64, false, 1).await;
    one_to(PubSub::dropping, 64, false, 2).await;
    many_to_many(PubSub::dropping, 64 * 2, false).await;
}

#[tokio::test]
async fn sliding_concurrent_publishers_and_subscribers() {
    one_to(PubSub::sliding, 64, false, 1).await;
    one_to(PubSub::sliding, 64, false, 2).await;
    many_to_many(PubSub::sliding, 64 * 2, false).await;
}

#[tokio::test]
async fn unbounded_concurrent_publishers_and_subscribers() {
    let unbounded: Make = |_| PubSub::unbounded();
    one_to(unbounded, 1, true, 1).await;
    one_to(unbounded, 1, true, 2).await;
    many_to_many(unbounded, 1, true).await;
}

#[tokio::test]
async fn infinite_capacity_behaves_as_unbounded() {
    let values = range(0, 64);
    for make in [PubSub::bounded, PubSub::dropping, PubSub::sliding] as [Make; 3] {
        let pubsub = make(Capacity {
            capacity: usize::MAX,
            replay: 2,
        });
        let subscription = pubsub.subscribe();
        pubsub.publish_all(values.clone()).await;
        assert_eq!(subscription.take_all().await, values);
        let late = pubsub.subscribe();
        assert_eq!(late.take_all().await, [63, 64]);
    }
}

#[tokio::test]
async fn publishing_with_no_subscribers_does_not_grow_the_size() {
    let pubsub = PubSub::dropping(2);
    pubsub.publish(1).await;
    pubsub.publish(2).await;
    assert_eq!(pubsub.size(), 0);
    pubsub.publish_all([1, 2]).await;
    assert_eq!(pubsub.size(), 0);
}

#[test]
#[should_panic(expected = "capacity of 0")]
fn a_capacity_of_zero_is_rejected() {
    PubSub::<i32>::bounded(0);
}

#[tokio::test]
async fn replay_unbounded() {
    let pubsub = PubSub::unbounded_replay(3);
    pubsub.publish_all([1, 2, 3, 4, 5]).await;
    let subscription = pubsub.subscribe();
    assert_eq!(subscription.take_all().await, [3, 4, 5]);
}

#[tokio::test]
async fn replay_unbounded_take_up_to() {
    let pubsub = PubSub::unbounded_replay(3);
    pubsub.publish_all([1, 2, 3, 4, 5]).await;
    let first = pubsub.subscribe();
    pubsub.publish(6).await;
    let second = pubsub.subscribe();

    assert_eq!(first.remaining().await, 4);
    assert_eq!(second.remaining().await, 3);
    assert_eq!(first.take_up_to(2).await, [3, 4]);
    assert_eq!(first.take_up_to(2).await, [5, 6]);
    assert_eq!(second.take_up_to(3).await, [4, 5, 6]);
}

#[tokio::test]
async fn replay_dropping() {
    let pubsub = PubSub::dropping(Capacity {
        capacity: 2,
        replay: 3,
    });
    pubsub.publish_all([1, 2, 3, 4, 5]).await;
    let first = pubsub.subscribe();
    assert_eq!(first.take_all().await, [3, 4, 5]);
    pubsub.publish_all([6, 7]).await;
    assert_eq!(first.take_all().await, [6, 7]);

    let second = pubsub.subscribe();
    assert_eq!(second.take_all().await, [5, 6, 7]);

    pubsub.publish_all([8, 9, 10, 11]).await;
    assert_eq!(first.take_all().await, [8, 9]);
    assert_eq!(second.take_all().await, [8, 9]);

    let third = pubsub.subscribe();
    assert_eq!(third.take_all().await, [7, 8, 9]);
}

#[tokio::test]
async fn replay_sliding() {
    let pubsub = PubSub::sliding(Capacity {
        capacity: 4,
        replay: 3,
    });
    pubsub.publish_all([1, 2, 3, 4, 5]).await;
    let first = pubsub.subscribe();
    assert_eq!(first.take().await, 3);
    pubsub.publish_all([6, 7, 8, 9, 10]).await;
    assert_eq!(first.take_all().await, [5, 6, 7, 8, 9, 10]);

    let second = pubsub.subscribe();
    assert_eq!(second.take_all().await, [8, 9, 10]);

    pubsub.publish_all([11, 12, 13, 14, 15, 16]).await;
    assert_eq!(first.take_all().await, [13, 14, 15, 16]);
    assert_eq!(second.take_all().await, [13, 14, 15, 16]);

    let third = pubsub.subscribe();
    assert_eq!(third.take_all().await, [14, 15, 16]);
}

#[tokio::test]
async fn sliding_replay_keeps_publish_order_for_a_lagging_subscriber() {
    let pubsub = PubSub::sliding(Capacity {
        capacity: 4,
        replay: 3,
    });
    let _lagging = pubsub.subscribe();
    pubsub.publish_all([1, 2]).await;
    let subscription = pubsub.subscribe();
    pubsub.publish_all([3, 4, 5]).await;
    let values = subscription.take_all().await;
    assert!(values.is_sorted(), "{values:?}");
}

#[tokio::test]
async fn shutdown_interrupts_waiting_takes() {
    let pubsub = PubSub::<i32>::unbounded();
    let subscription = Arc::new(pubsub.subscribe());
    let take = Arc::clone(&subscription);
    let take = spawn(async move { take.take().await });
    let take_all = Arc::clone(&subscription);
    let take_all = spawn(async move { take_all.take_all().await });
    yield_now().await;

    pubsub.shutdown();

    assert!(interrupted(&take.join().await));
    assert!(interrupted(&take_all.join().await));
}

#[tokio::test]
async fn publish_succeeds_after_interrupting_a_waiting_take() {
    let pubsub = PubSub::dropping(1);
    let subscription = Arc::new(pubsub.subscribe());
    let waiting = Arc::clone(&subscription);
    let fiber = spawn(async move { waiting.take().await });
    yield_now().await;

    fiber.interrupt().await;

    assert!(pubsub.publish(42).await);
    assert_eq!(subscription.take().await, 42);
}

#[tokio::test]
async fn an_interrupted_take_never_swallows_the_next_message() {
    let pubsub = PubSub::bounded(4);
    let subscription = Arc::new(pubsub.subscribe());
    let waiting = Arc::clone(&subscription);
    let fiber = spawn(async move { waiting.take().await });
    yield_now().await;
    fiber.interrupt().await;
    pubsub.publish(1).await;
    assert_eq!(subscription.take_up_to(1).await, [1]);
}

#[tokio::test]
async fn an_interrupted_backpressured_publish_never_publishes_later() {
    let pubsub = PubSub::bounded(1);
    let subscription = pubsub.subscribe();
    pubsub.publish(1).await;
    let publisher = pubsub.clone();
    let fiber = spawn(async move { publisher.publish(2).await });
    yield_now().await;
    fiber.interrupt().await;
    subscription.take_up_to(1).await;
    assert_eq!(subscription.take_up_to(1).await, Vec::<i32>::new());
}

#[tokio::test]
async fn a_subscription_stream_ends_after_shutdown() {
    let pubsub = PubSub::<i32>::unbounded();
    let mut subscription = pubsub.subscribe();
    let fiber = spawn(async move {
        let mut collected = Vec::new();
        while let Some(value) =
            std::future::poll_fn(|context| std::pin::Pin::new(&mut subscription).poll_next(context))
                .await
        {
            collected.push(value);
        }
        collected
    });
    yield_now().await;
    pubsub.shutdown();
    assert_eq!(join(fiber).await, Vec::<i32>::new());
}

#[tokio::test]
async fn publishing_after_shutdown_answers_false() {
    let pubsub = PubSub::unbounded();
    pubsub.shutdown();
    assert!(pubsub.is_shutdown());
    pubsub.await_shutdown().await;
    assert!(!pubsub.publish(1).await);
    assert!(!pubsub.publish_all([1, 2, 3]).await);
}

#[tokio::test]
async fn end_delivers_buffered_messages_first_and_rejects_later_publishes() {
    let pubsub = PubSub::bounded(4);
    let subscription = pubsub.subscribe();
    pubsub.publish_all([1, 2]).await;

    assert!(pubsub.end(0));
    assert!(!pubsub.end(-1));
    assert!(!pubsub.publish(3).await);
    assert!(!pubsub.publish_all([3]).await);
    assert!(!pubsub.try_publish(3));

    assert_eq!(subscription.take_all().await, [1, 2]);
    assert_eq!(subscription.take().await, 0);
    assert_eq!(subscription.take().await, 0);
    assert_eq!(subscription.take_all().await, [0]);
}

#[tokio::test]
async fn end_delivers_what_a_waiting_take_missed_first() {
    let pubsub = PubSub::unbounded();
    let subscription = Arc::new(pubsub.subscribe());
    let waiting = Arc::clone(&subscription);
    let fiber = spawn(async move { waiting.take().await });
    yield_now().await;
    pubsub.try_publish(1);
    pubsub.end(0);
    assert_eq!(join(fiber).await, 1);
    assert_eq!(subscription.take().await, 0);
}

#[tokio::test]
async fn end_wakes_a_waiting_take() {
    let pubsub = PubSub::unbounded();
    let subscription = pubsub.subscribe();
    let fiber = spawn(async move { subscription.take().await });
    yield_now().await;
    pubsub.end(0);
    assert_eq!(join(fiber).await, 0);
}

#[tokio::test]
async fn end_is_not_dropped_by_a_full_dropping_pubsub() {
    let pubsub = PubSub::dropping(1);
    let subscription = pubsub.subscribe();
    pubsub.publish(1).await;
    pubsub.end(0);
    assert_eq!(subscription.take().await, 1);
    assert_eq!(subscription.take().await, 0);
}

#[tokio::test]
async fn late_subscribers_get_the_replay_then_the_final_message() {
    let pubsub = PubSub::unbounded_replay(2);
    pubsub.publish_all([1, 2, 3]).await;
    pubsub.end(0);
    let subscription = pubsub.subscribe();
    assert_eq!(subscription.take_between(3, 3).await, [2, 3, 0]);
}

#[tokio::test]
async fn end_turns_away_a_waiting_backpressured_publish() {
    let pubsub = PubSub::bounded(1);
    let fast = pubsub.subscribe();
    let slow = pubsub.subscribe();
    pubsub.publish(1).await;
    let publisher = pubsub.clone();
    let publisher = spawn(async move { publisher.publish(2).await });
    yield_now().await;
    assert_eq!(fast.take().await, 1);

    pubsub.end(0);

    assert_eq!(fast.take().await, 0);
    assert_eq!(slow.take().await, 1);
    assert!(!join(publisher).await);
    assert_eq!(fast.take().await, 0);
    assert_eq!(slow.take().await, 0);
}

#[tokio::test]
async fn a_backpressured_publish_reaches_a_waiting_take_before_its_publisher_ends() {
    let pubsub = PubSub::bounded(1);
    let fast = Arc::new(pubsub.subscribe());
    let slow = pubsub.subscribe();
    pubsub.publish(1).await;
    let publisher = pubsub.clone();
    spawn(async move {
        publisher.publish(2).await;
        publisher.end(0);
    });
    yield_now().await;
    assert_eq!(fast.take().await, 1);
    let waiting = Arc::clone(&fast);
    let waiting = spawn(async move { waiting.take().await });
    yield_now().await;

    assert_eq!(slow.take().await, 1);

    assert_eq!(join(waiting).await, 2);
    assert_eq!(fast.take().await, 0);
}

#[tokio::test]
async fn shutdown_still_interrupts_after_end() {
    let pubsub = PubSub::unbounded();
    let subscription = pubsub.subscribe();
    pubsub.end(0);
    pubsub.shutdown();
    assert!(interrupted(
        &spawn(async move { subscription.take().await }).join().await
    ));
}

#[test]
fn a_dropped_take_leaves_the_next_message_to_the_take_still_waiting() {
    let pubsub = PubSub::unbounded();
    let subscription = pubsub.subscribe();
    let waiting = Arc::new(Counted::default());
    let waiting_waker = Waker::from(Arc::clone(&waiting));
    let mut dropped = Box::pin(subscription.take());
    assert!(poll(dropped.as_mut(), &Waker::from(Arc::new(Counted::default()))).is_pending());
    let mut take = pin!(subscription.take());
    assert!(poll(take.as_mut(), &waiting_waker).is_pending());
    drop(dropped);
    pubsub.try_publish(1);
    assert_eq!(waiting.0.load(Ordering::SeqCst), 1);
    assert_eq!(poll(take.as_mut(), &waiting_waker), Poll::Ready(1));
}

#[test]
fn a_message_handed_to_a_waiting_take_is_not_taken_by_a_later_one() {
    let pubsub = PubSub::unbounded();
    let subscription = pubsub.subscribe();
    let mut waiting = pin!(subscription.take());
    assert!(poll(waiting.as_mut(), Waker::noop()).is_pending());
    pubsub.try_publish(1);
    assert_eq!(now(subscription.take_up_to(1)), Vec::<i32>::new());
    let mut later = pin!(subscription.take());
    assert!(poll(later.as_mut(), Waker::noop()).is_pending());
    assert_eq!(poll(waiting.as_mut(), Waker::noop()), Poll::Ready(1));
}

#[test]
fn remaining_counts_only_messages_no_take_was_handed() {
    let pubsub = PubSub::unbounded();
    let subscription = pubsub.subscribe();
    let mut waiting = Box::pin(subscription.take());
    assert!(poll(waiting.as_mut(), Waker::noop()).is_pending());
    pubsub.try_publish(1);
    pubsub.try_publish(2);
    assert_eq!(now(subscription.remaining()), 1);
    drop(waiting);
    assert_eq!(now(subscription.remaining()), 2);
    assert_eq!(now(subscription.take_up_to(2)), [1, 2]);
}

#[test]
fn a_waker_may_use_the_pubsub() {
    finishes(|| {
        let pubsub = PubSub::unbounded();
        let subscription = pubsub.subscribe();
        let waker = Waker::from(Arc::new(Looks(pubsub.clone())));
        let mut waiting = pin!(subscription.take());
        assert!(poll(waiting.as_mut(), &waker).is_pending());
        pubsub.try_publish(1);
        assert_eq!(poll(waiting.as_mut(), &waker), Poll::Ready(1));
    });
}

#[test]
fn reading_the_messages_to_publish_may_use_the_pubsub() {
    finishes(|| {
        let pubsub = PubSub::unbounded();
        let subscription = pubsub.subscribe();
        let looked = pubsub.clone();
        let values = std::iter::once_with(move || looked.size() as i32 + 1);
        assert!(now(pubsub.publish_all(values)));
        assert_eq!(now(subscription.take_up_to(1)), [1]);
    });
}
