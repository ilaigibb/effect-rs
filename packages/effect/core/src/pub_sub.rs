//! `effect/PubSub`: messages published to every subscriber.

use std::collections::{HashMap, VecDeque};
use std::future::poll_fn;
use std::ops::{Deref, DerefMut};
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::task::{Context, Poll, Waker};

use futures_core::Stream;

/// How many messages a bounded [`PubSub`] holds, and how many of the last ones it replays to each
/// new subscriber. A plain number is a capacity with no replay, as in Effect, and `usize::MAX`
/// is unbounded, as Effect's `Infinity`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Capacity {
    pub capacity: usize,
    pub replay: usize,
}

impl From<usize> for Capacity {
    fn from(capacity: usize) -> Self {
        Self {
            capacity,
            replay: 0,
        }
    }
}

/// Effect's `PubSub`: every message published reaches every subscriber subscribed when it was
/// published, in order. What happens when a bounded one is full is its strategy:
/// [`bounded`](Self::bounded) waits for room, [`dropping`](Self::dropping) drops the new message
/// and [`sliding`](Self::sliding) drops the oldest.
///
/// A [`Subscription`] is Effect's scoped `subscribe`: dropping it unsubscribes. It is also
/// Effect's `Stream.fromSubscription`, ending when the PubSub shuts down. A take on a shut down
/// PubSub interrupts the caller's fiber, as Effect's does. Clones share one PubSub.
pub struct PubSub<A> {
    shared: Arc<Mutex<State<A>>>,
}

impl<A> Clone for PubSub<A> {
    fn clone(&self) -> Self {
        Self {
            shared: Arc::clone(&self.shared),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Strategy {
    BackPressure,
    Dropping,
    Sliding,
}

struct State<A> {
    atomic: Atomic<A>,
    strategy: Strategy,
    subscriptions: HashMap<u64, Subscriber<A>>,
    next_id: u64,
    /// The back pressure strategy's waiting publishes, each message with its publish's id.
    publishers: VecDeque<Publisher<A>>,
    /// How each finished waiting publish ended: published, or turned away by `end`.
    outcomes: HashMap<u64, bool>,
    publisher_wakers: HashMap<u64, Waker>,
    shutdown: bool,
    /// Each waiting `await_shutdown`, by its id.
    shutdown_wakers: HashMap<u64, Waker>,
    ended: Option<A>,
    /// Tasks to wake once the lock is released, so a waker may use the PubSub.
    wakes: Vec<Waker>,
}

struct Publisher<A> {
    value: A,
    id: u64,
    last: bool,
}

/// The id of a subscription's stream among its takes: one registration, kept until it is served
/// or the subscription is dropped.
const STREAM: u64 = 0;

struct Subscriber<A> {
    cursor: u64,
    replay: ReplayWindow<A>,
    /// Messages handed to a take that was dropped before it took them, by their index, so they
    /// go out again first and in order.
    returned: VecDeque<(u64, A)>,
    /// Waiting takes, oldest first, as Effect's pollers. A take that finds others waiting joins
    /// the queue rather than taking a message they were promised.
    pollers: VecDeque<u64>,
    takes: HashMap<u64, Take<A>>,
}

/// A waiting take: its task, and the message handed to it once there is one.
struct Take<A> {
    waker: Waker,
    message: Option<(u64, A)>,
}

impl<A: Clone> Subscriber<A> {
    /// The next message no take was handed: one a dropped take gave back, then the PubSub's.
    fn next(&mut self, atomic: &mut Atomic<A>) -> Option<(u64, A)> {
        self.returned.pop_front().or_else(|| {
            let index = self.cursor.max(atomic.subscribers_index);
            atomic.poll(&mut self.cursor).map(|value| (index, value))
        })
    }

    /// Gives back the message of a take dropped before it took it.
    fn give_back(&mut self, message: (u64, A)) {
        let at = self
            .returned
            .partition_point(|(index, _)| *index < message.0);
        self.returned.insert(at, message);
    }

    fn wakers(&mut self) -> impl Iterator<Item = Waker> + '_ {
        self.pollers.clear();
        self.takes.drain().map(|(_, take)| take.waker)
    }
}

impl<A: Clone> State<A> {
    fn closed(&self) -> bool {
        self.shutdown || self.ended.is_some()
    }

    /// Hands messages to waiting takes, oldest first, and lets waiting publishers in, until
    /// neither moves. A message handed to a take is its own: no later take gets it.
    fn deliver(&mut self) {
        loop {
            for subscriber in self.subscriptions.values_mut() {
                while let Some(&id) = subscriber.pollers.front() {
                    let Some(message) = subscriber.next(&mut self.atomic) else {
                        break;
                    };
                    subscriber.pollers.pop_front();
                    if let Some(take) = subscriber.takes.get_mut(&id) {
                        take.message = Some(message);
                        self.wakes.push(take.waker.clone());
                    }
                }
            }
            if !self.on_empty_space() {
                return;
            }
        }
    }

    /// The back pressure strategy's `onPubSubEmptySpace`: moves waiting publishers' messages in
    /// while there is room, and answers whether it moved any.
    fn on_empty_space(&mut self) -> bool {
        let mut moved = false;
        while self.strategy == Strategy::BackPressure && !self.atomic.is_full() {
            let Some(Publisher { value, id, last }) = self.publishers.pop_front() else {
                break;
            };
            self.atomic.publish(value);
            moved = true;
            if last {
                self.finish(id, true);
            }
        }
        moved
    }

    fn finish(&mut self, id: u64, published: bool) {
        self.outcomes.insert(id, published);
        if let Some(waker) = self.publisher_wakers.remove(&id) {
            self.wakes.push(waker);
        }
    }

    fn wake_subscribers(&mut self) {
        for subscriber in self.subscriptions.values() {
            let wakers = subscriber.takes.values().map(|take| take.waker.clone());
            self.wakes.extend(wakers);
        }
    }

    fn unsubscribe(&mut self, id: u64) {
        if let Some(mut subscriber) = self.subscriptions.remove(&id) {
            self.atomic.unsubscribe(subscriber.cursor);
            self.wakes.extend(subscriber.wakers());
            self.deliver();
        }
    }

    /// Ends a take's wait: a message handed to it goes back to the next take.
    fn cancel(&mut self, subscription: u64, id: u64) {
        let Some(subscriber) = self.subscriptions.get_mut(&subscription) else {
            return;
        };
        let Some(take) = subscriber.takes.remove(&id) else {
            return;
        };
        subscriber.pollers.retain(|poller| *poller != id);
        if let Some(message) = take.message {
            subscriber.give_back(message);
            self.deliver();
        }
    }
}

/// The PubSub's state, locked. Wakes what the state queued only after unlocking, so a woken
/// task, or a waker that looks at the PubSub, never meets the lock held.
struct Locked<'a, A> {
    guard: Option<MutexGuard<'a, State<A>>>,
}

impl<A> Deref for Locked<'_, A> {
    type Target = State<A>;

    fn deref(&self) -> &State<A> {
        self.guard.as_ref().expect("locked until dropped")
    }
}

impl<A> DerefMut for Locked<'_, A> {
    fn deref_mut(&mut self) -> &mut State<A> {
        self.guard.as_mut().expect("locked until dropped")
    }
}

impl<A> Drop for Locked<'_, A> {
    fn drop(&mut self) {
        let wakes = self
            .guard
            .as_mut()
            .map(|state| std::mem::take(&mut state.wakes))
            .unwrap_or_default();
        drop(self.guard.take());
        wakes.into_iter().for_each(Waker::wake);
    }
}

impl<A> PubSub<A> {
    fn lock(&self) -> Locked<'_, A> {
        // A panic while locked leaves the state as it got; Effect has no poisoning either.
        let guard = self
            .shared
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        Locked { guard: Some(guard) }
    }
}

impl<A: Clone + Send + 'static> PubSub<A> {
    fn make(capacity: Capacity, strategy: Strategy) -> Self {
        let Capacity { capacity, replay } = capacity;
        assert!(capacity > 0, "Cannot construct PubSub with capacity of 0");
        let capacity = (capacity != usize::MAX).then_some(capacity);
        Self {
            shared: Arc::new(Mutex::new(State {
                atomic: Atomic::new(capacity, replay),
                strategy,
                subscriptions: HashMap::new(),
                next_id: 0,
                publishers: VecDeque::new(),
                outcomes: HashMap::new(),
                publisher_wakers: HashMap::new(),
                shutdown: false,
                shutdown_wakers: HashMap::new(),
                ended: None,
                wakes: Vec::new(),
            })),
        }
    }

    /// `PubSub.bounded`: a publish waits until every subscriber has room.
    pub fn bounded(capacity: impl Into<Capacity>) -> Self {
        Self::make(capacity.into(), Strategy::BackPressure)
    }

    /// `PubSub.dropping`: a publish to a full PubSub is dropped and answers `false`.
    pub fn dropping(capacity: impl Into<Capacity>) -> Self {
        Self::make(capacity.into(), Strategy::Dropping)
    }

    /// `PubSub.sliding`: a publish to a full PubSub drops the oldest message to make room.
    pub fn sliding(capacity: impl Into<Capacity>) -> Self {
        Self::make(capacity.into(), Strategy::Sliding)
    }

    /// `PubSub.unbounded`.
    pub fn unbounded() -> Self {
        Self::unbounded_replay(0)
    }

    /// `PubSub.unbounded({ replay })`: each new subscriber gets the last `replay` messages first.
    pub fn unbounded_replay(replay: usize) -> Self {
        Self::make(
            Capacity {
                capacity: usize::MAX,
                replay,
            },
            Strategy::Dropping,
        )
    }

    /// `PubSub.capacity`: `usize::MAX` when unbounded.
    pub fn capacity(&self) -> usize {
        self.lock().atomic.capacity.unwrap_or(usize::MAX)
    }

    /// `PubSub.size`: the messages some subscriber has yet to take, `0` once shut down.
    pub fn size(&self) -> usize {
        let state = self.lock();
        if state.shutdown {
            0
        } else {
            state.atomic.slots.len()
        }
    }

    /// `PubSub.isFull`.
    pub fn is_full(&self) -> bool {
        self.size() == self.capacity()
    }

    /// `PubSub.isEmpty`.
    pub fn is_empty(&self) -> bool {
        self.size() == 0
    }

    /// `PubSub.publish`: answers whether the message was published. A full bounded PubSub waits
    /// for room; dropping the wait leaves nothing behind. It interrupts the caller if the PubSub
    /// shuts down meanwhile.
    pub async fn publish(&self, value: A) -> bool {
        self.publish_all([value]).await
    }

    /// `PubSub.publishAll`. A closed PubSub leaves `values` unread; otherwise they are read
    /// before the PubSub is locked, so reading them may use it.
    pub async fn publish_all(&self, values: impl IntoIterator<Item = A>) -> bool {
        if self.lock().closed() {
            return false;
        }
        let values: Vec<A> = values.into_iter().collect();
        let id = {
            let mut state = self.lock();
            if state.closed() {
                return false;
            }
            let surplus = state.atomic.publish_all(values);
            state.deliver();
            if surplus.is_empty() {
                return true;
            }
            match state.strategy {
                Strategy::Dropping => return false,
                Strategy::Sliding => {
                    for value in surplus {
                        state.atomic.slide();
                        state.atomic.publish(value);
                    }
                    state.deliver();
                    return true;
                }
                Strategy::BackPressure => {
                    let id = state.next_id;
                    state.next_id += 1;
                    let count = surplus.len();
                    state.publishers.extend(surplus.into_iter().enumerate().map(
                        |(index, value)| Publisher {
                            value,
                            id,
                            last: index + 1 == count,
                        },
                    ));
                    state.deliver();
                    if let Some(published) = state.outcomes.remove(&id) {
                        return published;
                    }
                    id
                }
            }
        };
        let waiting = Waiting { pubsub: self, id };
        let outcome = poll_fn(|context| {
            let mut state = self.lock();
            if let Some(published) = state.outcomes.remove(&id) {
                return Poll::Ready(Some(published));
            }
            if state.shutdown {
                return Poll::Ready(None);
            }
            state.publisher_wakers.insert(id, context.waker().clone());
            Poll::Pending
        })
        .await;
        drop(waiting);
        match outcome {
            Some(published) => published,
            None => match crate::interrupt().await {},
        }
    }

    /// `PubSub.publishUnsafe`: publishes only if there is room now, whatever the strategy.
    pub fn try_publish(&self, value: A) -> bool {
        let mut state = self.lock();
        if state.closed() || !state.atomic.publish(value) {
            return false;
        }
        state.deliver();
        true
    }

    /// `PubSub.end`: no more messages. Each subscriber takes what it has, then `value` on every
    /// take after. Waiting publishes answer `false`. Answers whether this call ended it.
    pub fn end(&self, value: A) -> bool {
        let mut state = self.lock();
        if state.closed() {
            return false;
        }
        state.ended = Some(value);
        let publishers = std::mem::take(&mut state.publishers);
        for publisher in publishers {
            if publisher.last {
                state.finish(publisher.id, false);
            }
        }
        state.wake_subscribers();
        true
    }

    /// `PubSub.shutdown`: unsubscribes everyone and interrupts every waiting take and publish.
    pub fn shutdown(&self) {
        let mut guard = self.lock();
        let state = &mut *guard;
        if state.shutdown {
            return;
        }
        state.shutdown = true;
        for mut subscriber in std::mem::take(&mut state.subscriptions).into_values() {
            state.atomic.unsubscribe(subscriber.cursor);
            state.wakes.extend(subscriber.wakers());
        }
        state.publishers.clear();
        state
            .wakes
            .extend(state.publisher_wakers.drain().map(|(_, waker)| waker));
        state
            .wakes
            .extend(state.shutdown_wakers.drain().map(|(_, waker)| waker));
    }

    /// `PubSub.isShutdown`.
    pub fn is_shutdown(&self) -> bool {
        self.lock().shutdown
    }

    /// `PubSub.awaitShutdown`.
    pub async fn await_shutdown(&self) {
        let id = {
            let mut state = self.lock();
            state.next_id += 1;
            state.next_id - 1
        };
        let _waiting = AwaitingShutdown { pubsub: self, id };
        poll_fn(|context| {
            let mut state = self.lock();
            if state.shutdown {
                return Poll::Ready(());
            }
            state.shutdown_wakers.insert(id, context.waker().clone());
            Poll::Pending
        })
        .await
    }

    /// `PubSub.subscribe`: every message published from now on, after the replayed ones.
    pub fn subscribe(&self) -> Subscription<A> {
        let mut state = self.lock();
        let id = state.next_id;
        state.next_id += 1;
        if !state.shutdown {
            let subscriber = Subscriber {
                replay: state.atomic.replay_window(),
                cursor: state.atomic.subscribe(),
                returned: VecDeque::new(),
                pollers: VecDeque::new(),
                takes: HashMap::new(),
            };
            state.subscriptions.insert(id, subscriber);
        }
        Subscription {
            pubsub: self.clone(),
            id,
            next_take: AtomicU64::new(STREAM + 1),
        }
    }
}

/// A waiting publish; dropping it takes back the messages it has not published.
struct Waiting<'a, A> {
    pubsub: &'a PubSub<A>,
    id: u64,
}

impl<A> Drop for Waiting<'_, A> {
    fn drop(&mut self) {
        let mut state = self.pubsub.lock();
        state.publishers.retain(|publisher| publisher.id != self.id);
        state.outcomes.remove(&self.id);
        state.publisher_wakers.remove(&self.id);
    }
}

/// A waiting `await_shutdown`; dropping it forgets its task.
struct AwaitingShutdown<'a, A> {
    pubsub: &'a PubSub<A>,
    id: u64,
}

impl<A> Drop for AwaitingShutdown<'_, A> {
    fn drop(&mut self) {
        self.pubsub.lock().shutdown_wakers.remove(&self.id);
    }
}

/// A subscription to a [`PubSub`], until dropped. As a `Stream`, it is Effect's
/// `Stream.fromSubscription`: each message, ending when the PubSub shuts down.
pub struct Subscription<A: Clone> {
    pubsub: PubSub<A>,
    id: u64,
    /// The id the next take waits under; [`STREAM`] is the stream's.
    next_take: AtomicU64,
}

impl<A: Clone> Drop for Subscription<A> {
    fn drop(&mut self) {
        self.pubsub.lock().unsubscribe(self.id);
    }
}

/// A take of `subscription` waiting as `id`; dropping it before it took its message gives the
/// message back.
struct Taking<'a, A: Clone> {
    subscription: &'a Subscription<A>,
    id: u64,
    done: bool,
}

impl<A: Clone> Drop for Taking<'_, A> {
    fn drop(&mut self) {
        if !self.done {
            let subscription = self.subscription;
            subscription.pubsub.lock().cancel(subscription.id, self.id);
        }
    }
}

impl<A: Clone + Send + 'static> Subscription<A> {
    /// The next message for the take waiting as `id`: one handed to it, or, with no take waiting
    /// before it, one there is now. `None` once unsubscribed by a shutdown.
    fn poll_take(&self, id: u64, context: &mut Context<'_>) -> Poll<Option<A>> {
        let mut guard = self.pubsub.lock();
        let state = &mut *guard;
        let Some(subscriber) = state.subscriptions.get_mut(&self.id) else {
            return Poll::Ready(None);
        };
        if let Some(take) = subscriber.takes.get_mut(&id) {
            if let Some((_, value)) = take.message.take() {
                subscriber.takes.remove(&id);
                return Poll::Ready(Some(value));
            }
            if let Some(end) = &state.ended {
                subscriber.takes.remove(&id);
                subscriber.pollers.retain(|poller| *poller != id);
                return Poll::Ready(Some(end.clone()));
            }
            take.waker.clone_from(context.waker());
            return Poll::Pending;
        }
        if let Some(value) = subscriber.replay.take(state.atomic.replay.as_ref()) {
            return Poll::Ready(Some(value));
        }
        if subscriber.pollers.is_empty()
            && let Some((_, value)) = subscriber.next(&mut state.atomic)
        {
            state.deliver();
            return Poll::Ready(Some(value));
        }
        if let Some(end) = &state.ended {
            return Poll::Ready(Some(end.clone()));
        }
        subscriber.pollers.push_back(id);
        subscriber.takes.insert(
            id,
            Take {
                waker: context.waker().clone(),
                message: None,
            },
        );
        Poll::Pending
    }

    /// The next message, or `None` once unsubscribed, waiting as a take that a drop cancels.
    async fn wait(&self) -> Option<A> {
        let id = self.next_take.fetch_add(1, Ordering::Relaxed);
        let mut taking = Taking {
            subscription: self,
            id,
            done: false,
        };
        poll_fn(|context| {
            let taken = self.poll_take(id, context);
            taking.done = taken.is_ready();
            taken
        })
        .await
    }

    /// Up to `max` messages there are now, replayed ones first, or `None` once unsubscribed.
    /// None while other takes wait for theirs.
    fn take_now(&self, max: usize) -> Option<Vec<A>> {
        let mut guard = self.pubsub.lock();
        let state = &mut *guard;
        let subscriber = state.subscriptions.get_mut(&self.id)?;
        let mut taken = Vec::new();
        while taken.len() < max {
            match subscriber.replay.take(state.atomic.replay.as_ref()) {
                Some(value) => taken.push(value),
                None => break,
            }
        }
        while taken.len() < max && subscriber.pollers.is_empty() {
            match subscriber.next(&mut state.atomic) {
                Some((_, value)) => taken.push(value),
                None => break,
            }
        }
        state.deliver();
        Some(taken)
    }

    /// `PubSub.take`: the next message, waiting for one.
    pub async fn take(&self) -> A {
        match self.wait().await {
            Some(value) => value,
            None => match crate::interrupt().await {},
        }
    }

    /// `PubSub.takeAll`: every message there is, waiting for at least one.
    pub async fn take_all(&self) -> Vec<A> {
        let taken = match self.take_now(usize::MAX) {
            Some(taken) if taken.is_empty() => match self.wait().await {
                Some(first) => self.take_now(usize::MAX).map(|rest| {
                    let mut taken = vec![first];
                    taken.extend(rest);
                    taken
                }),
                None => None,
            },
            taken => taken,
        };
        match taken {
            Some(taken) => taken,
            None => match crate::interrupt().await {},
        }
    }

    /// `PubSub.takeUpTo`: at most `max` of the messages there are now, without waiting.
    pub async fn take_up_to(&self, max: usize) -> Vec<A> {
        match self.take_now(max) {
            Some(taken) => taken,
            None => match crate::interrupt().await {},
        }
    }

    /// `PubSub.takeBetween`: at least `min` messages, waiting for them, and at most `max`.
    pub async fn take_between(&self, min: usize, max: usize) -> Vec<A> {
        let (mut min, mut max) = (min, max);
        let mut taken = Vec::new();
        while max >= min {
            let now = self.take_up_to(max).await;
            let count = now.len();
            taken.extend(now);
            if count >= min {
                break;
            }
            taken.push(self.take().await);
            if min - count == 1 {
                break;
            }
            min -= count + 1;
            max -= count + 1;
        }
        taken
    }

    /// `PubSub.remaining`: the messages waiting for this subscriber that no take was handed.
    pub async fn remaining(&self) -> usize {
        let remaining = {
            let state = self.pubsub.lock();
            state.subscriptions.get(&self.id).map(|subscriber| {
                subscriber.replay.values.len()
                    + subscriber.returned.len()
                    + state.atomic.size_from(subscriber.cursor)
            })
        };
        match remaining {
            Some(remaining) => remaining,
            None => match crate::interrupt().await {},
        }
    }
}

impl<A: Clone + Send + 'static> Stream for Subscription<A> {
    type Item = A;

    fn poll_next(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Option<A>> {
        self.poll_take(STREAM, context)
    }
}

/// Effect's atomic PubSubs in one: a queue of messages each counting the subscribers yet to take
/// it, at most `capacity` long. A message is kept only while a subscriber has yet to take it.
struct Atomic<A> {
    capacity: Option<usize>,
    slots: VecDeque<Slot<A>>,
    /// The index the next message gets.
    publisher_index: u64,
    /// The index of the first message in `slots`.
    subscribers_index: u64,
    subscriber_count: usize,
    replay: Option<ReplayBuffer<A>>,
}

struct Slot<A> {
    value: A,
    subscribers: usize,
    replay_index: Option<u64>,
}

impl<A: Clone> Atomic<A> {
    fn new(capacity: Option<usize>, replay: usize) -> Self {
        Self {
            capacity,
            slots: VecDeque::new(),
            publisher_index: 0,
            subscribers_index: 0,
            subscriber_count: 0,
            replay: (replay > 0).then(|| ReplayBuffer::new(replay)),
        }
    }

    fn is_full(&self) -> bool {
        self.capacity
            .is_some_and(|capacity| self.slots.len() >= capacity)
    }

    fn publish(&mut self, value: A) -> bool {
        if self.is_full() {
            return false;
        }
        if self.subscriber_count == 0 {
            if let Some(replay) = &mut self.replay {
                replay.offer(value);
            }
            return true;
        }
        let replay_index = self
            .replay
            .as_mut()
            .map(|replay| replay.offer(value.clone()));
        self.slots.push_back(Slot {
            value,
            subscribers: self.subscriber_count,
            replay_index,
        });
        self.publisher_index += 1;
        true
    }

    /// Publishes while there is room, and answers the rest.
    fn publish_all(&mut self, values: impl IntoIterator<Item = A>) -> Vec<A> {
        let mut values = values.into_iter();
        while !self.is_full() {
            match values.next() {
                Some(value) => self.publish(value),
                None => return Vec::new(),
            };
        }
        values.collect()
    }

    /// Drops the oldest message.
    fn slide(&mut self) {
        if let Some(slot) = self.slots.pop_front() {
            self.subscribers_index += 1;
            if let (Some(replay), Some(index)) = (&mut self.replay, slot.replay_index) {
                replay.slide(slot.value, index);
            }
        }
    }

    /// A new subscriber's cursor.
    fn subscribe(&mut self) -> u64 {
        self.subscriber_count += 1;
        self.publisher_index
    }

    fn replay_window(&self) -> ReplayWindow<A> {
        self.replay
            .as_ref()
            .map_or_else(ReplayWindow::empty, ReplayBuffer::window)
    }

    fn size_from(&self, cursor: u64) -> usize {
        (self.publisher_index - cursor.max(self.subscribers_index)) as usize
    }

    fn poll(&mut self, cursor: &mut u64) -> Option<A> {
        *cursor = (*cursor).max(self.subscribers_index);
        if *cursor == self.publisher_index {
            return None;
        }
        let offset = (*cursor - self.subscribers_index) as usize;
        *cursor += 1;
        let slot = &mut self.slots[offset];
        slot.subscribers -= 1;
        if slot.subscribers > 0 {
            return Some(slot.value.clone());
        }
        // Every subscriber counted on a message takes the ones before it first.
        debug_assert_eq!(offset, 0);
        self.subscribers_index += 1;
        self.slots.pop_front().map(|slot| slot.value)
    }

    fn unsubscribe(&mut self, cursor: u64) {
        self.subscriber_count -= 1;
        let from = (cursor.max(self.subscribers_index) - self.subscribers_index) as usize;
        for slot in self.slots.range_mut(from..) {
            slot.subscribers -= 1;
        }
        while self.slots.front().is_some_and(|slot| slot.subscribers == 0) {
            self.slots.pop_front();
            self.subscribers_index += 1;
        }
    }
}

/// The last `capacity` messages published, for new subscribers, and the messages a sliding
/// PubSub dropped, so a replay window that still holds older ones swaps them for these.
struct ReplayBuffer<A> {
    capacity: usize,
    values: VecDeque<(A, u64)>,
    slides: Vec<Option<(A, u64)>>,
    slide_count: u64,
    publisher_index: u64,
}

impl<A: Clone> ReplayBuffer<A> {
    fn new(capacity: usize) -> Self {
        Self {
            capacity,
            values: VecDeque::with_capacity(capacity),
            slides: std::iter::repeat_with(|| None).take(capacity).collect(),
            slide_count: 0,
            publisher_index: 0,
        }
    }

    fn offer(&mut self, value: A) -> u64 {
        let index = self.publisher_index;
        self.publisher_index += 1;
        if self.values.len() == self.capacity {
            self.values.pop_front();
        }
        self.values.push_back((value, index));
        index
    }

    fn slide(&mut self, value: A, index: u64) {
        let at = (self.slide_count % self.capacity as u64) as usize;
        self.slides[at] = Some((value, index));
        self.slide_count += 1;
    }

    fn window(&self) -> ReplayWindow<A> {
        ReplayWindow {
            values: self.values.iter().map(|(value, _)| value.clone()).collect(),
            newest: self.values.back().map(|(_, index)| *index),
            slide_count: self.slide_count,
        }
    }
}

/// What one subscriber has yet to take of the replay buffer as it was when it subscribed.
struct ReplayWindow<A> {
    values: VecDeque<A>,
    newest: Option<u64>,
    slide_count: u64,
}

impl<A: Clone> ReplayWindow<A> {
    fn empty() -> Self {
        Self {
            values: VecDeque::new(),
            newest: None,
            slide_count: 0,
        }
    }

    fn take(&mut self, buffer: Option<&ReplayBuffer<A>>) -> Option<A> {
        if self.values.is_empty() {
            return None;
        }
        if let Some(buffer) = buffer {
            self.sync(buffer);
        }
        let value = self.values.pop_front();
        if self.values.is_empty() {
            self.values = VecDeque::new();
        }
        value
    }

    /// Swaps the oldest messages for the newer ones slid out of the PubSub before this
    /// subscriber could take them, keeping the window as long.
    fn sync(&mut self, buffer: &ReplayBuffer<A>) {
        let slides = buffer.slide_count - self.slide_count;
        if slides == 0 {
            return;
        }
        let count = slides.min(buffer.capacity as u64);
        let start = buffer.slide_count - count;
        for at in start..buffer.slide_count {
            let slid = &buffer.slides[(at % buffer.capacity as u64) as usize];
            if let Some((value, index)) = slid
                && self.newest.is_none_or(|newest| *index > newest)
            {
                self.values.pop_front();
                self.values.push_back(value.clone());
                self.newest = Some(*index);
            }
        }
        self.slide_count = buffer.slide_count;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn poll_all<A: Clone>(atomic: &mut Atomic<A>, cursor: &mut u64) -> Vec<A> {
        std::iter::from_fn(|| atomic.poll(cursor)).collect()
    }

    #[test]
    fn an_await_shutdown_keeps_one_waker_until_dropped() {
        let pubsub = PubSub::<i32>::unbounded();
        let mut waiting = Box::pin(pubsub.await_shutdown());
        let mut context = std::task::Context::from_waker(std::task::Waker::noop());
        for _ in 0..3 {
            assert!(waiting.as_mut().poll(&mut context).is_pending());
        }
        assert_eq!(pubsub.lock().shutdown_wakers.len(), 1);
        drop(waiting);
        assert!(pubsub.lock().shutdown_wakers.is_empty());
    }

    #[test]
    fn publishes_after_a_capacity_one_subscriber_unsubscribes_from_a_slid_message() {
        let mut atomic = Atomic::new(Some(1), 0);
        let cursor = atomic.subscribe();
        atomic.publish(1);
        atomic.slide();
        atomic.unsubscribe(cursor);

        let mut next = atomic.subscribe();
        assert!(atomic.publish(2));
        assert_eq!(atomic.slots.len(), 1);
        assert_eq!(poll_all(&mut atomic, &mut next), [2]);
    }

    #[test]
    fn replay_preserves_order_across_multiple_slides() {
        let mut atomic = Atomic::new(Some(4), 3);
        atomic.publish_all([1, 2, 3, 4, 5]);
        let mut cursor = atomic.subscribe();
        let mut window = atomic.replay_window();
        atomic.publish_all([6, 7, 8, 9]);
        for value in [10, 11, 12] {
            atomic.slide();
            atomic.publish(value);
        }

        let replayed: Vec<_> = std::iter::from_fn(|| window.take(atomic.replay.as_ref())).collect();
        assert_eq!(replayed, [6, 7, 8]);
        assert_eq!(poll_all(&mut atomic, &mut cursor), [9, 10, 11, 12]);
    }

    #[test]
    fn a_drained_replay_window_keeps_nothing_published_after() {
        let mut atomic = Atomic::new(None, 1);
        atomic.publish(1);
        let mut window = atomic.replay_window();
        assert_eq!(window.take(atomic.replay.as_ref()), Some(1));
        atomic.publish(2);
        atomic.publish(3);
        assert_eq!(window.take(atomic.replay.as_ref()), None);
    }
}
