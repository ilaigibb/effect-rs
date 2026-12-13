//! `effect/Clock`: the time a program reads and sleeps on.
//!
//! These are tokio's and the system's clocks. With the `testing` feature, in [test
//! mode](crate::testing::is_enabled), they follow the clock of the TypeScript test driving the
//! program instead, so `TestClock.adjust` there wakes sleeps here, in timestamp order.

use std::fmt;
use std::future::Future;
use std::time::{Duration, SystemTime};

/// The current time, as `Clock.currentTimeMillis`.
pub fn now() -> SystemTime {
    #[cfg(feature = "testing")]
    if crate::testing::is_enabled() {
        return crate::testing::test_clock::now();
    }
    SystemTime::now()
}

/// Time on a clock that only moves forward, for deadlines: tokio's, or the test's in test mode.
pub(crate) fn monotonic() -> Duration {
    #[cfg(feature = "testing")]
    if crate::testing::is_enabled() {
        return now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default();
    }
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    let now = tokio::time::Instant::now().into_std();
    now.saturating_duration_since(*START.get_or_init(|| now))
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
