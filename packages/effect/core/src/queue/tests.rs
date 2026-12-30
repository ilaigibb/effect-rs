//! Effect's `Queue.test.ts`, ported, then what only Rust can get wrong: dropped waits, wakers and
//! values that use the queue, and threads. Its tests of type guards, `flush`, NaN counts and
//! Effect's scheduler have no Rust counterpart.

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::task::Wake;
use std::time::Duration;

use tokio::task::yield_now;

use super::*;
use crate::{Defect, Fiber};

type Pinned<T> = Pin<Box<dyn Future<Output = T> + Send>>;

fn poll<F: Future + ?Sized>(future: Pin<&mut F>) -> Poll<F::Output> {
    future.poll(&mut Context::from_waker(Waker::noop()))
}

/// What `future` answers without waiting.
fn now<F: Future>(future: F) -> F::Output {
    match poll(pin!(future)) {
        Poll::Ready(value) => value,
        Poll::Pending => panic!("it waited"),
    }
}

/// `future`, already waiting.
fn waiting<'a, T>(
    future: impl Future<Output = T> + Send + 'a,
) -> Pin<Box<dyn Future<Output = T> + Send + 'a>> {
    let mut future: Pin<Box<dyn Future<Output = T> + Send + 'a>> = Box::pin(future);
    assert!(poll(future.as_mut()).is_pending(), "it did not wait");
    future
}

fn spawn<A: Send + 'static>(future: impl Future<Output = A> + Send + 'static) -> Fiber<A, Never> {
    Fiber::spawn(async move { Ok(future.await) })
}

async fn interrupts<A: Send + 'static>(future: impl Future<Output = A> + Send + 'static) -> bool {
    match spawn(future).join().await {
        Exit::Success { .. } => false,
        Exit::Failure { cause } => cause.is_interrupted_only(),
    }
}

fn next<A, E: Clone>(stream: &mut QueueStream<A, E>) -> Poll<Option<Result<A, E>>> {
    Pin::new(stream).poll_next(&mut Context::from_waker(Waker::noop()))
}

/// Runs `test` on its own thread, failing if it deadlocks.
fn finishes(test: impl FnOnce() + Send + 'static) {
    let (done, finished) = mpsc::channel();
    std::thread::spawn(move || {
        test();
        let _ = done.send(());
    });
    assert!(
        finished.recv_timeout(Duration::from_secs(10)).is_ok(),
        "it deadlocked or panicked"
    );
}

#[derive(Default)]
struct Counted(AtomicUsize);

impl Wake for Counted {
    fn wake(self: Arc<Self>) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

#[test]
fn bounded_offer_all_waits_until_capacity_is_released() {
    let queue = Queue::<i32>::bounded(2);
    let mut offer = waiting(queue.offer_all([1, 2, 3, 4]));
    assert_eq!(now(queue.take_all()), Ok(Some(vec![1, 2])));
    assert_eq!(poll(offer.as_mut()), Poll::Ready(vec![]));
    assert_eq!(now(queue.take_all()), Ok(Some(vec![3, 4])));
}

#[test]
fn a_long_offer_all_goes_in_as_room_appears() {
    let queue = Queue::<i32>::bounded(2);
    let mut offer = waiting(queue.offer_all(1..=5));
    assert_eq!(now(queue.take()), Ok(Some(1)));
    assert!(poll(offer.as_mut()).is_pending());
    assert_eq!(now(queue.take_all()), Ok(Some(vec![2, 3])));
    assert_eq!(poll(offer.as_mut()), Poll::Ready(vec![]));
    assert_eq!(now(queue.take_all()), Ok(Some(vec![4, 5])));
}

#[test]
fn an_offer_waits_only_while_the_queue_is_open_and_full() {
    let queue = Queue::<i32>::bounded(1);
    assert!(now(queue.offer(1)));
    assert!(queue.is_full());
    let blocked = waiting(queue.offer(2));
    assert_eq!(now(queue.take()), Ok(Some(1)));
    assert!(now(blocked));

    assert!(queue.end());
    assert!(!queue.end());
    assert!(!now(queue.offer(3)));
    assert_eq!(now(queue.take()), Ok(Some(2)));
    assert!(!now(queue.offer(3)));
    assert_eq!(now(queue.offer_all([10, 11])), [10, 11]);
}

#[test]
fn an_empty_offer_all_never_waits() {
    let queue = Queue::<i32>::bounded(1);
    now(queue.offer(1));
    assert!(now(queue.offer_all([])).is_empty());
}

#[test]
fn dropping_an_offer_after_end_withdraws_its_message() {
    let queue = Queue::<i32>::bounded(1);
    now(queue.offer(1));
    let producer = waiting(queue.offer(2));
    queue.end();
    drop(producer);
    assert_eq!(now(queue.collect()), Ok(vec![1]));
}

#[test]
fn dropping_an_offer_all_after_end_completes_an_empty_queue() {
    let queue = Queue::<i32>::bounded(0);
    let producer = waiting(queue.offer_all([1, 2]));
    queue.end();
    let done = waiting(queue.wait());
    drop(producer);
    assert_eq!(now(done), Ok(()));
    assert_eq!(now(queue.take()), Ok(None));
}

#[test]
fn a_dropped_offer_all_withdraws_only_what_was_not_let_in() {
    let queue = Queue::<i32>::bounded(2);
    drop(waiting(queue.offer_all([1, 2, 3, 4])));
    assert_eq!(now(queue.take_all()), Ok(Some(vec![1, 2])));
    now(queue.offer(5));
    assert_eq!(now(queue.take_all()), Ok(Some(vec![5])));
}

#[test]
fn a_taken_offer_is_not_let_in_twice() {
    let queue = Queue::<i32>::bounded(1);
    now(queue.offer(0));
    let producer = waiting(async {
        queue.offer(1).await;
        queue.take().await
    });
    assert_eq!(now(queue.take()), Ok(Some(0)));
    assert_eq!(now(producer), Ok(Some(1)));
    assert_eq!(now(queue.clear()), Ok(vec![]));
}

#[test]
fn without_capacity_a_take_gets_the_message_before_its_producer_goes_on() {
    for take_with in ["take", "take_all", "clear", "poll"] {
        let queue = Queue::<i32>::bounded(0);
        let mut producer = waiting(async {
            queue.offer(1).await;
            queue.take().await
        });
        let first = match take_with {
            "take" => now(queue.take()).unwrap(),
            "take_all" => now(queue.take_all()).unwrap().and_then(|mut all| all.pop()),
            "clear" => now(queue.clear()).unwrap().pop(),
            _ => queue.poll(),
        };
        assert_eq!(first, Some(1), "{take_with}");
        assert!(poll(producer.as_mut()).is_pending(), "{take_with}");
    }
}

#[test]
fn waiting_offers_go_in_before_later_ones() {
    let queue = Queue::<i32>::bounded(2);
    now(queue.offer_all([0, 1]));
    let producer = waiting(async {
        queue.offer(2).await;
        queue.offer(3).await
    });
    let other = waiting(queue.offer(4));
    assert_eq!(now(queue.take_all()), Ok(Some(vec![0, 1])));
    assert!(now(other));
    let mut producer = waiting(producer);
    assert_eq!(queue.size(), 2);
    assert_eq!(now(queue.take_all()), Ok(Some(vec![2, 4])));
    assert_eq!(poll(producer.as_mut()), Poll::Ready(true));
}

#[test]
fn take_n_and_take_between_wait_for_a_whole_batch() {
    let queue = Queue::<i32>::unbounded();
    now(queue.offer_all([1, 2, 3, 4]));
    assert_eq!(now(queue.take_n(2)), Ok(Some(vec![1, 2])));
    assert_eq!(now(queue.take_n(2)), Ok(Some(vec![3, 4])));

    now(queue.offer(1));
    let mut batch = waiting(queue.take_n(3));
    let mut between = waiting(queue.take_between(2, 5));
    now(queue.offer(2));
    assert!(poll(batch.as_mut()).is_pending());
    assert_eq!(poll(between.as_mut()), Poll::Ready(Ok(Some(vec![1, 2]))));
    now(queue.offer_all([3, 4]));
    assert!(poll(batch.as_mut()).is_pending());
    now(queue.offer_all([5, 6]));
    assert_eq!(now(batch), Ok(Some(vec![3, 4, 5])));
    assert_eq!(queue.size(), 1);
}

#[test]
fn a_partial_batch_does_not_wake_its_take() {
    let queue = Queue::<i32>::unbounded();
    let wakes = Arc::new(Counted::default());
    let waker = Waker::from(Arc::clone(&wakes));
    let mut take = Box::pin(queue.take_n(2));
    let mut context = Context::from_waker(&waker);
    assert!(take.as_mut().poll(&mut context).is_pending());
    queue.try_offer(1);
    assert_eq!(wakes.0.load(Ordering::SeqCst), 0);
    queue.try_offer(2);
    assert_eq!(wakes.0.load(Ordering::SeqCst), 1);
    queue.try_offer(3);
    assert_eq!(
        wakes.0.load(Ordering::SeqCst),
        1,
        "woken once until it looks"
    );
    assert_eq!(now(take), Ok(Some(vec![1, 2])));
}

#[test]
fn a_full_queue_settles_for_a_smaller_batch() {
    let queue = Queue::<i32>::bounded(2);
    now(queue.offer_all([1, 2]));
    assert_eq!(now(queue.take_n(5)), Ok(Some(vec![1, 2])));
}

#[test]
fn an_empty_batch_takes_nothing_and_never_waits() {
    let queue = Queue::<i32>::unbounded();
    assert_eq!(now(queue.take_n(0)), Ok(Some(vec![])));
    now(queue.offer(1));
    assert_eq!(now(queue.take_between(0, 5)), Ok(Some(vec![])));
    assert_eq!(now(queue.take_between(1, 0)), Ok(Some(vec![])));
    assert_eq!(now(queue.take_all()), Ok(Some(vec![1])));
}

#[test]
fn take_n_drains_an_insufficient_batch_after_end() {
    let queue = Queue::<i32>::unbounded();
    now(queue.offer_all([1, 2]));
    queue.end();
    assert_eq!(now(queue.take_n(5)), Ok(Some(vec![1, 2])));
    assert_eq!(now(queue.take_n(5)), Ok(None));
}

#[test]
fn take_between_drains_a_waiting_batch_on_failure() {
    let queue = Queue::<i32, &str>::unbounded();
    now(queue.offer_all([1, 2]));
    let take = waiting(queue.take_between(5, 8));
    assert!(queue.fail("boom"));
    assert_eq!(now(take), Ok(Some(vec![1, 2])));
    assert_eq!(now(queue.take_between(5, 8)), Err("boom"));
}

#[test]
fn dropping_queues_turn_new_messages_away() {
    let queue = Queue::<i32>::dropping(2);
    assert_eq!(now(queue.offer_all([1, 2, 3, 4])), [3, 4]);
    assert!(!now(queue.offer(5)));
    assert_eq!(now(queue.take_all()), Ok(Some(vec![1, 2])));
}

#[test]
fn sliding_queues_drop_the_oldest() {
    let queue = Queue::<i32>::sliding(2);
    assert!(now(queue.offer_all([1, 2, 3, 4])).is_empty());
    assert!(now(queue.offer(5)));
    assert_eq!(now(queue.take_all()), Ok(Some(vec![4, 5])));
}

#[test]
fn sliding_without_capacity_only_hands_off_to_waiting_takes() {
    let queue = Queue::<i32>::sliding(0);
    assert!(now(queue.offer(0)));
    assert_eq!(queue.size(), 0);
    let take = waiting(queue.take());
    let dropped = waiting(queue.take());
    assert!(now(queue.offer_all([1, 2])).is_empty());
    drop(dropped);
    assert!(now(queue.offer(3)));
    assert_eq!(now(take), Ok(Some(3)));
    assert_eq!(queue.size(), 0);
}

#[test]
fn end_lets_every_offered_message_be_taken() {
    let queue = Queue::<i32>::bounded(2);
    let first = waiting(queue.offer_all([1, 2, 3, 4]));
    let second = waiting(queue.offer_all([5, 6, 7, 8]));
    let third = waiting(queue.offer(9));
    queue.end();
    assert_eq!(now(queue.collect()), Ok((1..=9).collect()));
    assert_eq!(
        (now(first), now(second), now(third)),
        (vec![], vec![], true)
    );
    assert_eq!(now(queue.wait()), Ok(()));
    assert_eq!(now(queue.clear()), Ok(vec![]));
    assert_eq!(queue.poll(), None);
}

#[test]
fn end_completes_waiting_takes() {
    let queue = Queue::<i32>::bounded(2);
    let take = waiting(queue.take());
    let take_all = waiting(queue.take_all());
    let peek = waiting(queue.peek());
    let done = waiting(queue.wait());
    queue.end();
    assert_eq!(now(take), Ok(None));
    assert_eq!(now(take_all), Ok(None));
    assert_eq!(now(peek), Ok(None));
    assert_eq!(now(done), Ok(()));
}

#[test]
fn fail_lets_messages_be_taken_before_it_fails_takes() {
    let queue = Queue::<i32, &str>::bounded(2);
    let first = waiting(queue.offer_all([1, 2, 3, 4]));
    let second = waiting(queue.offer(5));
    assert!(queue.fail("boom"));
    assert!(!queue.fail("again"));
    assert_eq!(now(queue.take_all()), Ok(Some(vec![1, 2])));
    assert_eq!(now(queue.take_all()), Ok(Some(vec![3, 4])));
    assert_eq!(now(queue.take_all()), Ok(Some(vec![5])));
    assert_eq!((now(first), now(second)), (vec![], true));
    assert_eq!(now(queue.take_all()), Err("boom"));
    assert_eq!(now(queue.wait()), Err("boom"));
    assert_eq!(now(queue.clear()), Err("boom"));
    assert_eq!(now(queue.peek()), Err("boom"));
    assert_eq!(queue.poll(), None);
    assert!(!now(queue.offer(6)));
}

#[test]
fn wait_returns_only_once_the_last_message_is_taken() {
    let queue = Queue::<i32>::unbounded();
    let mut done = waiting(queue.wait());
    now(queue.offer(1));
    queue.end();
    assert!(poll(done.as_mut()).is_pending());
    assert_eq!(now(queue.take_all()), Ok(Some(vec![1])));
    assert_eq!(now(done), Ok(()));
}

#[tokio::test]
async fn the_final_take_delivers_before_a_wait_interrupts_its_fiber() {
    let queue = Queue::<i32>::bounded(1);
    let worker = spawn({
        let queue = queue.clone();
        async move { queue.take().await }
    });
    let interrupter = spawn({
        let (queue, worker) = (queue.clone(), worker.handle());
        async move {
            let _ = queue.wait().await;
            worker.interrupt();
        }
    });
    yield_now().await;
    queue.offer(41).await;
    queue.end();
    interrupter.join().await;
    assert_eq!(worker.join().await, Exit::succeed(Ok(Some(41))));
}

#[tokio::test]
async fn interrupt_lets_messages_be_taken_then_interrupts() {
    let queue = Queue::<i32>::bounded(10);
    queue.offer_all(1..=5).await;
    assert!(queue.interrupt());
    assert!(!queue.offer(6).await);
    for message in 1..=5 {
        assert_eq!(queue.take().await, Ok(Some(message)));
    }
    assert!(interrupts(async move { queue.take().await }).await);
}

#[tokio::test]
async fn a_defect_panics_in_every_take() {
    let queue = Queue::<i32>::unbounded();
    assert!(queue.fail_cause(Cause::die("boom")));
    for _ in 0..2 {
        let queue = queue.clone();
        let exit = spawn(async move { queue.clear().await }).join().await;
        assert_eq!(exit, Exit::die("boom"));
    }
}

#[tokio::test]
async fn shutdown_interrupts_takes_and_turns_offers_away() {
    let queue = Queue::<i32>::bounded(2);
    let batch = waiting(queue.offer_all([1, 2, 3, 4]));
    let single = waiting(queue.offer(5));
    assert_eq!(queue.poll(), Some(1));
    assert!(queue.shutdown());
    assert!(!queue.shutdown());
    assert_eq!(queue.size(), 0);
    assert_eq!(now(batch), [4]);
    assert!(!now(single));
    assert!(!queue.offer(10).await);
    assert_eq!(queue.poll(), None);

    let takes: [Pinned<()>; 4] = [
        Box::pin({
            let queue = queue.clone();
            async move {
                let _ = queue.take().await;
            }
        }),
        Box::pin({
            let queue = queue.clone();
            async move {
                let _ = queue.wait().await;
            }
        }),
        Box::pin({
            let queue = queue.clone();
            async move {
                let _ = queue.clear().await;
            }
        }),
        Box::pin({
            let mut stream = queue.stream();
            async move {
                let _ = poll_fn(|cx| Pin::new(&mut stream).poll_next(cx)).await;
            }
        }),
    ];
    for take in takes {
        assert!(interrupts(take).await);
    }
}

#[tokio::test]
async fn shutdown_interrupts_a_waiting_take() {
    let queue = Queue::<i32>::unbounded();
    let take = spawn({
        let queue = queue.clone();
        async move { queue.take().await }
    });
    yield_now().await;
    assert!(queue.shutdown());
    assert!(matches!(take.join().await, Exit::Failure { cause } if cause.is_interrupted_only()));
}

#[test]
fn shutdown_keeps_an_earlier_failure() {
    let queue = Queue::<i32, &str>::unbounded();
    queue.try_offer(1);
    queue.fail("boom");
    assert!(queue.shutdown());
    assert_eq!(now(queue.take()), Err("boom"));
    assert!(!queue.shutdown());
}

#[test]
fn poll_and_peek_never_lose_a_message() {
    let queue = Queue::<i32>::bounded(10);
    assert_eq!(queue.poll(), None);
    let peek = waiting(queue.peek());
    now(queue.offer(42));
    assert_eq!(now(peek), Ok(Some(42)));
    assert_eq!(now(queue.peek()), Ok(Some(42)));
    assert_eq!(queue.size(), 1);
    assert_eq!(queue.poll(), Some(42));
    assert_eq!(queue.poll(), None);
}

#[test]
fn without_capacity_offers_and_takes_meet() {
    let queue = Queue::<i32>::bounded(0);
    let offer = waiting(queue.offer(1));
    assert_eq!(now(queue.take()), Ok(Some(1)));
    assert!(now(offer));

    let take = waiting(queue.take());
    assert!(now(queue.offer_all([1])).is_empty());
    let mut second = waiting(queue.offer(2));
    assert_eq!(now(take), Ok(Some(1)));
    assert!(poll(second.as_mut()).is_pending());
    assert_eq!(now(queue.take()), Ok(Some(2)));
    assert!(now(second));
}

#[test]
fn without_capacity_take_all_takes_handed_over_messages_before_waiting_offers() {
    let queue = Queue::<i32>::bounded(0);
    let take = waiting(queue.take());
    let offer = waiting(queue.offer_all([1, 2]));
    assert_eq!(now(queue.take_all()), Ok(Some(vec![1])));
    assert_eq!(now(take), Ok(Some(2)));
    assert!(now(offer).is_empty());
}

#[test]
fn without_capacity_a_closing_offer_all_drains_in_order() {
    let queue = Queue::<i32>::bounded(0);
    let offer = waiting(queue.offer_all([1, 2, 3]));
    assert_eq!(now(queue.take_all()), Ok(Some(vec![1])));
    queue.end();
    assert_eq!(now(queue.clear()), Ok(vec![2]));
    assert_eq!(queue.poll(), Some(3));
    assert!(now(offer).is_empty());
    assert_eq!(now(queue.wait()), Ok(()));
}

#[test]
fn try_offer_never_waits() {
    let queue = Queue::<i32>::bounded(2);
    assert_eq!(queue.capacity(), 2);
    assert!(queue.try_offer(1));
    assert_eq!(queue.try_offer_all([2, 3]), [3]);
    assert!(!queue.try_offer(3));
    assert_eq!(now(queue.take_all()), Ok(Some(vec![1, 2])));
}

#[test]
fn a_stream_ends_with_its_queue() {
    let queue = Queue::<i32>::bounded(2);
    let mut stream = queue.stream();
    assert!(next(&mut stream).is_pending());
    let offer = waiting(queue.offer_all([1, 2, 3]));
    queue.end();
    for message in 1..=3 {
        assert_eq!(next(&mut stream), Poll::Ready(Some(Ok(message))));
    }
    assert!(now(offer).is_empty());
    assert_eq!(next(&mut stream), Poll::Ready(None));
    assert_eq!(next(&mut stream), Poll::Ready(None));
}

#[test]
fn a_stream_yields_every_message_then_the_failure_once() {
    let queue = Queue::<i32, &str>::unbounded();
    queue.try_offer_all([1, 2]);
    queue.fail("boom");
    let mut stream = queue.stream();
    assert_eq!(next(&mut stream), Poll::Ready(Some(Ok(1))));
    assert_eq!(next(&mut stream), Poll::Ready(Some(Ok(2))));
    assert_eq!(next(&mut stream), Poll::Ready(Some(Err("boom"))));
    assert_eq!(next(&mut stream), Poll::Ready(None));
}

#[tokio::test]
async fn end_with_ends_the_queue_as_its_work_ended() {
    let queue = Queue::<i32, &str>::bounded(1);
    let producer = spawn({
        let queue = queue.clone();
        async move {
            let work = async {
                queue.offer_all([1, 2, 3]).await;
                Ok(())
            };
            queue.end_with(work).await
        }
    });
    assert_eq!(queue.collect().await, Ok(vec![1, 2, 3]));
    assert_eq!(producer.join().await, Exit::succeed(true));

    let queue = Queue::<i32, &str>::unbounded();
    assert!(queue.end_with(async { Err::<(), _>("boom") }).await);
    assert!(!queue.end_with(async { Ok(()) }).await);
    assert_eq!(queue.take().await, Err("boom"));

    let queue = Queue::<i32, &str>::unbounded();
    assert!(queue.end_with::<()>(async { panic!("boom") }).await);
    let exit = spawn(async move { queue.take().await }).join().await;
    assert_eq!(exit, Exit::die(Defect::error("Error", "boom")));
}

#[tokio::test]
async fn interrupting_end_with_interrupts_takes() {
    let queue = Queue::<i32>::unbounded();
    let producer = spawn({
        let queue = queue.clone();
        async move {
            let work = std::future::pending::<Result<(), Never>>();
            queue.end_with(work).await
        }
    });
    let take = spawn({
        let queue = queue.clone();
        async move { queue.take().await }
    });
    yield_now().await;
    producer.interrupt().await;
    assert!(matches!(take.join().await, Exit::Failure { cause } if cause.is_interrupted_only()));
}

#[test]
fn a_dropped_take_leaves_no_trace() {
    let queue = Queue::<i32>::unbounded();
    drop(waiting(queue.take()));
    drop(waiting(queue.take_n(2)));
    drop(waiting(queue.peek()));
    drop(waiting(queue.wait()));
    let mut stream = queue.stream();
    assert!(next(&mut stream).is_pending());
    assert_eq!(queue.lock().waiters.len(), 1);
    drop(stream);
    assert!(queue.lock().waiters.is_empty());
    let queue = Queue::<i32>::bounded(0);
    drop(waiting(queue.offer(1)));
    assert!(queue.lock().offers.is_empty());
}

#[tokio::test]
async fn a_take_dropped_once_woken_wakes_the_next() {
    for capacity in [0, 1, usize::MAX] {
        for kind in ["take", "take_all", "peek", "stream"] {
            let queue = Queue::<i32>::bounded(capacity);
            let mut stream = queue.stream();
            let dropped: Pinned<()> = {
                let queue = queue.clone();
                match kind {
                    "take" => Box::pin(async move {
                        let _ = queue.take().await;
                    }),
                    "take_all" => Box::pin(async move {
                        let _ = queue.take_all().await;
                    }),
                    "peek" => Box::pin(async move {
                        let _ = queue.peek().await;
                    }),
                    _ => Box::pin(async move {
                        let _ = poll_fn(|cx| Pin::new(&mut stream).poll_next(cx)).await;
                    }),
                }
            };
            let dropped = waiting(dropped);
            let live = spawn({
                let queue = queue.clone();
                async move { queue.take().await }
            });
            yield_now().await;
            assert!(queue.try_offer(1));
            drop(dropped);
            let live = tokio::time::timeout(Duration::from_secs(10), live.join()).await;
            assert_eq!(live.expect(kind), Exit::succeed(Ok(Some(1))));
        }
    }
}

#[tokio::test]
async fn a_take_that_never_looks_holds_up_no_other() {
    let queue = Queue::<i32>::unbounded();
    let stuck = waiting(queue.take());
    let live = spawn({
        let queue = queue.clone();
        async move { queue.take().await }
    });
    yield_now().await;
    queue.try_offer(1);
    queue.try_offer(2);
    let live = tokio::time::timeout(Duration::from_secs(10), live.join()).await;
    assert_eq!(live.unwrap(), Exit::succeed(Ok(Some(1))));
    assert_eq!(now(stuck), Ok(Some(2)));
}

#[tokio::test]
async fn a_take_with_no_end_of_messages_lets_other_tasks_run() {
    let queue = Queue::<i32>::unbounded();
    let taking: Fiber<(), Never> = spawn({
        let queue = queue.clone();
        async move {
            loop {
                queue.try_offer(1);
                let _ = queue.take().await;
            }
        }
    });
    yield_now().await;
    let interrupted = tokio::time::timeout(Duration::from_secs(10), taking.interrupt()).await;
    assert!(interrupted.is_ok());
}

#[tokio::test]
async fn a_stream_whose_next_was_given_up_holds_up_no_take() {
    for capacity in [0, 1, usize::MAX] {
        let queue = Queue::<i32>::bounded(capacity);
        let mut stream = queue.stream();
        assert!(next(&mut stream).is_pending());
        let live = spawn({
            let queue = queue.clone();
            async move { queue.take().await }
        });
        yield_now().await;
        assert!(queue.offer(1).await);
        let live = tokio::time::timeout(Duration::from_secs(5), live.join()).await;
        let live = live.expect("the take was not woken");
        assert_eq!(live, Exit::succeed(Ok(Some(1))));
        queue.end();
        assert_eq!(next(&mut stream), Poll::Ready(None));
    }
}

/// A looping batch of 3 and a looping single take, in turns: whoever is first in line is served.
#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn a_later_take_does_not_break_up_a_batch_first_in_line() {
    /// Until every message is taken and `count` takes wait for more.
    async fn idle(queue: &Queue<i32>, count: usize) {
        let idle = async {
            loop {
                {
                    let state = queue.lock();
                    let waiting = state
                        .waiters
                        .values()
                        .filter(|waiter| waiter.waker.is_some());
                    if state.messages.is_empty() && waiting.count() == count {
                        return;
                    }
                }
                yield_now().await;
            }
        };
        let idle = tokio::time::timeout(Duration::from_secs(10), idle).await;
        idle.expect("a wakeup was lost");
    }

    let queue = Queue::<i32>::unbounded();
    let batches = spawn({
        let queue = queue.clone();
        async move {
            let mut count = 0;
            while let Ok(Some(batch)) = queue.take_n(3).await {
                assert_eq!(batch, [1, 2, 3]);
                count += 1;
            }
            count
        }
    });
    idle(&queue, 1).await;
    let singles = spawn({
        let queue = queue.clone();
        async move {
            let mut count = 0;
            while let Ok(Some(_)) = queue.take().await {
                count += 1;
            }
            count
        }
    });
    // On the worker too, whose last woken task runs first: here the single take.
    let producer = spawn(async move {
        for _ in 0..300 {
            idle(&queue, 2).await;
            queue.offer_all([1, 2, 3]).await;
        }
        idle(&queue, 2).await;
        queue.end();
    });
    assert_eq!(producer.join().await, Exit::succeed(()));
    assert_eq!(batches.join().await, Exit::succeed(150));
    assert_eq!(singles.join().await, Exit::succeed(450));
}

#[test]
fn a_batch_that_has_to_wait_its_turn_holds_back_those_behind_it() {
    let queue = Queue::<i32>::unbounded();
    let first = waiting(queue.take());
    let batch = waiting(queue.take_n(3));
    let wakes = Arc::new(Counted::default());
    let waker = Waker::from(Arc::clone(&wakes));
    let mut last = Box::pin(queue.take());
    let mut context = Context::from_waker(&waker);
    assert!(last.as_mut().poll(&mut context).is_pending());
    queue.try_offer_all([1, 2, 3]);
    assert_eq!(wakes.0.load(Ordering::SeqCst), 0);
    // The first leaves too few for the batch, so the last is next.
    assert_eq!(now(first), Ok(Some(1)));
    assert_eq!(wakes.0.load(Ordering::SeqCst), 1);
    assert_eq!(now(last), Ok(Some(2)));
    queue.try_offer_all([4, 5]);
    assert_eq!(now(batch), Ok(Some(vec![3, 4, 5])));
}

/// A value and a waker that use the queue when dropped or woken, as a user's may.
struct Uses(Queue<Uses>);

impl Drop for Uses {
    fn drop(&mut self) {
        self.0.size();
    }
}

struct Looks(Queue<i32>);

impl Wake for Looks {
    fn wake(self: Arc<Self>) {
        self.0.size();
    }
}

#[test]
fn messages_are_dropped_unlocked() {
    finishes(|| {
        let queue = Queue::sliding(1);
        now(queue.offer_all([Uses(queue.clone()), Uses(queue.clone())]));
        queue.try_offer(Uses(queue.clone()));
        queue.shutdown();
        drop(now(queue.offer_all([Uses(queue.clone())])));

        let queue = Queue::bounded(1);
        now(queue.offer(Uses(queue.clone())));
        drop(waiting(queue.offer(Uses(queue.clone()))));
        assert!(!queue.try_offer(Uses(queue.clone())));
        queue.shutdown();
        assert_eq!(queue.size(), 0);
    });
}

#[test]
fn wakers_run_unlocked() {
    finishes(|| {
        let queue = Queue::<i32>::bounded(1);
        let waker = Waker::from(Arc::new(Looks(queue.clone())));
        let mut context = Context::from_waker(&waker);
        let mut take = Box::pin(queue.take());
        assert!(take.as_mut().poll(&mut context).is_pending());
        now(queue.offer(1));
        assert_eq!(now(take), Ok(Some(1)));
        now(queue.offer(1));
        let mut offer = Box::pin(queue.offer(2));
        assert!(offer.as_mut().poll(&mut context).is_pending());
        queue.shutdown();
        assert!(!now(offer));
    });
}

/// A task that only its waker keeps alive, so dropping the waker drops its waits.
struct Task(Mutex<Option<Pinned<()>>>);

#[allow(
    clippy::manual_noop_waker,
    reason = "the waker has to own the task, which `Waker::noop` cannot"
)]
impl Wake for Task {
    fn wake(self: Arc<Self>) {}
}

#[test]
fn wakers_that_own_a_waiting_task_are_dropped_unlocked() {
    finishes(|| {
        let queue = Queue::<i32>::unbounded();
        let task = Arc::new(Task(Mutex::new(None)));
        let waker = Waker::from(Arc::clone(&task));
        let mut take = Box::pin(queue.take());
        assert!(
            take.as_mut()
                .poll(&mut Context::from_waker(&waker))
                .is_pending()
        );
        let other = queue.clone();
        *task.0.lock().unwrap() = Some(waiting(async move {
            let _ = other.take().await;
        }));
        drop((task, waker));
        // Swaps out the last waker of the task, which drops the task and its own take.
        assert!(poll(take.as_mut()).is_pending());
        assert_eq!(queue.lock().waiters.len(), 1);
    });
}

/// Producers and consumers on several threads, dropping waits all the time: every message whose
/// offer was accepted is taken once, and no wakeup is lost.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn threads_that_drop_their_waits_lose_nothing() {
    const PRODUCERS: usize = 4;
    const MESSAGES: usize = 3_000;
    for capacity in [0, 1, 3, usize::MAX] {
        let queue = Queue::<usize>::bounded(capacity);
        let consumers: Vec<_> = (0..4)
            .map(|consumer| {
                let queue = queue.clone();
                tokio::spawn(async move {
                    let mut taken = Vec::new();
                    let mut round = consumer;
                    loop {
                        round += 1;
                        let batch: Pinned<Result<Option<Vec<usize>>, Never>> = {
                            let queue = queue.clone();
                            match round % 3 {
                                0 => Box::pin(async move { queue.take_all().await }),
                                1 => Box::pin(async move { queue.take_between(2, 3).await }),
                                _ => Box::pin(async move {
                                    Ok(queue.take().await?.map(|message| vec![message]))
                                }),
                            }
                        };
                        tokio::select! {
                            biased;
                            Ok(batch) = batch => match batch {
                                Some(batch) => taken.extend(batch),
                                None => return taken,
                            },
                            // Only some rounds give up, so a lost wakeup would hang the others.
                            _ = yield_now(), if round % 5 == 0 => {}
                        }
                    }
                })
            })
            .collect();
        let producers: Vec<_> = (0..PRODUCERS)
            .map(|producer| {
                let queue = queue.clone();
                tokio::spawn(async move {
                    let (mut accepted, mut unsure) = (Vec::new(), Vec::new());
                    for at in 0..MESSAGES {
                        let message = producer * MESSAGES + at;
                        tokio::select! {
                            biased;
                            took = queue.offer(message) => {
                                assert!(took);
                                accepted.push(message);
                            }
                            _ = yield_now(), if at % 7 == 0 => unsure.push(message),
                        }
                    }
                    (accepted, unsure)
                })
            })
            .collect();
        let run = async {
            let (mut accepted, mut unsure) = (BTreeSet::new(), BTreeSet::new());
            for producer in producers {
                let (sure, maybe) = producer.await.unwrap();
                accepted.extend(sure);
                unsure.extend(maybe);
            }
            queue.end();
            let mut taken = Vec::new();
            for consumer in consumers {
                taken.extend(consumer.await.unwrap());
            }
            (accepted, unsure, taken)
        };
        let run = tokio::time::timeout(Duration::from_secs(60), run).await;
        let (accepted, unsure, taken) = run.expect("a wakeup was lost");
        let unique: BTreeSet<_> = taken.iter().copied().collect();
        assert_eq!(unique.len(), taken.len(), "a message was taken twice");
        assert!(accepted.is_subset(&unique), "a message was lost");
        assert!(
            unique
                .iter()
                .all(|m| accepted.contains(m) || unsure.contains(m))
        );
        assert!(queue.lock().waiters.is_empty() && queue.lock().offers.is_empty());
    }
}
