//! `effect/Schedule`, as far as retries use it: the delay before each repetition.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

/// The delay before repetition `n` (from 0), or `None` to stop.
#[derive(Clone)]
pub struct Schedule(Arc<dyn Fn(u32) -> Option<Duration> + Send + Sync>);

impl Schedule {
    pub fn new(delay: impl Fn(u32) -> Option<Duration> + Send + Sync + 'static) -> Self {
        Self(Arc::new(delay))
    }

    /// `Schedule.forever`: repeats at once, without end.
    pub fn forever() -> Self {
        Self::new(|_| Some(Duration::ZERO))
    }

    /// `Schedule.spaced`: the same delay every time.
    pub fn spaced(delay: Duration) -> Self {
        Self::new(move |_| Some(delay))
    }

    /// `Schedule.exponential(base)`: `base`, then twice that, and so on.
    pub fn exponential(base: Duration) -> Self {
        Self::exponential_by(base, 2.0)
    }

    /// `Schedule.exponential(base, factor)`.
    pub fn exponential_by(base: Duration, factor: f64) -> Self {
        // Past what a `Duration` holds the delay stays at its longest; a zero base stays zero.
        Self::new(move |n| {
            let factor = factor.powi(n.min(i32::MAX as u32) as i32);
            Some(match base.is_zero() {
                true => Duration::ZERO,
                false => Duration::try_from_secs_f64(base.as_secs_f64() * factor)
                    .unwrap_or(Duration::MAX),
            })
        })
    }

    pub fn delay(&self, n: u32) -> Option<Duration> {
        (self.0)(n)
    }
}

impl fmt::Debug for Schedule {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Schedule(..)")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exponential_never_panics() {
        assert_eq!(
            Schedule::exponential(Duration::ZERO).delay(5000),
            Some(Duration::ZERO)
        );
        assert_eq!(
            Schedule::exponential(Duration::from_millis(250)).delay(5000),
            Some(Duration::MAX)
        );
    }

    #[test]
    fn exponential_doubles() {
        let schedule = Schedule::exponential(Duration::from_millis(250));
        let delays: Vec<_> = (0..3).map(|n| schedule.delay(n).unwrap()).collect();
        assert_eq!(delays, [250, 500, 1000].map(Duration::from_millis).to_vec());
    }
}
