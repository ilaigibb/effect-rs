//! `effect/Schedule`: the delay before each repetition, and `Effect.retry` and `Effect.repeat`,
//! which step one.
//!
//! A schedule here has no input or output: it is the delay before repetition `n`, or the end.
//! `while`, `until` and `times` read the error or value in [`Options`], as Effect's options do.

use std::fmt;
use std::future::Future;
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

    /// `Schedule.recurs`: repeats at once, `times` times.
    pub fn recurs(times: u32) -> Self {
        Self::new(move |n| (n < times).then_some(Duration::ZERO))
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

    /// `Schedule.max`: repeats while both do, after the longer delay.
    pub fn max(self, other: Schedule) -> Self {
        Self::new(move |n| Some(self.delay(n)?.max(other.delay(n)?)))
    }

    /// `Schedule.min`: repeats while either does, after the shorter delay.
    pub fn min(self, other: Schedule) -> Self {
        Self::new(move |n| match (self.delay(n), other.delay(n)) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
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

/// `Schedule.Metadata`, as far as a schedule without input or output has one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Metadata {
    /// How many repetitions have started.
    pub attempt: u32,
}

type Predicate<Input> = Box<dyn FnMut(&Input) -> bool + Send>;

/// `Retry.Options` and `Repeat.Options`: when to go again, given the last error (retry) or value
/// (repeat). With no schedule, it goes again at once and without end.
pub struct Options<Input> {
    schedule: Option<Schedule>,
    times: Option<u32>,
    r#while: Option<Predicate<Input>>,
    until: Option<Predicate<Input>>,
}

impl<Input> Default for Options<Input> {
    fn default() -> Self {
        Self {
            schedule: None,
            times: None,
            r#while: None,
            until: None,
        }
    }
}

impl<Input> Options<Input> {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn schedule(mut self, schedule: Schedule) -> Self {
        self.schedule = Some(schedule);
        self
    }

    /// Goes again at most `times` times.
    pub fn times(mut self, times: u32) -> Self {
        self.times = Some(times);
        self
    }

    pub fn r#while(mut self, predicate: impl FnMut(&Input) -> bool + Send + 'static) -> Self {
        self.r#while = Some(Box::new(predicate));
        self
    }

    pub fn until(mut self, predicate: impl FnMut(&Input) -> bool + Send + 'static) -> Self {
        self.until = Some(Box::new(predicate));
        self
    }

    /// The delay before repetition `attempt` (from 1), or `None` to stop.
    fn step(&mut self, input: &Input, attempt: u32) -> Option<Duration> {
        let delay = match &self.schedule {
            Some(schedule) => schedule.delay(attempt - 1)?,
            None => Duration::ZERO,
        };
        let go = self.r#while.as_mut().is_none_or(|f| f(input))
            && !self.until.as_mut().is_some_and(|f| f(input))
            && self.times.is_none_or(|times| attempt <= times);
        go.then_some(delay)
    }
}

impl<Input> From<Schedule> for Options<Input> {
    fn from(schedule: Schedule) -> Self {
        Self::new().schedule(schedule)
    }
}

/// `Effect.retry`: runs `effect` again after each error, as `policy` says, and fails with the
/// last error once it stops. A panic is a defect, which is never retried.
pub async fn retry<A, E, F>(
    effect: impl FnMut() -> F,
    policy: impl Into<Options<E>>,
) -> Result<A, E>
where
    F: Future<Output = Result<A, E>>,
{
    retry_or_else(effect, policy, |error| async move { Err(error) }).await
}

/// `Effect.retryOrElse`: [`retry`], then `or_else` with the last error once the policy stops.
pub async fn retry_or_else<A, E, E2, F, G>(
    mut effect: impl FnMut() -> F,
    policy: impl Into<Options<E>>,
    or_else: impl FnOnce(E) -> G,
) -> Result<A, E2>
where
    F: Future<Output = Result<A, E>>,
    G: Future<Output = Result<A, E2>>,
{
    let mut policy = policy.into();
    let mut attempt = 0;
    loop {
        let error = match effect().await {
            Ok(value) => return Ok(value),
            Err(error) => error,
        };
        attempt += 1;
        let Some(delay) = policy.step(&error, attempt) else {
            return or_else(error).await;
        };
        crate::clock::sleep(delay).await;
    }
}

/// `Effect.repeat`: runs `effect` again after each success, as `policy` says, and succeeds with
/// the last value once it stops. The first error ends it.
pub async fn repeat<A, E, F>(
    effect: impl FnMut() -> F,
    policy: impl Into<Options<A>>,
) -> Result<A, E>
where
    F: Future<Output = Result<A, E>>,
{
    repeat_or_else(effect, policy, |error, _| async move { Err(error) }).await
}

/// `Effect.repeatOrElse`: [`repeat`], with `or_else` given the error that ended it, and the
/// metadata of the repetition it ended, or `None` when the first run failed.
pub async fn repeat_or_else<A, E, E2, F, G>(
    mut effect: impl FnMut() -> F,
    policy: impl Into<Options<A>>,
    or_else: impl FnOnce(E, Option<Metadata>) -> G,
) -> Result<A, E2>
where
    F: Future<Output = Result<A, E>>,
    G: Future<Output = Result<A, E2>>,
{
    let mut policy = policy.into();
    let mut attempt = 0;
    loop {
        let value = match effect().await {
            Ok(value) => value,
            Err(error) => {
                let meta = (attempt > 0).then_some(Metadata { attempt });
                return or_else(error, meta).await;
            }
        };
        attempt += 1;
        let Some(delay) = policy.step(&value, attempt) else {
            return Ok(value);
        };
        crate::clock::sleep(delay).await;
    }
}

/// `Effect.schedule`: runs `effect` after each of `schedule`'s delays, the first one included,
/// and succeeds with how many times it ran, which is what `recurs`, `spaced` and `forever`
/// output. The first error ends it.
pub async fn schedule<A, E, F>(mut effect: impl FnMut() -> F, schedule: Schedule) -> Result<u32, E>
where
    F: Future<Output = Result<A, E>>,
{
    let mut runs = 0;
    while let Some(delay) = schedule.delay(runs) {
        crate::clock::sleep(delay).await;
        effect().await?;
        runs += 1;
    }
    Ok(runs)
}

/// `Effect.delay`: `effect`, started after `duration`.
pub async fn delay<F: Future>(duration: Duration, effect: F) -> F::Output {
    crate::clock::sleep(duration).await;
    effect.await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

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

    fn delays(schedule: &Schedule) -> Vec<u64> {
        (0..)
            .map_while(|n| schedule.delay(n))
            .take(10)
            .map(|delay| delay.as_millis() as u64)
            .collect()
    }

    #[test]
    fn max_recurs_while_both_do_after_the_longer_delay() {
        let schedule = Schedule::exponential(Duration::from_millis(100)).max(Schedule::recurs(3));
        assert_eq!(delays(&schedule), [100, 200, 400]);
    }

    #[test]
    fn min_recurs_while_either_does_after_the_shorter_delay() {
        let capped = Schedule::exponential(Duration::from_millis(100))
            .min(Schedule::spaced(Duration::from_millis(300)));
        assert_eq!(delays(&capped)[..4], [100, 200, 300, 300]);
        let longer = Schedule::recurs(1).min(Schedule::spaced(Duration::from_millis(5)));
        assert_eq!(delays(&longer)[..3], [0, 5, 5]);
    }

    /// Counts calls, and fails or succeeds with the count, as Effect's tests' `Effect.sync(() => ++n)`.
    fn counter() -> (Arc<AtomicU32>, impl FnMut() -> std::future::Ready<u32>) {
        let n = Arc::new(AtomicU32::new(0));
        let counted = Arc::clone(&n);
        (n, move || {
            std::future::ready(counted.fetch_add(1, Ordering::SeqCst) + 1)
        })
    }

    fn failing() -> (
        Arc<AtomicU32>,
        impl FnMut() -> std::future::Ready<Result<(), u32>>,
    ) {
        let (n, mut next) = counter();
        (n, move || std::future::ready(Err(next().into_inner())))
    }

    fn succeeding() -> (
        Arc<AtomicU32>,
        impl FnMut() -> std::future::Ready<Result<u32, ()>>,
    ) {
        let (n, mut next) = counter();
        (n, move || std::future::ready(Ok(next().into_inner())))
    }

    #[tokio::test]
    async fn retry_does_nothing_on_success() {
        let (n, effect) = succeeding();
        retry(effect, Options::new().times(10000)).await.unwrap();
        assert_eq!(n.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn retry_until_retries_until_a_condition_is_true() {
        let (_, effect) = failing();
        assert_eq!(
            retry(effect, Options::new().until(|n| *n == 10)).await,
            Err(10)
        );
    }

    #[tokio::test]
    async fn retry_until_always_evaluates_at_least_once() {
        let (n, effect) = failing();
        retry(effect, Options::new().until(|_| true))
            .await
            .unwrap_err();
        assert_eq!(n.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn retry_while_retries_while_a_condition_is_true() {
        let (_, effect) = failing();
        assert_eq!(
            retry(effect, Options::new().r#while(|n| *n < 10)).await,
            Err(10)
        );
    }

    #[tokio::test]
    async fn retry_while_always_evaluates_at_least_once() {
        let (n, effect) = failing();
        retry(effect, Options::new().r#while(|_| false))
            .await
            .unwrap_err();
        assert_eq!(n.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn retry_schedule_retries_according_to_the_specified_schedule() {
        let (n, effect) = failing();
        retry(effect, Schedule::recurs(3)).await.unwrap_err();
        assert_eq!(n.load(Ordering::SeqCst), 4);
    }

    #[tokio::test]
    async fn retry_schedule_with_until() {
        let (n, effect) = failing();
        let policy = Options::new()
            .schedule(Schedule::recurs(3))
            .until(|n| *n == 3);
        retry(effect, policy).await.unwrap_err();
        assert_eq!(n.load(Ordering::SeqCst), 3);
    }

    #[tokio::test]
    async fn retry_schedule_with_while() {
        let (n, effect) = failing();
        let policy = Options::new()
            .schedule(Schedule::recurs(3))
            .r#while(|n| *n < 3);
        retry(effect, policy).await.unwrap_err();
        assert_eq!(n.load(Ordering::SeqCst), 3);
    }

    #[tokio::test]
    async fn retry_or_else_runs_the_fallback_with_the_last_error() {
        let (n, effect) = failing();
        let fallback = retry_or_else(effect, Schedule::recurs(2), |error| async move {
            Err::<(), _>(error * 10)
        });
        assert_eq!(fallback.await, Err(30));
        assert_eq!(n.load(Ordering::SeqCst), 3);
    }

    #[tokio::test]
    async fn schedule_returns_the_schedule_output_without_running_the_effect_after_completion() {
        let (n, effect) = succeeding();
        assert_eq!(schedule(effect, Schedule::recurs(3)).await, Ok(3));
        assert_eq!(n.load(Ordering::SeqCst), 3);
    }

    #[tokio::test]
    async fn schedule_fails_with_the_effects_error() {
        let (n, effect) = failing();
        assert_eq!(schedule(effect, Schedule::recurs(3)).await, Err(1));
        assert_eq!(n.load(Ordering::SeqCst), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn schedule_waits_before_every_run_the_first_included() {
        let start = tokio::time::Instant::now();
        let (_, effect) = succeeding();
        let spaced = Schedule::spaced(Duration::from_millis(100)).max(Schedule::recurs(3));
        schedule(effect, spaced).await.unwrap();
        assert_eq!(start.elapsed(), Duration::from_millis(300));
    }

    #[tokio::test(start_paused = true)]
    async fn delay_starts_the_effect_after_the_duration() {
        let start = tokio::time::Instant::now();
        let started = delay(Duration::from_millis(100), async { start.elapsed() }).await;
        assert_eq!(started, Duration::from_millis(100));
    }

    #[tokio::test(start_paused = true)]
    async fn retry_waits_as_the_schedule_says() {
        let start = tokio::time::Instant::now();
        let (_, effect) = failing();
        let policy = Schedule::exponential(Duration::from_millis(100)).max(Schedule::recurs(3));
        retry(effect, policy).await.unwrap_err();
        assert_eq!(start.elapsed(), Duration::from_millis(700));
    }

    #[tokio::test]
    async fn repeat_until_repeats_until_a_condition_is_true() {
        let (n, effect) = succeeding();
        assert_eq!(
            repeat(effect, Options::new().until(|n| *n == 10)).await,
            Ok(10)
        );
        assert_eq!(n.load(Ordering::SeqCst), 10);
    }

    #[tokio::test]
    async fn repeat_until_always_evaluates_at_least_once() {
        let (n, effect) = succeeding();
        repeat(effect, Options::new().until(|_| true))
            .await
            .unwrap();
        assert_eq!(n.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn repeat_while_repeats_while_a_condition_is_true() {
        let (_, effect) = succeeding();
        assert_eq!(
            repeat(effect, Options::new().r#while(|n| *n < 10)).await,
            Ok(10)
        );
    }

    #[tokio::test]
    async fn repeat_while_always_evaluates_at_least_once() {
        let (n, effect) = succeeding();
        repeat(effect, Options::new().r#while(|_| false))
            .await
            .unwrap();
        assert_eq!(n.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn repeat_times() {
        let (n, effect) = succeeding();
        assert_eq!(repeat(effect, Options::new().times(2)).await, Ok(3));
        assert_eq!(n.load(Ordering::SeqCst), 3);
    }

    // Effect answers the schedule's output, 3; a schedule here has none, so the last value.
    #[tokio::test]
    async fn repeat_schedule_repeats_according_to_the_specified_schedule() {
        let (n, effect) = succeeding();
        assert_eq!(repeat(effect, Schedule::recurs(3)).await, Ok(4));
        assert_eq!(n.load(Ordering::SeqCst), 4);
    }

    #[tokio::test]
    async fn repeat_schedule_with_until() {
        let (n, effect) = succeeding();
        let policy = Options::new()
            .schedule(Schedule::recurs(3))
            .until(|n| *n == 3);
        assert_eq!(repeat(effect, policy).await, Ok(3));
        assert_eq!(n.load(Ordering::SeqCst), 3);
    }

    #[tokio::test]
    async fn repeat_schedule_with_while() {
        let (n, effect) = succeeding();
        let policy = Options::new()
            .schedule(Schedule::recurs(3))
            .r#while(|n| *n < 3);
        assert_eq!(repeat(effect, policy).await, Ok(3));
        assert_eq!(n.load(Ordering::SeqCst), 3);
    }

    #[tokio::test]
    async fn repeat_or_else_passes_the_error_and_the_repetition_it_ended() {
        let (n, mut next) = counter();
        let effect = move || {
            let n = next().into_inner();
            std::future::ready(if n < 3 { Ok(n) } else { Err(42) })
        };
        let result = repeat_or_else(effect, Schedule::recurs(10), |error, meta| async move {
            assert_eq!(error, 42);
            assert_eq!(meta, Some(Metadata { attempt: 2 }));
            Ok::<_, ()>(0)
        });
        assert_eq!(result.await, Ok(0));
        assert_eq!(n.load(Ordering::SeqCst), 3);
    }

    #[tokio::test]
    async fn repeat_or_else_has_no_metadata_when_the_first_run_fails() {
        let result = repeat_or_else(
            || std::future::ready(Err::<(), _>(1)),
            Schedule::forever(),
            |_, meta| async move {
                assert_eq!(meta, None);
                Ok::<_, ()>(())
            },
        );
        result.await.unwrap();
    }
}
