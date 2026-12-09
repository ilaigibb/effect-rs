//! Knowing when the program is idle, so a test can wait for it as `TestHost.settle` waits for the
//! TypeScript side.
//!
//! The program is busy while a fiber is scheduled or running, or a [`Hold`] is alive and not
//! asleep on [`rsfx::clock`](crate::clock). rsfx's RPC server holds each unary request until its
//! `Exit` is sent, so a handler waiting on a database or a blocking task still counts. Work in a
//! plain `tokio::spawn` is invisible; run it as a [`Fiber`](crate::Fiber).

use std::cell::{Cell, RefCell};
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex, Once};
use std::task::{Context, Poll, Wake, Waker};

use tokio::sync::Notify;

use super::is_enabled;

/// Tasks scheduled or running, plus holds awake.
static BUSY: AtomicUsize = AtomicUsize::new(0);
/// Counts every change to `BUSY`, so a wake and a finish between two looks still show.
static ACTIVITY: AtomicU64 = AtomicU64::new(0);
static IDLE: LazyLock<Notify> = LazyLock::new(Notify::new);

thread_local! {
    static IN_TRACKED: Cell<bool> = const { Cell::new(false) };
    static CURRENT_HOLD: RefCell<Option<Arc<Mutex<HoldState>>>> = const { RefCell::new(None) };
}

fn busy() {
    ACTIVITY.fetch_add(1, Ordering::AcqRel);
    BUSY.fetch_add(1, Ordering::AcqRel);
}

fn idle() {
    ACTIVITY.fetch_add(1, Ordering::AcqRel);
    if BUSY.fetch_sub(1, Ordering::AcqRel) == 1 {
        IDLE.notify_waiters();
    }
}

/// Resolves once nothing is busy, and nothing woke while the runtime had three turns to run it.
pub(super) async fn settled() {
    loop {
        let idle = IDLE.notified();
        tokio::pin!(idle);
        idle.as_mut().enable();
        if BUSY.load(Ordering::Acquire) != 0 {
            idle.await;
            continue;
        }
        let activity = ACTIVITY.load(Ordering::Acquire);
        for _ in 0..3 {
            tokio::task::yield_now().await;
        }
        if BUSY.load(Ordering::Acquire) == 0 && ACTIVITY.load(Ordering::Acquire) == activity {
            return;
        }
    }
}

/// Makes a task's work visible to settle. In test mode `Fiber::spawn` tracks every fiber.
pub fn track<F: Future>(future: F) -> Tracked<F> {
    let task = is_enabled().then(|| {
        busy();
        Arc::new(Task {
            state: Mutex::new(TaskState {
                scheduled: true,
                polling: false,
                done: false,
            }),
            waker: Mutex::new(None),
        })
    });
    Tracked { future, task }
}

struct Task {
    state: Mutex<TaskState>,
    waker: Mutex<Option<Waker>>,
}

struct TaskState {
    scheduled: bool,
    polling: bool,
    done: bool,
}

impl TaskState {
    fn busy(&self) -> bool {
        (self.scheduled || self.polling) && !self.done
    }
}

impl Task {
    fn update(&self, change: impl FnOnce(&mut TaskState)) {
        let mut state = self.state.lock().unwrap();
        let before = state.busy();
        change(&mut state);
        match (before, state.busy()) {
            (false, true) => busy(),
            (true, false) => idle(),
            _ => {}
        }
    }
}

impl Wake for Task {
    fn wake(self: Arc<Self>) {
        self.wake_by_ref();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        self.update(|state| state.scheduled = true);
        let waker = self.waker.lock().unwrap().clone();
        if let Some(waker) = waker {
            waker.wake();
        }
    }
}

pin_project_lite::pin_project! {
    /// Future returned by [`track`].
    pub struct Tracked<F> {
        #[pin]
        future: F,
        task: Option<Arc<Task>>,
    }

    impl<F> PinnedDrop for Tracked<F> {
        fn drop(this: Pin<&mut Self>) {
            if let Some(task) = this.project().task.take() {
                task.update(|state| state.done = true);
            }
        }
    }
}

impl<F: Future> Future for Tracked<F> {
    type Output = F::Output;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<F::Output> {
        let this = self.project();
        let Some(task) = this.task.as_ref() else {
            return this.future.poll(cx);
        };
        task.update(|state| {
            state.scheduled = false;
            state.polling = true;
        });
        {
            let mut waker = task.waker.lock().unwrap();
            if !waker
                .as_ref()
                .is_some_and(|waker| waker.will_wake(cx.waker()))
            {
                *waker = Some(cx.waker().clone());
            }
        }
        let waker = Waker::from(Arc::clone(task));
        let was_tracked = IN_TRACKED.replace(true);
        let output = this.future.poll(&mut Context::from_waker(&waker));
        IN_TRACKED.set(was_tracked);
        task.update(|state| {
            state.polling = false;
            state.done = output.is_ready();
        });
        output
    }
}

/// Keeps the program busy until dropped, except while the work it covers sleeps on
/// [`rsfx::clock`](crate::clock). `None` outside test mode.
pub struct Hold(Arc<Mutex<HoldState>>);

struct HoldState {
    sleeping: usize,
    done: bool,
}

impl Hold {
    pub fn new() -> Option<Self> {
        is_enabled().then(|| {
            busy();
            Self(Arc::new(Mutex::new(HoldState {
                sleeping: 0,
                done: false,
            })))
        })
    }
}

/// Runs `future` as the work `hold` covers, so its clock sleeps let the program idle.
pub fn held<F: Future>(hold: Option<&Hold>, future: F) -> Held<F> {
    Held {
        future,
        hold: hold.map(|hold| Arc::clone(&hold.0)),
    }
}

impl Drop for Hold {
    fn drop(&mut self) {
        let mut state = self.0.lock().unwrap();
        if !state.done && state.sleeping == 0 {
            idle();
        }
        state.done = true;
    }
}

pin_project_lite::pin_project! {
    /// Future returned by [`held`].
    pub struct Held<F> {
        #[pin]
        future: F,
        hold: Option<Arc<Mutex<HoldState>>>,
    }
}

impl<F: Future> Future for Held<F> {
    type Output = F::Output;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<F::Output> {
        let this = self.project();
        let Some(hold) = this.hold else {
            return this.future.poll(cx);
        };
        let previous = CURRENT_HOLD.replace(Some(Arc::clone(hold)));
        let output = this.future.poll(cx);
        CURRENT_HOLD.set(previous);
        output
    }
}

/// While alive, the hold around the caller, if any, lets the program idle. A clock sleep takes one.
pub(super) struct Sleeping(Option<Arc<Mutex<HoldState>>>);

pub(super) fn sleeping() -> Sleeping {
    if !IN_TRACKED.get() {
        static WARNED: Once = Once::new();
        WARNED.call_once(|| {
            tracing::warn!(
                "rsfx::clock::sleep ran outside a Fiber, so a test waiting for this program to \
                 settle cannot see the work it wakes. Start that work with rsfx::Fiber::spawn."
            );
        });
    }
    let hold = CURRENT_HOLD.with_borrow(Option::clone);
    if let Some(hold) = &hold {
        let mut state = hold.lock().unwrap();
        if !state.done && state.sleeping == 0 {
            idle();
        }
        state.sleeping += 1;
    }
    Sleeping(hold)
}

impl Drop for Sleeping {
    fn drop(&mut self) {
        if let Some(hold) = &self.0 {
            let mut state = hold.lock().unwrap();
            state.sleeping -= 1;
            if !state.done && state.sleeping == 0 {
                busy();
            }
        }
    }
}
