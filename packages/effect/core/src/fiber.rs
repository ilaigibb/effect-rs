//! Fibers: tokio tasks that can be interrupted and then wait for their cleanup, as in Effect.
//!
//! Interrupting a fiber stops its future at the next await point, outside any
//! [`uninterruptible`] region. The fiber then runs the finalizers its [`ensuring`] calls left
//! behind, last first, and only then reports its [`Exit`]. [`Fiber::interrupt`] waits for all of it.

use std::future::Future;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};

use tokio::task::JoinHandle;

use crate::tracer::{self, Span};
use crate::{Cause, Defect, Exit};

/// Effect's fiber id. Effect numbers fibers, so a Rust fiber is a number too.
pub type FiberId = u64;

type BoxFuture = Pin<Box<dyn Future<Output = ()> + Send>>;
/// A finalizer with the span its `ensuring` ran in, which the fiber restores when it runs it.
type SpannedFinalizer = (BoxFuture, Option<Span>);

static NEXT_FIBER_ID: AtomicU64 = AtomicU64::new(1);

tokio::task_local! {
    static CURRENT: Arc<Control>;
}

/// Shared between a fiber, its interrupters and the regions running inside it.
struct Control {
    id: FiberId,
    interrupt_requested: AtomicBool,
    interruptor: Mutex<Option<FiberId>>,
    /// Set while the fiber drops its future after an interrupt or panic, so `ensuring` leaves its
    /// finalizer for the fiber to run instead of detaching it.
    interrupting: AtomicBool,
    /// Set on a fiber that never runs, so `ensuring` drops its finalizer with the rest.
    skipped: AtomicBool,
    uninterruptible: AtomicUsize,
    waker: Mutex<Option<Waker>>,
    finalizers: Mutex<Vec<Option<SpannedFinalizer>>>,
}

impl Control {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            id: new_fiber_id(),
            interrupt_requested: AtomicBool::new(false),
            interruptor: Mutex::new(None),
            interrupting: AtomicBool::new(false),
            skipped: AtomicBool::new(false),
            uninterruptible: AtomicUsize::new(0),
            waker: Mutex::new(None),
            finalizers: Mutex::new(Vec::new()),
        })
    }

    fn request_interrupt(&self, by: Option<FiberId>) {
        // Locked before the flag is set: a fiber that sees the flag reads who asked.
        let mut interruptor = self.interruptor.lock().unwrap();
        if !self.interrupt_requested.swap(true, Ordering::AcqRel) {
            *interruptor = by;
        }
        drop(interruptor);
        self.wake();
    }

    fn should_stop(&self) -> bool {
        self.interrupt_requested.load(Ordering::Acquire)
            && self.uninterruptible.load(Ordering::Acquire) == 0
    }

    fn wake(&self) {
        if let Some(waker) = self.waker.lock().unwrap().as_ref() {
            waker.wake_by_ref();
        }
    }

    fn push_finalizer(&self, finalizer: BoxFuture) -> usize {
        let mut finalizers = self.finalizers.lock().unwrap();
        finalizers.push(Some((finalizer, tracer::current_span())));
        finalizers.len() - 1
    }

    fn take_finalizer(&self, slot: usize) -> Option<BoxFuture> {
        let mut finalizers = self.finalizers.lock().unwrap();
        let finalizer = finalizers.get_mut(slot).and_then(Option::take);
        while matches!(finalizers.last(), Some(None)) {
            finalizers.pop();
        }
        finalizer.map(|(finalizer, _)| finalizer)
    }

    fn pop_finalizer(&self) -> Option<SpannedFinalizer> {
        let mut finalizers = self.finalizers.lock().unwrap();
        while let Some(slot) = finalizers.pop() {
            if slot.is_some() {
                return slot;
            }
        }
        None
    }
}

fn current() -> Option<Arc<Control>> {
    CURRENT.try_with(Arc::clone).ok()
}

/// A fresh fiber id, for code that acts for a fiber without being one, such as a connection
/// that interrupts the requests it started.
pub fn new_fiber_id() -> FiberId {
    NEXT_FIBER_ID.fetch_add(1, Ordering::Relaxed)
}

/// The id of the fiber running the caller, if any.
pub fn fiber_id() -> Option<FiberId> {
    CURRENT.try_with(|control| control.id).ok()
}

/// Who interrupted the fiber running the caller, once someone has.
fn interruptor() -> Option<FiberId> {
    current().and_then(|control| *control.interruptor.lock().unwrap())
}

/// Runs `work` and hands `done` how it ended, answering what it answers. A panic is a defect. When
/// this is dropped, `done` gets an interrupt after the work's own cleanup. It may be called again
/// after it answered.
pub(crate) async fn on_exit<A, E>(
    work: impl Future<Output = Result<A, E>>,
    done: impl Fn(Exit<A, E>) -> bool + Clone + Send + 'static,
) -> bool {
    struct OnDrop<F: Fn()>(F);

    impl<F: Fn()> Drop for OnDrop<F> {
        fn drop(&mut self) {
            (self.0)();
        }
    }

    let interrupted = OnDrop({
        let done = done.clone();
        move || {
            done(Exit::interrupt(interruptor()));
        }
    });
    let work = async move {
        let mut work = std::pin::pin!(work);
        let exit = std::future::poll_fn(|cx| {
            match catch_unwind(AssertUnwindSafe(|| work.as_mut().poll(cx))) {
                Ok(poll) => poll.map(Exit::from),
                Err(payload) => Poll::Ready(Exit::die(Defect::from_panic(payload))),
            }
        })
        .await;
        done(exit)
    };
    // The finalizer owns the guard, so it settles even where no runtime can run the finalizer.
    ensuring(work, async move { drop(interrupted) }).await
}

/// Interrupts the fiber running the caller, as `Effect.interrupt`: it stops here, runs its
/// cleanup and ends with an interrupt. Outside a fiber, nothing can stop the caller, so it waits
/// forever.
pub async fn interrupt() -> crate::Never {
    interrupt_as(fiber_id()).await
}

/// [`interrupt`], naming the fiber that asked.
pub(crate) async fn interrupt_as(by: Option<FiberId>) -> crate::Never {
    if let Some(control) = current() {
        control.request_interrupt(by);
    }
    std::future::pending().await
}

/// A running fiber. Dropping it detaches the fiber; it keeps running.
pub struct Fiber<A, E> {
    control: Arc<Control>,
    task: JoinHandle<Exit<A, E>>,
}

/// Interrupts a fiber without owning it. Cheap to clone.
#[derive(Clone)]
pub struct InterruptHandle {
    control: Arc<Control>,
}

impl InterruptHandle {
    /// The handle of a fiber [`Fiber::spawn_as`] has yet to start.
    pub(crate) fn new() -> Self {
        Self {
            control: Control::new(),
        }
    }

    /// Makes a fiber yet to start end interrupted by `by`, running nothing, not even finalizers.
    pub(crate) fn skip(&self, by: FiberId) {
        self.control.skipped.store(true, Ordering::Release);
        self.control.request_interrupt(Some(by));
    }

    pub fn id(&self) -> FiberId {
        self.control.id
    }

    /// Asks the fiber to stop without waiting for it, as `Fiber.interruptUnsafe`.
    pub fn interrupt(&self) {
        self.control.request_interrupt(fiber_id());
    }

    /// Like [`InterruptHandle::interrupt`], naming the fiber that asked.
    pub fn interrupt_as(&self, by: Option<FiberId>) {
        self.control.request_interrupt(by);
    }
}

impl<A, E> Fiber<A, E>
where
    A: Send + 'static,
    E: Send + 'static,
{
    /// Runs `future` as a new fiber on the current tokio runtime, in the caller's span as
    /// Effect's fork is.
    pub fn spawn<F>(future: F) -> Self
    where
        F: Future<Output = Result<A, E>> + Send + 'static,
    {
        Self::spawn_as(InterruptHandle::new(), future, |_| {})
    }

    /// Starts the fiber of `handle`. `on_exit` sees its exit after the finalizers and before `join`
    /// does; a runtime shutting down drops it uncalled.
    pub(crate) fn spawn_as<F>(
        handle: InterruptHandle,
        future: F,
        on_exit: impl FnOnce(&Exit<A, E>) + Send + 'static,
    ) -> Self
    where
        F: Future<Output = Result<A, E>> + Send + 'static,
    {
        let control = handle.control;
        let run = run(Arc::clone(&control), future, on_exit);
        #[cfg(feature = "testing")]
        let run = crate::testing::track(run);
        let task = crate::tracer::spawn(&tokio::runtime::Handle::current(), run);
        Self { control, task }
    }

    pub fn id(&self) -> FiberId {
        self.control.id
    }

    pub fn handle(&self) -> InterruptHandle {
        InterruptHandle {
            control: Arc::clone(&self.control),
        }
    }

    /// Waits for the fiber to finish, finalizers included.
    pub async fn join(self) -> Exit<A, E> {
        let fiber_id = self.control.id;
        match self.task.await {
            Ok(exit) => exit,
            // Only a runtime shutting down cancels the task.
            Err(_) => Exit::interrupt(Some(fiber_id)),
        }
    }

    /// Interrupts the fiber and waits until it has stopped and run its finalizers.
    pub async fn interrupt(self) -> Exit<A, E> {
        self.control.request_interrupt(fiber_id());
        self.join().await
    }
}

enum Outcome<T> {
    Done(T),
    Panicked(Defect),
    Interrupted,
}

async fn run<A, E, F>(
    control: Arc<Control>,
    future: F,
    on_exit: impl FnOnce(&Exit<A, E>),
) -> Exit<A, E>
where
    F: Future<Output = Result<A, E>> + Send + 'static,
{
    let outcome = CURRENT
        .scope(
            Arc::clone(&control),
            Interruptible {
                control: &control,
                future: Some(Box::pin(future)),
            },
        )
        .await;
    let mut exit = match outcome {
        Outcome::Done(result) => Exit::from(result),
        Outcome::Panicked(defect) => Exit::die(defect),
        Outcome::Interrupted => Exit::interrupt(*control.interruptor.lock().unwrap()),
    };
    // Finalizers run with interruption off, like Effect's.
    control.uninterruptible.fetch_add(1, Ordering::AcqRel);
    while let Some((finalizer, span)) = control.pop_finalizer() {
        let finalizer = CURRENT.scope(Arc::clone(&control), CatchUnwind(finalizer));
        let result = match span {
            Some(span) => tracer::with_span(span, finalizer).await,
            None => finalizer.await,
        };
        if let Err(defect) = result {
            exit = match exit {
                Exit::Failure { cause } => Exit::Failure {
                    cause: cause.combine(Cause::die(defect)),
                },
                Exit::Success { .. } => Exit::die(defect),
            };
        }
    }
    on_exit(&exit);
    exit
}

struct Interruptible<'a, T> {
    control: &'a Control,
    future: Option<Pin<Box<dyn Future<Output = T> + Send>>>,
}

impl<T> Future for Interruptible<'_, T> {
    type Output = Outcome<T>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        *self.control.waker.lock().unwrap() = Some(cx.waker().clone());
        if self.control.should_stop() {
            return Poll::Ready(self.stop());
        }
        let future = self.future.as_mut().expect("polled after completion");
        match catch_unwind(AssertUnwindSafe(|| future.as_mut().poll(cx))) {
            // An interrupt that arrived inside an uninterruptible region takes effect as the
            // region ends, even when the fiber had nothing left to do.
            Ok(Poll::Ready(_)) if self.control.should_stop() => Poll::Ready(self.stop()),
            Ok(Poll::Ready(value)) => {
                self.future = None;
                Poll::Ready(Outcome::Done(value))
            }
            Ok(Poll::Pending) if self.control.should_stop() => Poll::Ready(self.stop()),
            Ok(Poll::Pending) => Poll::Pending,
            Err(payload) => {
                self.stop();
                Poll::Ready(Outcome::Panicked(Defect::from_panic(payload)))
            }
        }
    }
}

impl<T> Interruptible<'_, T> {
    /// Drops the future so that the finalizers it registered stay for the fiber to run.
    fn stop(&mut self) -> Outcome<T> {
        self.control.interrupting.store(true, Ordering::Release);
        // A panic while dropping is a crash in cleanup code; the fiber is stopping either way.
        let _ = catch_unwind(AssertUnwindSafe(|| drop(self.future.take())));
        Outcome::Interrupted
    }
}

struct CatchUnwind(BoxFuture);

impl Future for CatchUnwind {
    type Output = Result<(), Defect>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        match catch_unwind(AssertUnwindSafe(|| self.0.as_mut().poll(cx))) {
            Ok(Poll::Ready(())) => Poll::Ready(Ok(())),
            Ok(Poll::Pending) => Poll::Pending,
            Err(payload) => Poll::Ready(Err(Defect::from_panic(payload))),
        }
    }
}

/// Runs `future` so an interrupt cannot stop it part way, as `Effect.uninterruptible`. An
/// interrupt that arrives meanwhile takes effect once the region ends.
pub fn uninterruptible<F: Future>(future: F) -> Uninterruptible<F> {
    Uninterruptible {
        future,
        control: None,
    }
}

pin_project_lite::pin_project! {
    /// Future returned by [`uninterruptible`].
    pub struct Uninterruptible<F> {
        #[pin]
        future: F,
        control: Option<Arc<Control>>,
    }

    impl<F> PinnedDrop for Uninterruptible<F> {
        fn drop(this: Pin<&mut Self>) {
            if let Some(control) = this.project().control.take() {
                control.uninterruptible.fetch_sub(1, Ordering::AcqRel);
            }
        }
    }
}

impl<F: Future> Future for Uninterruptible<F> {
    type Output = F::Output;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<F::Output> {
        let this = self.project();
        if this.control.is_none()
            && let Some(control) = current()
        {
            control.uninterruptible.fetch_add(1, Ordering::AcqRel);
            *this.control = Some(control);
        }
        let output = this.future.poll(cx);
        if output.is_ready()
            && let Some(control) = this.control.take()
        {
            control.uninterruptible.fetch_sub(1, Ordering::AcqRel);
        }
        output
    }
}

/// Runs `finalizer` after `future` however it ends, as `Effect.ensuring`. When the fiber is
/// interrupted the finalizer still runs, and the fiber reports its exit only after it is done.
///
/// Dropped for any other reason (a losing `select!` branch, say), the finalizer is detached onto
/// the runtime because Rust cannot await in `Drop`.
pub fn ensuring<F, G>(future: F, finalizer: G) -> Ensuring<F>
where
    F: Future,
    G: Future<Output = ()> + Send + 'static,
{
    Ensuring {
        future: Some(future),
        finalizer: Finalizer::Pending(Box::pin(finalizer)),
        running: None,
        output: None,
    }
}

enum Finalizer {
    Pending(BoxFuture),
    Registered(Arc<Control>, usize),
    Done,
}

pin_project_lite::pin_project! {
    /// Future returned by [`ensuring`].
    pub struct Ensuring<F: Future> {
        #[pin]
        future: Option<F>,
        finalizer: Finalizer,
        running: Option<Pin<Box<Uninterruptible<BoxFuture>>>>,
        output: Option<F::Output>,
    }

    impl<F: Future> PinnedDrop for Ensuring<F> {
        fn drop(this: Pin<&mut Self>) {
            let mut this = this.project();
            *this.finalizer = match (std::mem::replace(this.finalizer, Finalizer::Done), current()) {
                (Finalizer::Pending(_), Some(control)) if control.skipped.load(Ordering::Acquire) => {
                    Finalizer::Done
                }
                // Interrupted before it was first polled: the fiber still waits for it. Finalizers
                // run last first, so it goes in before those the future leaves as it drops.
                (Finalizer::Pending(finalizer), Some(control))
                    if control.interrupting.load(Ordering::Acquire) =>
                {
                    control.push_finalizer(finalizer);
                    Finalizer::Done
                }
                (finalizer, _) => finalizer,
            };
            // The future's own cleanup comes before the finalizer, which runs even if it panics.
            let dropped = catch_unwind(AssertUnwindSafe(|| this.future.set(None)));
            let leftover = match std::mem::replace(this.finalizer, Finalizer::Done) {
                Finalizer::Pending(finalizer) => Some(finalizer),
                Finalizer::Registered(control, _) if control.interrupting.load(Ordering::Acquire) => None,
                Finalizer::Registered(control, slot) => control.take_finalizer(slot),
                Finalizer::Done => None,
            };
            let leftover: Option<BoxFuture> = match (leftover, this.running.take()) {
                (Some(finalizer), _) => Some(finalizer),
                (None, Some(running)) => Some(Box::pin(running)),
                (None, None) => None,
            };
            if let (Some(finalizer), Ok(runtime)) = (leftover, tokio::runtime::Handle::try_current()) {
                crate::tracer::spawn(&runtime, finalizer);
            }
            if let Err(payload) = dropped {
                std::panic::resume_unwind(payload);
            }
        }
    }
}

impl<F: Future> Future for Ensuring<F> {
    type Output = F::Output;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<F::Output> {
        let this = self.project();
        if this.output.is_none() {
            if let Finalizer::Pending(_) = this.finalizer
                && let Some(control) = current()
            {
                let Finalizer::Pending(finalizer) =
                    std::mem::replace(this.finalizer, Finalizer::Done)
                else {
                    unreachable!()
                };
                let slot = control.push_finalizer(finalizer);
                *this.finalizer = Finalizer::Registered(control, slot);
            }
            let future = this.future.as_pin_mut().expect("set until dropped");
            let Poll::Ready(output) = future.poll(cx) else {
                return Poll::Pending;
            };
            *this.output = Some(output);
            let finalizer = match std::mem::replace(this.finalizer, Finalizer::Done) {
                Finalizer::Pending(finalizer) => Some(finalizer),
                Finalizer::Registered(control, slot) => control.take_finalizer(slot),
                Finalizer::Done => None,
            };
            *this.running = finalizer.map(|finalizer| Box::pin(uninterruptible(finalizer)));
        }
        if let Some(running) = this.running.as_mut() {
            match catch_unwind(AssertUnwindSafe(|| running.as_mut().poll(cx))) {
                Ok(Poll::Pending) => return Poll::Pending,
                Ok(Poll::Ready(())) => *this.running = None,
                // A panicking finalizer must not be polled again by our Drop.
                Err(payload) => {
                    *this.running = None;
                    std::panic::resume_unwind(payload)
                }
            }
        }
        Poll::Ready(this.output.take().expect("polled after completion"))
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;

    #[test]
    fn an_interrupt_shows_only_once_its_interruptor_is_known() {
        let control = Control::new();
        let interruptor = control.interruptor.lock().unwrap();
        let interrupting = std::thread::spawn({
            let control = Arc::clone(&control);
            move || control.request_interrupt(Some(7))
        });
        // The interrupter cannot name itself while the lock is held here.
        let deadline = Instant::now() + Duration::from_millis(100);
        while Instant::now() < deadline {
            assert!(!control.should_stop(), "stopped by nobody");
            std::thread::yield_now();
        }
        drop(interruptor);
        interrupting.join().unwrap();
        assert!(control.should_stop());
        assert_eq!(*control.interruptor.lock().unwrap(), Some(7));
    }
}
