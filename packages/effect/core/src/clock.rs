//! `effect/Clock`: the time a program reads and sleeps on.
//!
//! These are tokio's and the system's clocks. With the `testing` feature, in [test
//! mode](crate::testing::is_enabled), they follow the clock of the TypeScript test driving the
//! program instead, so `TestClock.adjust` there wakes sleeps here, in timestamp order.

use std::cell::Cell;
use std::fmt;
use std::future::Future;
use std::time::{Duration, SystemTime};

thread_local! {
    static STOPPED: Cell<Option<Duration>> = const { Cell::new(None) };
}

/// Runs `f` with [`now`] and [`monotonic`] stopped at `now`, which is since the Unix epoch.
#[cfg(feature = "workflow")]
pub(crate) fn stopped_at<T>(now: Duration, f: impl FnOnce() -> T) -> T {
    struct Restore(Option<Duration>);
    impl Drop for Restore {
        fn drop(&mut self) {
            STOPPED.set(self.0);
        }
    }
    let _restore = Restore(STOPPED.replace(Some(now)));
    f()
}

/// The current time, as `Clock.currentTimeMillis`.
pub fn now() -> SystemTime {
    if let Some(now) = STOPPED.get() {
        return SystemTime::UNIX_EPOCH + now;
    }
    #[cfg(feature = "testing")]
    if crate::testing::is_enabled() {
        return crate::testing::test_clock::now();
    }
    SystemTime::now()
}

/// Time on a clock that only moves forward, for deadlines: tokio's, or the test's in test mode.
pub(crate) fn monotonic() -> Duration {
    if let Some(now) = STOPPED.get() {
        return now;
    }
    #[cfg(feature = "testing")]
    if crate::testing::is_enabled() {
        return now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default();
    }
    // A runtime whose time was paused and moved ahead may be the first to ask, so others can be
    // before `START`. The base keeps them apart instead of all at zero.
    const BASE: Duration = Duration::from_secs(1 << 40);
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    let now = tokio::time::Instant::now().into_std();
    let start = *START.get_or_init(|| now);
    (BASE + now.saturating_duration_since(start)) - start.saturating_duration_since(now)
}

/// Waits for `duration`, as `Effect.sleep`.
pub async fn sleep(duration: Duration) {
    #[cfg(feature = "testing")]
    if crate::testing::is_enabled() {
        return crate::testing::test_clock::sleep(duration).await;
    }
    tokio::time::sleep(duration).await
}

/// Runs `future` for at most `duration`, as `Effect.timeout`.
pub async fn timeout<F: Future>(duration: Duration, future: F) -> Result<F::Output, TimeoutError> {
    tokio::select! {
        biased;
        output = future => Ok(output),
        () = sleep(duration) => Err(TimeoutError),
    }
}

/// The error of [`timeout`], as Effect's `Cause.TimeoutError`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TimeoutError;

impl fmt::Display for TimeoutError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Operation timed out")
    }
}

impl std::error::Error for TimeoutError {}

#[cfg(test)]
mod tests {
    use super::*;

    /// Paused runtimes each have their own time, and any of them may be the first to ask.
    #[test]
    fn a_runtime_behind_the_first_to_ask_still_sees_time_pass() {
        for ahead in [3600, 0] {
            tokio::runtime::Builder::new_current_thread()
                .enable_time()
                .start_paused(true)
                .build()
                .unwrap()
                .block_on(async {
                    tokio::time::advance(Duration::from_secs(ahead)).await;
                    let before = monotonic();
                    tokio::time::advance(Duration::from_millis(100)).await;
                    assert_eq!(monotonic() - before, Duration::from_millis(100));
                });
        }
    }
}
