//! `effect/Queue`: messages that each go to one of those who take them.

use std::collections::{BTreeMap, VecDeque};
use std::future::{Future, poll_fn};
use std::mem;
use std::pin::{Pin, pin};
use std::sync::{Arc, Mutex, MutexGuard};
use std::task::{Context, Poll, Waker, ready};

use futures_core::Stream;
use tokio::task::coop::cooperative;

use crate::cause::fail_cause;
use crate::fiber::on_exit;
use crate::{Cause, Exit, Never};

/// Effect's `Queue`: each message offered goes to one take, in order, whoever takes first. What
/// happens to an offer that finds a bounded one full is its strategy: [`bounded`](Self::bounded)
/// waits for room, [`dropping`](Self::dropping) turns the new message away and
/// [`sliding`](Self::sliding) drops the oldest. With a capacity of 0, an offer waits for its take.
/// Then [`take_all`](Self::take_all) and [`clear`](Self::clear) answer one waiting message, and a
/// waiting [`peek`](Self::peek) lets one in.
///
/// It ends only when told to. [`end`](Self::end) and [`fail`](Self::fail) refuse new messages and
/// let the ones already offered be taken; then every take answers `Ok(None)`, or `Err`. After a
/// [`shutdown`](Self::shutdown), which drops them, or an [`interrupt`](Self::interrupt), a take
/// interrupts the caller's fiber. Outside a [`Fiber`](crate::Fiber) nothing can be interrupted, so
/// there it waits forever.
///
/// Clones share one queue, for producers and consumers alike. Dropping a wait is always safe: a
/// take has taken nothing, and an offer withdraws the messages not yet let in. A take woken for
/// messages holds them back from later takes until it is polled or dropped; a
/// [`stream`](Self::stream) holds back none.
///
/// ```ignore
/// use rsfx::{Fiber, Never, Queue};
///
/// let jobs: Queue<Job> = Queue::bounded(16);
/// let producer = Fiber::<bool, Never>::spawn({
///     let jobs = jobs.clone();
///     async move { Ok(jobs.end_with(find_jobs(&jobs)).await) }
/// });
/// // In a fiber too, so that interrupting the producer ends this loop.
/// while let Ok(Some(job)) = jobs.take().await {
///     run(job).await;
/// }
/// ```
pub struct Queue<A, E = Never> {
    shared: Arc<Mutex<State<A, E>>>,
}

impl<A, E> Clone for Queue<A, E> {
    fn clone(&self) -> Self {
        Self {
            shared: Arc::clone(&self.shared),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Strategy {
    Suspend,
    Dropping,
    Sliding,
}

struct State<A, E> {
    capacity: usize,
    strategy: Strategy,
    messages: VecDeque<A>,
    /// The waiting offers, oldest first. A shutdown leaves them here for their tasks to collect.
    offers: BTreeMap<u64, Offer<A>>,
    /// The waiting takes, oldest first.
    waiters: BTreeMap<u64, Waiter>,
    next_id: u64,
    /// Set once the queue refuses messages, to what a take answers when none are left.
    ending: Option<Ending<E>>,
    /// Whether it ended and none are left.
    done: bool,
    /// Tasks to wake once the lock is released, so a waker may use the queue.
    wakes: Vec<Waker>,
}

struct Offer<A> {
    messages: VecDeque<A>,
    waker: Option<Waker>,
}

/// A woken waiter has no waker and stays until its task looks again. The messages stay in the
/// queue meanwhile, so dropping it loses none and wakes the next.
struct Waiter {
    needs: Needs,
    waker: Option<Waker>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Needs {
    /// At least this many messages, to take them.
    Take(usize),
    /// A message, for a stream, which may be kept long after its `next` was given up.
    Next,
    /// A message, to look at it.
    Peek,
    /// The queue to be done.
    Done,
}

enum Ending<E> {
    Ended,
    Failed(Arc<Cause<E>>),
}

impl<E> Clone for Ending<E> {
    fn clone(&self) -> Self {
        match self {
            Self::Ended => Self::Ended,
            Self::Failed(cause) => Self::Failed(Arc::clone(cause)),
        }
    }
}

impl<E: Clone> Ending<E> {
    /// Ends a take: `None` when the queue ended, and its failure otherwise.
    async fn answer<T>(self) -> Result<Option<T>, E> {
        match self {
            Self::Ended => Ok(None),
            Self::Failed(cause) => fail_cause(Arc::unwrap_or_clone(cause)).await,
        }
    }
}

/// What a take got: `None` when it has to wait.
type Taken<T, E> = Option<Result<T, Ending<E>>>;

impl<A, E> State<A, E> {
    fn new_id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    fn ended<T>(&self) -> Taken<T, E> {
        let ending = self.ending.as_ref().filter(|_| self.done)?;
        Some(Err(ending.clone()))
    }

    /// Lets in the messages there is room for. Answers the ones turned away, then the ones a
    /// sliding queue dropped, for the caller to drop unlocked.
    fn admit(&mut self, mut messages: VecDeque<A>) -> (VecDeque<A>, Vec<A>) {
        if self.ending.is_some() {
            return (messages, Vec::new());
        }
        // Without a capacity, there is room for one message per waiting take.
        let room = match self.capacity {
            0 => self
                .waiters
                .values()
                .filter(|waiter| waiter.needs != Needs::Done)
                .count(),
            capacity => capacity,
        };
        if self.strategy == Strategy::Sliding {
            self.messages.append(&mut messages);
            let surplus = self.messages.len().saturating_sub(room);
            return (messages, self.messages.drain(..surplus).collect());
        }
        let free = room.saturating_sub(self.messages.len());
        let rest = messages.split_off(free.min(messages.len()));
        self.messages.append(&mut messages);
        (rest, Vec::new())
    }

    /// The next message, straight from a waiting offer when there is no capacity.
    fn next(&mut self) -> Option<A> {
        if let Some(message) = self.messages.pop_front() {
            return Some(message);
        }
        if self.done || self.capacity > 0 {
            return None;
        }
        let mut offer = self.offers.first_entry()?;
        let message = offer.get_mut().messages.pop_front();
        if offer.get().messages.is_empty() {
            self.wakes.extend(offer.remove().waker);
        }
        message
    }

    /// Up to `max` of the messages there are now.
    fn next_batch(&mut self, max: usize) -> Vec<A> {
        if self.messages.is_empty() {
            return self.next().into_iter().collect();
        }
        let count = max.min(self.messages.len());
        self.messages.drain(..count).collect()
    }

    fn take(&mut self) -> Taken<A, E> {
        self.ended().or_else(|| self.next().map(Ok))
    }

    fn take_between(&mut self, min: usize, max: usize) -> Taken<Vec<A>, E> {
        if self.done {
            return self.ended();
        }
        if min == 0 || max == 0 {
            return Some(Ok(Vec::new()));
        }
        self.is_ready(Needs::Take(min))
            .then(|| Ok(self.next_batch(max)))
    }

    /// How many messages a take of at least `min` waits for. No more come to a queue that is ending,
    /// nor fit in a full one, so then fewer are enough.
    fn enough(&self, min: usize) -> usize {
        match self.ending {
            Some(_) => 1,
            None => min.min(self.capacity.max(1)),
        }
    }

    /// Whether a waiter would get what it needs now.
    fn is_ready(&self, needs: Needs) -> bool {
        let min = match needs {
            Needs::Take(min) => min,
            Needs::Next => 1,
            Needs::Peek => return !self.messages.is_empty(),
            Needs::Done => return false,
        };
        self.messages.len() >= self.enough(min) || (self.capacity == 0 && !self.offers.is_empty())
    }

    /// Brings the queue up to date after any change: lets waiting offers in, ends a queue that has
    /// nothing left, and wakes the waiters there are messages for.
    fn settle(&mut self) {
        if self.done {
            return;
        }
        while self.messages.len() < self.capacity
            && let Some(mut offer) = self.offers.first_entry()
        {
            let messages = &mut offer.get_mut().messages;
            let room = self.capacity - self.messages.len();
            self.messages
                .extend(messages.drain(..room.min(messages.len())));
            if messages.is_empty() {
                self.wakes.extend(offer.remove().waker);
            }
        }
        if self.ending.is_some() && self.messages.is_empty() && self.offers.is_empty() {
            self.finish();
            return;
        }
        if self.waiters.is_empty() {
            return;
        }
        let mut left = self.messages.len();
        if self.capacity == 0 {
            let offered = self.offers.values().map(|offer| offer.messages.len());
            left += offered.sum::<usize>();
        }
        let mut waiters = mem::take(&mut self.waiters);
        for waiter in waiters.values_mut() {
            if left == 0 {
                break;
            }
            if !self.is_ready(waiter.needs) {
                continue;
            }
            let uses = match waiter.needs {
                Needs::Take(min) => self.enough(min),
                Needs::Next | Needs::Peek | Needs::Done => 0,
            };
            // The takes ahead look first, and this runs again once they have. Going on would let
            // later takes break up this one's batch.
            if uses > left {
                break;
            }
            self.wakes.extend(waiter.waker.take());
            left -= uses;
        }
        self.waiters = waiters;
    }

    fn finish(&mut self) {
        self.done = true;
        let waiters = self.waiters.values_mut().map(|waiter| &mut waiter.waker);
        let offers = self.offers.values_mut().map(|offer| &mut offer.waker);
        self.wakes
            .extend(waiters.chain(offers).filter_map(Option::take));
    }
}

impl<A, E> Queue<A, E> {
    fn make(capacity: usize, strategy: Strategy) -> Self {
        Self {
            shared: Arc::new(Mutex::new(State {
                capacity,
                strategy,
                messages: VecDeque::new(),
                offers: BTreeMap::new(),
                waiters: BTreeMap::new(),
                next_id: 0,
                ending: None,
                done: false,
                wakes: Vec::new(),
            })),
        }
    }

    /// `Queue.bounded`: an offer waits for room.
    pub fn bounded(capacity: usize) -> Self {
        Self::make(capacity, Strategy::Suspend)
    }

    /// `Queue.dropping`: an offer to a full queue is turned away.
    pub fn dropping(capacity: usize) -> Self {
        Self::make(capacity, Strategy::Dropping)
    }

    /// `Queue.sliding`: an offer to a full queue drops the oldest message to make room.
    pub fn sliding(capacity: usize) -> Self {
        Self::make(capacity, Strategy::Sliding)
    }

    /// `Queue.unbounded`.
    pub fn unbounded() -> Self {
        Self::make(usize::MAX, Strategy::Suspend)
    }

    fn lock(&self) -> MutexGuard<'_, State<A, E>> {
        // A panic while locked leaves the state as it got; Effect has no poisoning either.
        self.shared
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }

    /// Changes the state, then settles it and wakes tasks unlocked. Anything of the user's that
    /// `change` removes must leave through its answer, since dropping it may use the queue.
    fn with<T>(&self, change: impl FnOnce(&mut State<A, E>) -> T) -> T {
        let mut state = self.lock();
        let answer = change(&mut state);
        state.settle();
        let wakes = mem::take(&mut state.wakes);
        drop(state);
        wakes.into_iter().for_each(Waker::wake);
        answer
    }

    /// The capacity it was made with, `usize::MAX` when unbounded.
    pub fn capacity(&self) -> usize {
        self.lock().capacity
    }

    /// `Queue.size`: how many messages it holds, without those of waiting offers.
    pub fn size(&self) -> usize {
        self.lock().messages.len()
    }

    /// `Queue.isFull`.
    pub fn is_full(&self) -> bool {
        let state = self.lock();
        state.messages.len() == state.capacity
    }

    /// `Queue.offer`: answers whether the queue took the message, waiting for room in a full
    /// [`bounded`](Self::bounded) one. `false` means it was full and dropping, or is ending.
    pub async fn offer(&self, message: A) -> bool {
        self.offer_all([message]).await.is_empty()
    }

    /// `Queue.offerAll`: [`offer`](Self::offer) for each message, answering those the queue did
    /// not take.
    pub async fn offer_all(&self, messages: impl IntoIterator<Item = A>) -> Vec<A> {
        let messages = messages.into_iter().collect();
        cooperative(self.wait_to_offer(messages)).await
    }

    async fn wait_to_offer(&self, messages: VecDeque<A>) -> Vec<A> {
        let (offered, slid) = self.with(|state| {
            let (rest, slid) = state.admit(messages);
            let waits = state.strategy == Strategy::Suspend && state.ending.is_none();
            if rest.is_empty() || !waits {
                return (Err(rest), slid);
            }
            let id = state.new_id();
            let offer = Offer {
                messages: rest,
                waker: None,
            };
            state.offers.insert(id, offer);
            (Ok(id), slid)
        });
        drop(slid);
        let id = match offered {
            Ok(id) => id,
            Err(rest) => return rest.into(),
        };
        let _offering = Offering { queue: self, id };
        poll_fn(|context| {
            let mut waker = Some(context.waker().clone());
            self.with(|state| {
                if state.done
                    && let Some(offer) = state.offers.remove(&id)
                {
                    return Poll::Ready(offer.messages.into());
                }
                let Some(offer) = state.offers.get_mut(&id) else {
                    return Poll::Ready(Vec::new());
                };
                mem::swap(&mut offer.waker, &mut waker);
                Poll::Pending
            })
        })
        .await
    }

    /// `Queue.offerUnsafe`: [`offer`](Self::offer) that never waits, so a full
    /// [`bounded`](Self::bounded) queue answers `false`.
    pub fn try_offer(&self, message: A) -> bool {
        self.try_offer_all([message]).is_empty()
    }

    /// `Queue.offerAllUnsafe`: [`offer_all`](Self::offer_all) that never waits.
    pub fn try_offer_all(&self, messages: impl IntoIterator<Item = A>) -> Vec<A> {
        let messages = messages.into_iter().collect();
        let (rest, _slid) = self.with(|state| state.admit(messages));
        rest.into()
    }

    fn end_as(&self, ending: Ending<E>) -> bool {
        let mut ending = Some(ending);
        self.with(|state| {
            let ends = state.ending.is_none();
            if ends {
                state.ending = ending.take();
            }
            ends
        })
    }

    /// `Queue.end`: no more messages. Takes get the ones already offered, then `Ok(None)`. Answers
    /// whether this call ended it, as `fail`, `fail_cause` and `interrupt` do.
    pub fn end(&self) -> bool {
        self.end_as(Ending::Ended)
    }

    /// `Queue.fail`: [`end`](Self::end), but takes then answer `error`.
    pub fn fail(&self, error: E) -> bool {
        self.fail_cause(Cause::fail(error))
    }

    /// `Queue.failCause`: a defect panics in every take once no messages are left.
    pub fn fail_cause(&self, cause: Cause<E>) -> bool {
        self.end_as(Ending::Failed(Arc::new(cause)))
    }

    /// `Queue.interrupt`: [`end`](Self::end), but takes then interrupt their fibers.
    pub fn interrupt(&self) -> bool {
        self.fail_cause(Cause::interrupt(crate::fiber_id()))
    }

    /// `Queue.shutdown`: drops every message, turns waiting offers away and interrupts waiting
    /// takes, unless the queue was already ending some other way. Answers `false` once it is done.
    pub fn shutdown(&self) -> bool {
        let interrupt = Ending::Failed(Arc::new(Cause::interrupt(None)));
        let (shut, _messages) = self.with(|state| {
            if state.done {
                return (false, VecDeque::new());
            }
            state.ending.get_or_insert(interrupt);
            state.finish();
            (true, mem::take(&mut state.messages))
        });
        shut
    }

    /// `Queue.poll`: the next message if there is one now.
    pub fn poll(&self) -> Option<A> {
        self.with(State::next)
    }

    /// Runs `attempt` until it answers, waiting as `id` between tries.
    fn poll_waiter<T>(
        &self,
        id: &mut Option<u64>,
        needs: Needs,
        context: &mut Context<'_>,
        attempt: impl FnOnce(&mut State<A, E>) -> Taken<T, E>,
    ) -> Poll<Result<T, Ending<E>>> {
        // Wakers leave the lock with what this answers: one may own a task that waits here.
        let mut waker = Some(context.waker().clone());
        let (taken, _waiter) = self.with(|state| {
            if let Some(taken) = attempt(state) {
                let waiter = id.take().and_then(|id| state.waiters.remove(&id));
                return (Poll::Ready(taken), waiter);
            }
            let id = *id.get_or_insert_with(|| state.new_id());
            let waiter = state
                .waiters
                .entry(id)
                .or_insert(Waiter { needs, waker: None });
            mem::swap(&mut waiter.waker, &mut waker);
            (Poll::Pending, None)
        });
        taken
    }

    fn forget_waiter(&self, id: Option<u64>) {
        if let Some(id) = id {
            let _waiter = self.with(|state| state.waiters.remove(&id));
        }
    }
}

impl<A, E: Clone> Queue<A, E> {
    async fn wait_for<T>(
        &self,
        needs: Needs,
        attempt: impl Fn(&mut State<A, E>) -> Taken<T, E>,
    ) -> Result<Option<T>, E> {
        let mut waiting = Waiting {
            queue: self,
            id: None,
        };
        let taken = cooperative(poll_fn(|context| {
            self.poll_waiter(&mut waiting.id, needs, context, &attempt)
        }))
        .await;
        match taken {
            Ok(taken) => Ok(Some(taken)),
            Err(ending) => ending.answer().await,
        }
    }

    /// `Queue.take`: the next message, waiting for one. `None` once the queue ended.
    pub async fn take(&self) -> Result<Option<A>, E> {
        self.wait_for(Needs::Take(1), State::take).await
    }

    /// `Queue.takeAll`: every message there is, waiting for at least one.
    pub async fn take_all(&self) -> Result<Option<Vec<A>>, E> {
        self.take_between(1, usize::MAX).await
    }

    /// `Queue.takeN`: `count` messages, waiting for them all.
    /// [`take_between`](Self::take_between) says when it answers fewer.
    pub async fn take_n(&self, count: usize) -> Result<Option<Vec<A>>, E> {
        self.take_between(count, count).await
    }

    /// `Queue.takeBetween`: at least `min` messages, waiting for them, and at most `max`. It takes
    /// none until it can take them all, and settles for fewer than `min` when the queue is full
    /// or ending.
    pub async fn take_between(&self, min: usize, max: usize) -> Result<Option<Vec<A>>, E> {
        self.wait_for(Needs::Take(min), |state| state.take_between(min, max))
            .await
    }

    /// `Queue.collect`: every message until the queue ends. Dropping it drops those it has.
    pub async fn collect(&self) -> Result<Vec<A>, E> {
        let mut collected = Vec::new();
        while let Some(mut messages) = self.take_all().await? {
            collected.append(&mut messages);
        }
        Ok(collected)
    }

    /// `Queue.clear`: every message there is now, none once the queue ended.
    pub async fn clear(&self) -> Result<Vec<A>, E> {
        let cleared = self.with(|state| match state.ended() {
            Some(ended) => ended,
            None => Ok(state.next_batch(usize::MAX)),
        });
        match cleared {
            Ok(messages) => Ok(messages),
            Err(ending) => Ok(ending.answer().await?.unwrap_or_default()),
        }
    }

    /// `Queue.peek`: a copy of the next message, left in the queue, waiting for one. `A`'s `clone`
    /// must not use this queue, whose lock it runs under.
    pub async fn peek(&self) -> Result<Option<A>, E>
    where
        A: Clone,
    {
        self.wait_for(Needs::Peek, |state| {
            let next = || state.messages.front().cloned().map(Ok);
            state.ended().or_else(next)
        })
        .await
    }

    /// `Queue.await`, whose name is a keyword here: returns once the queue ended and every message
    /// was taken, or with its failure.
    pub async fn wait(&self) -> Result<(), E> {
        self.wait_for(Needs::Done, |state| state.ended::<Never>())
            .await
            .map(|_| ())
    }

    /// `Stream.fromQueue`: each message, ending when the queue does. A failure is its last item.
    pub fn stream(&self) -> QueueStream<A, E> {
        QueueStream {
            queue: self.clone(),
            id: None,
            done: false,
        }
    }
}

impl<A: Send + 'static, E: Send + Sync + 'static> Queue<A, E> {
    /// `Queue.into`: runs `work`, then [`end`](Self::end)s the queue, or fails it as `work` failed.
    /// A panic is a defect, and dropping this is an interrupt. Answers whether this ended the queue.
    ///
    /// It does nothing until first polled: a task aborted before it ran leaves the queue open. And
    /// an interrupt reaches only takes in a [`Fiber`](crate::Fiber); others wait forever.
    pub async fn end_with<T>(&self, work: impl Future<Output = Result<T, E>>) -> bool {
        let queue = self.clone();
        on_exit(work, move |exit| match exit {
            Exit::Success { .. } => queue.end(),
            Exit::Failure { cause } => queue.fail_cause(cause),
        })
        .await
    }
}

/// A waiting offer; dropping it takes back the messages not yet let in.
struct Offering<'a, A, E> {
    queue: &'a Queue<A, E>,
    id: u64,
}

impl<A, E> Drop for Offering<'_, A, E> {
    fn drop(&mut self) {
        let _offer = self.queue.with(|state| state.offers.remove(&self.id));
    }
}

/// A waiting take; dropping it passes its wake on.
struct Waiting<'a, A, E> {
    queue: &'a Queue<A, E>,
    id: Option<u64>,
}

impl<A, E> Drop for Waiting<'_, A, E> {
    fn drop(&mut self) {
        self.queue.forget_waiter(self.id);
    }
}

/// The messages of a [`Queue`], from [`Queue::stream`]. Each goes to one stream or take.
pub struct QueueStream<A, E = Never> {
    queue: Queue<A, E>,
    id: Option<u64>,
    done: bool,
}

impl<A, E: Clone> Stream for QueueStream<A, E> {
    type Item = Result<A, E>;

    fn poll_next(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let Self { queue, id, done } = self.get_mut();
        if *done {
            return Poll::Ready(None);
        }
        let take = poll_fn(|context| queue.poll_waiter(id, Needs::Next, context, State::take));
        let taken = match ready!(pin!(cooperative(take)).poll(context)) {
            Ok(message) => Ok(Some(message)),
            // Starting over on each poll is fine: an interrupt is the only one that waits.
            Err(ending) => {
                let ended = ready!(pin!(ending.answer()).poll(context));
                *done = true;
                ended
            }
        };
        Poll::Ready(taken.transpose())
    }
}

impl<A, E> Drop for QueueStream<A, E> {
    fn drop(&mut self) {
        self.queue.forget_waiter(self.id);
    }
}

#[cfg(test)]
mod tests;
