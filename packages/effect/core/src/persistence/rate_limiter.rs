//! `effect/persistence/RateLimiter` with its memory store, as far as
//! [`HttpClient::with_rate_limiter`](crate::http::HttpClient::with_rate_limiter) uses it: the
//! fixed-window algorithm, waiting when the window is full.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, UNIX_EPOCH};

use crate::clock;

/// Counters by key, in memory, as `RateLimiter.layer` over `RateLimiter.layerStoreMemory`. Clones
/// share the counters.
#[derive(Clone, Debug, Default)]
pub struct RateLimiter {
    counters: Arc<Mutex<HashMap<String, Counter>>>,
}

#[derive(Debug)]
struct Counter {
    count: f64,
    /// Epoch milliseconds.
    expires_at: f64,
}

impl RateLimiter {
    pub fn memory() -> Self {
        Self::default()
    }

    /// `consume` with `onExceeded: "delay"` and the fixed window: takes `tokens` for `key` and
    /// gives how long to wait before using them, so that at most `limit` go out per `window`.
    pub fn consume(&self, key: &str, limit: u32, window: Duration, tokens: u32) -> Duration {
        let limit = f64::from(limit.max(1));
        let tokens = f64::from(tokens);
        let window = window.max(Duration::from_millis(1)).as_secs_f64() * 1000.0;
        let refill = window / limit;
        let now = now_millis();
        let mut counters = self.counters.lock().unwrap_or_else(|e| e.into_inner());
        let counter = counters.entry(key.to_owned()).or_insert(Counter {
            count: 0.0,
            expires_at: now,
        });
        if counter.expires_at <= now {
            *counter = Counter {
                count: 0.0,
                expires_at: now,
            };
        }
        counter.count += tokens;
        counter.expires_at += refill * tokens;
        let ttl = counter.expires_at - now;
        let elapsed = counter.count * refill - ttl;
        let window_number = ((counter.count - 1.0) / limit).floor();
        let remaining = window_number * window - elapsed;
        Duration::from_secs_f64(remaining.max(0.0) / 1000.0)
    }
}

pub(crate) fn now_millis() -> f64 {
    clock::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |since| since.as_secs_f64() * 1000.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waits_for_the_next_window_once_full() {
        let limiter = RateLimiter::memory();
        let window = Duration::from_secs(60);
        for _ in 0..3 {
            assert_eq!(limiter.consume("api", 3, window, 1), Duration::ZERO);
        }
        let delay = limiter.consume("api", 3, window, 1);
        assert!(
            delay > Duration::from_secs(59) && delay <= window,
            "{delay:?}"
        );
        assert_eq!(limiter.consume("other", 3, window, 1), Duration::ZERO);
    }
}
