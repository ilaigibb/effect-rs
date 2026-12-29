//! `effect/Schedule`: the delay before each repetition, and `Effect.retry` and `Effect.repeat`,
//! which step one.
//!
//! A schedule here has no input or output: it is the delays between repetitions, and the end.
//! `while`, `until` and `times` read the error or value in [`Options`], as Effect's options do.
//! Without them, `Schedule.map`, `identity`, `passthrough` and `concatResult` have nothing to do.
//!
//! ```ignore
//! use std::time::Duration;
//! use rsfx::schedule::Schedule;
//!
//! // 250 ms, 500 ms, 1 s and so on up to a minute, each a little off, five times.
//! let backoff = Schedule::exponential(Duration::from_millis(250))
//!     .min(Schedule::spaced(Duration::from_secs(60)))
//!     .jittered()
//!     .up_to_times(5);
//! ```

use std::fmt;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, TimeZone, Utc};

use crate::cron::Cron;

type StepFn = Box<dyn FnMut(Duration) -> Option<Duration> + Send>;

/// When to go again, and when to stop. Every `retry`, `repeat` or [`Step`] that uses one starts
/// it from the beginning, so one schedule can be cloned and shared.
#[derive(Clone)]
pub struct Schedule(Arc<dyn Fn() -> StepFn + Send + Sync>);

impl Schedule {
    /// `Schedule.fromStep`: `make` starts one use of the schedule, and what it returns is called
    /// before each repetition for the delay, or `None` to stop. It is given the time since a
    /// moment that stays the same for that use.
    pub fn from_step<S>(make: impl Fn() -> S + Send + Sync + 'static) -> Self
    where
        S: FnMut(Duration) -> Option<Duration> + Send + 'static,
    {
        Self(Arc::new(move || Box::new(make())))
    }

    /// From the metadata of each repetition, whose `duration` is still zero.
    fn from_metadata<S>(make: impl Fn() -> S + Send + Sync + 'static) -> Self
    where
        S: FnMut(Duration, Metadata) -> Option<Duration> + Send + 'static,
    {
        Self::from_step(move || {
            let mut step = make();
            let mut recurrences = Recurrences::default();
            move |now| step(now, recurrences.next(now, Duration::ZERO))
        })
    }

    /// `Schedule.forever`: repeats at once, without end.
    pub fn forever() -> Self {
        Self::spaced(Duration::ZERO)
    }

    /// `Schedule.once`: repeats at once, one time.
    pub fn once() -> Self {
        Self::recurs(1)
    }

    /// `Schedule.recurs`: repeats at once, `times` times.
    pub fn recurs(times: u32) -> Self {
        Self::forever().up_to_times(times)
    }

    /// `Schedule.spaced`: the same delay every time, from the end of one run to the next.
    pub fn spaced(delay: Duration) -> Self {
        Self::from_step(move || move |_| Some(delay))
    }

    /// `Schedule.fixed`: runs start every `interval`, however long each takes. After a run that
    /// takes longer the next starts at once; the ones it missed do not pile up.
    pub fn fixed(interval: Duration) -> Self {
        Self::from_step(move || {
            // When the first delay began, and when the last run was due.
            let mut state: Option<(Duration, Duration)> = None;
            move |now| {
                let Some((start, last_run)) = &mut state else {
                    state = Some((now, now.saturating_add(interval)));
                    return Some(interval);
                };
                let delay = match now > last_run.saturating_add(interval) {
                    true => Duration::ZERO,
                    false => until_boundary(now.saturating_sub(*start), interval),
                };
                *last_run = now.saturating_add(delay);
                Some(delay)
            }
        })
    }

    /// `Schedule.windowed`: time is cut in windows of `interval` from the first delay, and each
    /// run waits for the next window.
    pub fn windowed(interval: Duration) -> Self {
        Self::from_metadata(move || move |_, meta| Some(until_boundary(meta.elapsed, interval)))
    }

    /// `Schedule.exponential(base)`: `base`, then twice that, and so on.
    pub fn exponential(base: Duration) -> Self {
        Self::exponential_by(base, 2.0)
    }

    /// `Schedule.exponential(base, factor)`.
    pub fn exponential_by(base: Duration, factor: f64) -> Self {
        Self::from_metadata(move || {
            move |_, meta| {
                let exponent = (meta.attempt - 1).min(i32::MAX as u32) as i32;
                Some(scale(base, factor.powi(exponent)))
            }
        })
    }

    /// `Schedule.fibonacci`: `one`, `one` again, then each delay is the sum of the two before it.
    pub fn fibonacci(one: Duration) -> Self {
        Self::from_step(move || {
            let (mut previous, mut next) = (Duration::ZERO, one);
            move |_| {
                let delay = next;
                next = previous.saturating_add(next);
                previous = delay;
                Some(delay)
            }
        })
    }

    /// `Schedule.duration`: repeats one time, after `delay`.
    pub fn duration(delay: Duration) -> Self {
        Self::spaced(delay).up_to_times(1)
    }

    /// `Schedule.during`: repeats at once, until `duration` has passed.
    pub fn during(duration: Duration) -> Self {
        Self::forever().up_to_duration(duration)
    }

    /// `Schedule.cron`: waits until the next time that matches `cron`, by the wall clock. It stops
    /// when none comes, where Effect dies.
    ///
    /// Matches that pass while a run goes on are skipped. [`Self::delay`] answers the wait from now
    /// to the next match for every `n`.
    pub fn cron<Tz>(cron: Cron<Tz>) -> Self
    where
        Tz: TimeZone + Send + Sync + 'static,
    {
        Self::from_step(move || {
            let mut step = cron_step(cron.clone());
            // Not the time a step is given: `delay` makes that one up.
            move |_| step(crate::clock::monotonic(), crate::clock::now().into())
        })
    }

    /// `Schedule.max`: repeats while both do, after the longer delay.
    pub fn max(self, other: Schedule) -> Self {
        Self::from_step(move || {
            let (mut left, mut right) = (self.start(), other.start());
            move |now| {
                let (left, right) = (left(now), right(now));
                Some(left?.max(right?))
            }
        })
    }

    /// `Schedule.min`: repeats while either does, after the shorter delay.
    pub fn min(self, other: Schedule) -> Self {
        Self::from_step(move || {
            let mut sides = [Some(self.start()), Some(other.start())];
            move |now| {
                let delays = sides.each_mut().map(|side| {
                    let delay = side.as_mut()?(now);
                    if delay.is_none() {
                        *side = None;
                    }
                    delay
                });
                delays.into_iter().flatten().min()
            }
        })
    }

    /// `Schedule.concat`: this schedule until it stops, then `other` from its beginning.
    pub fn concat(self, other: Schedule) -> Self {
        Self::from_step(move || {
            let mut left = Some(self.start());
            let mut right: Option<StepFn> = None;
            let other = other.clone();
            move |now| {
                if let Some(step) = &mut left {
                    match step(now) {
                        Some(delay) => return Some(delay),
                        None => left = None,
                    }
                }
                right.get_or_insert_with(|| other.start())(now)
            }
        })
    }

    /// `Schedule.while`: stops once `predicate` answers false.
    pub fn r#while(self, predicate: impl Fn(Metadata) -> bool + Send + Sync + 'static) -> Self {
        self.and_then(move |meta| predicate(meta).then_some(meta.duration))
    }

    /// `Schedule.upTo({ times })`: repeats at most `times` times.
    pub fn up_to_times(self, times: u32) -> Self {
        self.r#while(move |meta| meta.attempt <= times)
    }

    /// `Schedule.upTo({ duration })`: stops once `duration` has passed since the first delay
    /// began. The last delay may end after it.
    pub fn up_to_duration(self, duration: Duration) -> Self {
        self.r#while(move |meta| meta.elapsed <= duration)
    }

    /// `Schedule.modifyDelay`: waits what `f` answers instead.
    pub fn modify_delay(self, f: impl Fn(Metadata) -> Duration + Send + Sync + 'static) -> Self {
        self.and_then(move |meta| Some(f(meta)))
    }

    /// `Schedule.addDelay`: waits what `f` answers on top.
    pub fn add_delay(self, f: impl Fn(Metadata) -> Duration + Send + Sync + 'static) -> Self {
        self.modify_delay(move |meta| meta.duration.saturating_add(f(meta)))
    }

    /// `Schedule.jittered`: each delay is between 80% and 120% of what it was, at random, so
    /// programs that failed together do not all come back at once.
    pub fn jittered(self) -> Self {
        self.modify_delay(|meta| scale(meta.duration, 0.8 + 0.4 * crate::random::next()))
    }

    /// `Schedule.tap`: calls `f` before each delay, such as to log it.
    pub fn tap(self, f: impl Fn(Metadata) + Send + Sync + 'static) -> Self {
        self.modify_delay(move |meta| {
            f(meta);
            meta.duration
        })
    }

    /// Replaces each delay with what `f` answers, `None` to stop.
    fn and_then(self, f: impl Fn(Metadata) -> Option<Duration> + Send + Sync + 'static) -> Self {
        let f = Arc::new(f);
        Self::from_step(move || {
            let (mut step, f) = (self.start(), f.clone());
            let mut recurrences = Recurrences::default();
            move |now| {
                let delay = step(now)?;
                f(recurrences.next(now, delay))
            }
        })
    }

    fn start(&self) -> StepFn {
        (self.0)()
    }

    /// `Schedule.toStepWithMetadata`: steps the schedule by hand, for a loop [`retry`] and
    /// [`repeat`] do not fit. Unlike Effect's, a step does not wait: sleep its `duration`.
    pub fn to_step(&self) -> Step {
        Step {
            step: self.start(),
            recurrences: Recurrences::default(),
        }
    }

    /// The delay before repetition `n` (from 0) if every run took no time, or `None` when it
    /// stops first. For a count that outlives the process; a loop steps [`Self::to_step`]. It steps
    /// through every repetition up to `n`, so a [`tap`](Self::tap) sees them all.
    pub fn delay(&self, n: u32) -> Option<Duration> {
        let mut step = self.start();
        let mut now = Duration::ZERO;
        for _ in 0..n {
            now = now.saturating_add(step(now)?);
        }
        step(now)
    }
}

impl fmt::Debug for Schedule {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Schedule(..)")
    }
}

/// [`Schedule::cron`]'s step, given the monotonic and the wall clock.
fn cron_step<Tz: TimeZone>(
    cron: Cron<Tz>,
) -> impl FnMut(Duration, DateTime<Utc>) -> Option<Duration> {
    // The match last waited for, and when that wait ends.
    let mut last: Option<(DateTime<Utc>, Duration)> = None;
    move |monotonic, now| {
        let mut next = cron.next(now)?;
        // The clocks drift apart, so a long wait can end just before its match. It had its run.
        if last.is_some_and(|(at, end)| at == next && monotonic >= end) {
            next = cron.next(next)?;
        }
        let delay = (next - now).to_std().ok()?;
        last = Some((next, monotonic.saturating_add(delay)));
        Some(delay)
    }
}

/// `duration` times `factor`. Past what a `Duration` holds it stays at the longest, and what is
/// negative or no number is no delay, as in Effect.
fn scale(duration: Duration, factor: f64) -> Duration {
    let seconds = duration.as_secs_f64() * factor;
    // Not `seconds <= 0.0`, which a NaN would pass.
    if seconds > 0.0 {
        Duration::try_from_secs_f64(seconds).unwrap_or(Duration::MAX)
    } else {
        Duration::ZERO
    }
}

/// From `elapsed` to the next multiple of `interval`, a whole one when it is on a multiple.
fn until_boundary(elapsed: Duration, interval: Duration) -> Duration {
    let Some(past) = elapsed.as_nanos().checked_rem(interval.as_nanos()) else {
        return Duration::ZERO;
    };
    interval - Duration::from_nanos_u128(past)
}

/// `Schedule.Metadata`, as far as a schedule without input or output has one.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Metadata {
    /// Which repetition this is, from 1.
    pub attempt: u32,
    /// Since the first delay began.
    pub elapsed: Duration,
    /// Since the delay before this one began; zero for the first.
    pub elapsed_since_previous: Duration,
    /// The delay before this repetition.
    pub duration: Duration,
}

/// Counts a schedule's repetitions, as Effect's `metadataFn`.
#[derive(Default)]
struct Recurrences {
    attempt: u32,
    /// The first and the last time asked.
    times: Option<(Duration, Duration)>,
}

impl Recurrences {
    fn next(&mut self, now: Duration, duration: Duration) -> Metadata {
        let (start, previous) = self.times.unwrap_or((now, now));
        self.times = Some((start, now));
        self.attempt = self.attempt.saturating_add(1);
        Metadata {
            attempt: self.attempt,
            elapsed: now.saturating_sub(start),
            elapsed_since_previous: now.saturating_sub(previous),
            duration,
        }
    }
}

/// One use of a [`Schedule`], from [`Schedule::to_step`].
pub struct Step {
    step: StepFn,
    recurrences: Recurrences,
}

impl Step {
    /// The next repetition, whose `duration` the caller waits, or `None` to stop.
    #[allow(
        clippy::should_implement_trait,
        reason = "it reads the clock, so it is no sequence"
    )]
    pub fn next(&mut self) -> Option<Metadata> {
        self.next_at(crate::clock::monotonic())
    }

    fn next_at(&mut self, now: Duration) -> Option<Metadata> {
        let delay = (self.step)(now)?;
        Some(self.recurrences.next(now, delay))
    }
}

impl fmt::Debug for Step {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Step(..)")
    }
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

    #[cfg(feature = "workflow")]
    pub(crate) fn has_schedule(&self) -> bool {
        self.schedule.is_some()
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

    /// Starts the policy: what it returns is given each error or value, and answers the
    /// repetition to wait for, or `None` to stop.
    fn start(self) -> impl FnMut(&Input) -> Option<Metadata> + Send {
        let mut step = self.start_at();
        move |input| step(crate::clock::monotonic(), input)
    }

    /// [`Self::start`], told the time as [`Schedule::from_step`] is.
    pub(crate) fn start_at(mut self) -> impl FnMut(Duration, &Input) -> Option<Metadata> + Send {
        let mut step = self.schedule.unwrap_or_else(Schedule::forever).to_step();
        move |now, input| {
            let meta = step.next_at(now)?;
            let go = self.r#while.as_mut().is_none_or(|f| f(input))
                && !self.until.as_mut().is_some_and(|f| f(input))
                && self.times.is_none_or(|times| meta.attempt <= times);
            go.then_some(meta)
        }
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
    let mut step = policy.into().start();
    loop {
        let error = match effect().await {
            Ok(value) => return Ok(value),
            Err(error) => error,
        };
        let Some(meta) = step(&error) else {
            return or_else(error).await;
        };
        crate::clock::sleep(meta.duration).await;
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
    let mut step = policy.into().start();
    let mut meta = None;
    loop {
        let value = match effect().await {
            Ok(value) => value,
            Err(error) => return or_else(error, meta).await,
        };
        let Some(next) = step(&value) else {
            return Ok(value);
        };
        meta = Some(next);
        crate::clock::sleep(next.duration).await;
    }
}

/// `Effect.schedule`: runs `effect` after each of `schedule`'s delays, the first one included,
/// and succeeds with how many times it ran, which is what `recurs`, `spaced` and `forever`
/// output. The first error ends it.
pub async fn schedule<A, E, F>(mut effect: impl FnMut() -> F, schedule: Schedule) -> Result<u32, E>
where
    F: Future<Output = Result<A, E>>,
{
    let mut step = schedule.to_step();
    let mut runs: u32 = 0;
    while let Some(meta) = step.next() {
        crate::clock::sleep(meta.duration).await;
        effect().await?;
        runs = runs.saturating_add(1);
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
    fn a_factor_that_gives_no_delay_repeats_at_once() {
        for factor in [-2.0, f64::NAN] {
            let schedule = Schedule::exponential_by(Duration::from_millis(100), factor);
            assert_eq!(delays(&schedule)[..2], [100, 0]);
        }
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
    fn max_asks_both_sides_after_one_stopped() {
        let asked = Arc::new(AtomicU32::new(0));
        let counted = asked.clone();
        let other = Schedule::forever().tap(move |_| {
            counted.fetch_add(1, Ordering::SeqCst);
        });
        assert_eq!(Schedule::recurs(0).max(other).delay(0), None);
        assert_eq!(asked.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn min_recurs_while_either_does_after_the_shorter_delay() {
        let capped = Schedule::exponential(Duration::from_millis(100))
            .min(Schedule::spaced(Duration::from_millis(300)));
        assert_eq!(delays(&capped)[..4], [100, 200, 300, 300]);
        let longer = Schedule::recurs(1).min(Schedule::spaced(Duration::from_millis(5)));
        assert_eq!(delays(&longer)[..3], [0, 5, 5]);
    }

    /// The delays when every run takes `run`, up to ten, driven by hand as Effect's `toStep`.
    fn delays_with(schedule: &Schedule, run: Duration) -> Vec<u64> {
        let mut step = schedule.start();
        let mut now = Duration::from_secs(7);
        std::iter::from_fn(|| {
            let delay = step(now)?;
            now += delay + run;
            Some(delay.as_millis() as u64)
        })
        .take(10)
        .collect()
    }

    const fn ms(millis: u64) -> Duration {
        Duration::from_millis(millis)
    }

    #[test]
    fn fixed_and_windowed_wait_for_the_boundary() {
        let (fixed, windowed) = (Schedule::fixed(ms(1000)), Schedule::windowed(ms(1000)));
        for schedule in [&fixed, &windowed] {
            assert_eq!(delays_with(schedule, Duration::ZERO), [1000; 10]);
            assert_eq!(delays_with(schedule, ms(500))[..4], [1000, 500, 500, 500]);
        }
        // Too slow for the interval: `fixed` catches up, `windowed` waits for the next window.
        assert_eq!(delays_with(&fixed, ms(1500))[..4], [1000, 0, 0, 0]);
        assert_eq!(delays_with(&windowed, ms(1500))[..4], [1000, 500, 500, 500]);
    }

    #[test]
    fn a_zero_interval_repeats_at_once() {
        assert_eq!(delays(&Schedule::fixed(Duration::ZERO)), [0; 10]);
        assert_eq!(delays(&Schedule::windowed(Duration::ZERO)), [0; 10]);
    }

    #[test]
    fn the_longest_durations_never_overflow() {
        for schedule in [
            Schedule::fixed(Duration::MAX),
            Schedule::windowed(Duration::MAX),
            Schedule::fibonacci(Duration::MAX),
            Schedule::spaced(Duration::MAX).add_delay(|meta| meta.duration),
            Schedule::spaced(Duration::MAX).jittered(),
        ] {
            assert!(schedule.delay(3).is_some());
        }
    }

    #[test]
    fn fibonacci_repeats_the_initial_delay() {
        let delays = delays(&Schedule::fibonacci(ms(100)));
        assert_eq!(delays[..5], [100, 100, 200, 300, 500]);
    }

    #[test]
    fn duration_and_once_recur_one_time() {
        assert_eq!(delays(&Schedule::duration(ms(1000))), [1000]);
        assert_eq!(delays(&Schedule::once()), [0]);
    }

    #[test]
    fn during_and_up_to_duration_stop_after_the_duration() {
        // Asked at 0, 500, 1000 (still within) and 1500 ms.
        assert_eq!(delays_with(&Schedule::during(ms(1000)), ms(500)), [0; 3]);
        let spaced = Schedule::spaced(ms(500)).up_to_duration(ms(1000));
        assert_eq!(delays(&spaced), [500; 3]);
    }

    #[test]
    fn up_to_limits_by_the_first_exhausted() {
        let schedule = Schedule::spaced(ms(10))
            .up_to_duration(Duration::from_secs(3600))
            .up_to_times(1);
        assert_eq!(delays(&schedule), [10]);
    }

    #[test]
    fn concat_starts_the_other_when_the_first_stops() {
        let left = Schedule::fixed(ms(500)).up_to_times(2);
        // `fixed` counts from where it starts, not from where `left` did.
        let schedule = left.concat(Schedule::fixed(ms(1000)).up_to_times(2));
        assert_eq!(delays_with(&schedule, ms(100)), [500, 400, 1000, 900]);
    }

    #[test]
    fn min_keeps_a_completed_side_stopped() {
        // Would go on again if it were asked after it stopped.
        let flicker = Schedule::spaced(ms(10)).r#while(|meta| meta.attempt != 2);
        let schedule = flicker.min(Schedule::spaced(ms(100)));
        assert_eq!(delays(&schedule)[..4], [10, 100, 100, 100]);
    }

    #[test]
    fn combinators_see_the_full_metadata() {
        let schedule = Schedule::spaced(ms(250)).add_delay(|meta| meta.elapsed_since_previous);
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let tapped = seen.clone();
        let mut step = schedule
            .tap(move |meta| tapped.lock().unwrap().push(meta))
            .start();
        step(ms(1000));
        step(ms(1250));
        let meta = |attempt, elapsed, duration| Metadata {
            attempt,
            elapsed,
            elapsed_since_previous: elapsed,
            duration,
        };
        assert_eq!(
            *seen.lock().unwrap(),
            [meta(1, ms(0), ms(250)), meta(2, ms(250), ms(500))]
        );
    }

    #[test]
    fn jittered_keeps_delays_within_a_fifth_and_the_end() {
        let schedule = Schedule::spaced(ms(1000)).jittered().up_to_times(200);
        let delays: Vec<_> = (0..200).map(|n| schedule.delay(n).unwrap()).collect();
        assert!(delays.iter().all(|d| (ms(800)..=ms(1200)).contains(d)));
        assert!(delays.iter().any(|d| *d < ms(900)) && delays.iter().any(|d| *d > ms(1100)));
        assert_eq!(schedule.delay(200), None);
    }

    /// The first `n` times `cron` recurs from `from`, when runs take no time.
    fn cron_times<Tz: TimeZone>(cron: &Cron<Tz>, from: &str, n: usize) -> Vec<String> {
        let mut step = cron_step(cron.clone());
        let start: DateTime<Utc> = from.parse().unwrap();
        let mut elapsed = Duration::ZERO;
        std::iter::from_fn(|| {
            elapsed += step(elapsed, start + elapsed)?;
            Some((start + elapsed).format("%F %T").to_string())
        })
        .take(n)
        .collect()
    }

    #[test]
    fn cron_recurs_on_its_matches() {
        let times = |expression, n| {
            let cron = Cron::parse(expression, Utc).unwrap();
            cron_times(&cron, "2024-01-01T00:00:35Z", n)
        };
        assert_eq!(
            times("*/2 * * * *", 3),
            [
                "2024-01-01 00:02:00",
                "2024-01-01 00:04:00",
                "2024-01-01 00:06:00"
            ]
        );
        assert_eq!(
            times("*/3 * * * * *", 3),
            [
                "2024-01-01 00:00:36",
                "2024-01-01 00:00:39",
                "2024-01-01 00:00:42"
            ]
        );
        assert_eq!(
            times("30 4 5,15 * WED", 6),
            [
                "2024-01-03 04:30:00",
                "2024-01-05 04:30:00",
                "2024-01-10 04:30:00",
                "2024-01-15 04:30:00",
                "2024-01-17 04:30:00",
                "2024-01-24 04:30:00"
            ]
        );
    }

    #[test]
    fn cron_honors_on_dst_overlap_across_a_fold() {
        let cron = Cron::parse("*/5 * * * *", chrono_tz::Europe::Berlin).unwrap();
        assert_eq!(
            cron_times(&cron, "2026-10-25T00:55:00Z", 2),
            ["2026-10-25 02:00:00", "2026-10-25 02:05:00"]
        );
        let both = cron.on_dst_overlap(crate::cron::DstOverlapPolicy::Both);
        assert_eq!(
            cron_times(&both, "2026-10-25T00:55:00Z", 2),
            ["2026-10-25 01:00:00", "2026-10-25 01:05:00"]
        );
    }

    #[test]
    fn cron_runs_once_for_a_match_its_wait_ends_just_before() {
        let mut step = cron_step(Cron::parse("0 4 * * *", Utc).unwrap());
        let at = |time: &str| time.parse::<DateTime<Utc>>().unwrap();
        let day = Duration::from_secs(24 * 3600);
        assert_eq!(step(ms(0), at("2024-01-01T04:00:00Z")), Some(day));
        // Asked before the wait is over, as beside a shorter schedule in `min`.
        let early = step(ms(1000), at("2024-01-01T04:00:01Z"));
        assert_eq!(early, Some(day - ms(1000)));
        // The wall clock went a second slower than the monotonic one that day.
        let after = step(day, at("2024-01-02T03:59:59Z"));
        assert_eq!(after, Some(day + ms(1000)));
        // A wall clock set back to before other matches does not stall it.
        let back = step(day * 2 + ms(1000), at("2024-01-01T03:00:00Z"));
        assert_eq!(back, Some(ms(3_600_000)));
    }

    #[test]
    fn cron_stops_when_nothing_matches() {
        let cron = Schedule::cron(Cron::parse("0 0 30 2 *", Utc).unwrap());
        assert_eq!(cron.delay(0), None);
        assert!(cron.to_step().next().is_none());
    }

    #[test]
    fn delay_of_cron_is_the_wait_to_the_next_match() {
        let schedule = Schedule::cron(Cron::parse("* * * * * *", Utc).unwrap()).up_to_times(3);
        for n in 0..3 {
            assert!(schedule.delay(n).unwrap() <= ms(1000));
        }
        assert_eq!(schedule.delay(3), None);
    }

    #[tokio::test]
    async fn cron_waits_for_the_match_by_the_wall_clock() {
        let every_second = Cron::parse("* * * * * *", Utc).unwrap();
        let due = every_second.next(crate::clock::now()).unwrap();
        let run = || std::future::ready(Ok::<_, ()>(()));
        schedule(run, Schedule::cron(every_second).up_to_times(1))
            .await
            .unwrap();
        // A little less for the two clocks' own rounding.
        assert!(DateTime::<Utc>::from(crate::clock::now()) > due - ms(20));
    }

    #[tokio::test(start_paused = true)]
    async fn each_use_starts_from_the_beginning() {
        let policy = Schedule::fibonacci(ms(100)).up_to_times(3);
        for _ in 0..2 {
            let start = tokio::time::Instant::now();
            retry(failing().1, policy.clone()).await.unwrap_err();
            assert_eq!(start.elapsed(), ms(400));
        }
    }

    #[tokio::test(start_paused = true)]
    async fn fixed_starts_runs_on_the_interval() {
        let start = tokio::time::Instant::now();
        let run = || delay(ms(300), std::future::ready(Ok::<_, ()>(())));
        repeat(run, Schedule::fixed(ms(1000)).up_to_times(3))
            .await
            .unwrap();
        // The first delay begins at 300 ms, so runs start at 1300, 2300 and 3300.
        assert_eq!(start.elapsed(), ms(3600));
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
            assert_eq!(meta.map(|meta| meta.attempt), Some(2));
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
