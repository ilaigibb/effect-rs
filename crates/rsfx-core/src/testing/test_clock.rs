//! The Rust half of the test's clock. The test sends the time before anything that could read it
//! (`RsfxNow`), each sleep here becomes a sleep on its clock (`RsfxSleep`, `RsfxCancel`), and the
//! test says when one is over (`RsfxWake`). Until the test connects, time stands at 0, where
//! Effect's `TestClock` starts.

use std::collections::BTreeMap;
use std::sync::{LazyLock, Mutex, MutexGuard};
use std::time::{Duration, SystemTime};

use serde_json::{Value, json};
use tokio::sync::oneshot;

use super::{Outlet, settle};

#[derive(Default)]
struct State {
    /// Milliseconds since the epoch, as Effect's clocks count.
    now: f64,
    next_id: u64,
    sleeps: BTreeMap<u64, Sleeping>,
    /// The connection the test drives this program through, which gets the sleep frames.
    outlet: Option<(u64, Outlet)>,
}

struct Sleeping {
    until: f64,
    wake: oneshot::Sender<()>,
}

fn state() -> MutexGuard<'static, State> {
    static STATE: LazyLock<Mutex<State>> = LazyLock::new(Mutex::default);
    STATE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn sleep_frame(id: u64, until: f64) -> Value {
    json!({ "_tag": "RsfxSleep", "id": id, "until": until })
}

pub(crate) fn now() -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs_f64(state().now.max(0.0) / 1000.0)
}

pub(crate) async fn sleep(duration: Duration) {
    // As in Effect, a sleep that ends now is over.
    if duration.is_zero() {
        return;
    }
    let (id, woken) = {
        let mut state = state();
        let id = state.next_id;
        state.next_id += 1;
        let until = state.now + duration.as_secs_f64() * 1000.0;
        let (wake, woken) = oneshot::channel();
        state.sleeps.insert(id, Sleeping { until, wake });
        if let Some((_, send)) = &state.outlet {
            send(sleep_frame(id, until));
        }
        (id, woken)
    };
    let _cancel = Cancel(id);
    let _sleeping = settle::sleeping();
    let _ = woken.await;
}

/// Takes a sleep off the test's clock when it is dropped before it ends.
struct Cancel(u64);

impl Drop for Cancel {
    fn drop(&mut self) {
        let mut state = state();
        if state.sleeps.remove(&self.0).is_some()
            && let Some((_, send)) = &state.outlet
        {
            send(json!({ "_tag": "RsfxCancel", "id": self.0 }));
        }
    }
}

/// Makes `connection` the one sleeps go to. A new connection, such as the test's reconnect, gets
/// every sleep still pending, since the old one's went with it.
pub(super) fn attach(connection: u64, send: &Outlet) {
    let mut state = state();
    if state
        .outlet
        .as_ref()
        .is_some_and(|(id, _)| *id == connection)
    {
        return;
    }
    for (id, sleeping) in &state.sleeps {
        send(sleep_frame(*id, sleeping.until));
    }
    state.outlet = Some((connection, send.clone()));
}

pub(super) fn set_now(now: f64) {
    state().now = now;
}

pub(super) fn wake(id: u64) {
    if let Some(sleeping) = state().sleeps.remove(&id) {
        let _ = sleeping.wake.send(());
    }
}
