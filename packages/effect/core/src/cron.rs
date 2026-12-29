//! `effect/Cron`: schedules written as cron expressions, and the times that match them.
//!
//! A [`Cron`] reads the calendar of its time zone, any `chrono::TimeZone`: `Utc`, a
//! `FixedOffset`, `Local`, or a named zone of the `chrono-tz` crate. The times it takes and
//! answers are instants, in UTC, as Effect's are `Date`s.
//!
//! ```ignore
//! use rsfx::cron::Cron;
//! use rsfx::schedule::Schedule;
//!
//! let weekday_mornings = Cron::parse("0 9 * * MON-FRI", chrono_tz::Europe::Berlin)?;
//! let next = weekday_mornings.next(rsfx::clock::now());
//! rsfx::schedule(backup, Schedule::cron(weekday_mornings)).await?;
//! ```

use std::{fmt, iter};

use chrono::{DateTime, Datelike, Days, FixedOffset, NaiveDate, NaiveDateTime, NaiveTime};
use chrono::{Offset, TimeDelta, TimeZone, Timelike, Utc};

/// `Cron.DstOverlapPolicy`: which occurrence of a local time counts when clocks move back and the
/// time comes twice.
///
/// A local time that clocks skip when they move forward runs after the gap instead, under every
/// policy: 02:30 becomes 03:30.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum DstOverlapPolicy {
    /// The first, before the clocks change.
    #[default]
    Earlier,
    /// The second, after the clocks change.
    Later,
    Both,
}

/// `Cron.CronParseError`: why an expression, or the [`Fields`] given to [`Cron::make`], is none.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CronParseError {
    pub message: String,
    /// The part of the expression at fault, or `None` from [`Cron::make`].
    pub input: Option<String>,
}

impl fmt::Display for CronParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.input {
            Some(input) => write!(f, "{}: `{input}`", self.message),
            None => f.write_str(&self.message),
        }
    }
}

impl std::error::Error for CronParseError {}

/// What [`Cron::make`] takes: the values each field allows. An empty one allows them all.
///
/// ```ignore
/// let fields = Fields { minutes: &[0, 30], hours: &[9], ..Fields::default() };
/// ```
#[derive(Clone, Copy, Debug)]
pub struct Fields<'a> {
    /// Only second 0 by default.
    pub seconds: &'a [u32],
    pub minutes: &'a [u32],
    pub hours: &'a [u32],
    /// Of the month, from 1.
    pub days: &'a [u32],
    /// From 1.
    pub months: &'a [u32],
    /// From 0, Sunday. 7 is Sunday too.
    pub weekdays: &'a [u32],
    /// Whether a date must match both `days` and `weekdays` when neither is empty, instead of
    /// either one.
    pub and: bool,
}

impl Default for Fields<'_> {
    fn default() -> Self {
        Self {
            seconds: &[0],
            minutes: &[],
            hours: &[],
            days: &[],
            months: &[],
            weekdays: &[],
            and: false,
        }
    }
}

/// A cron schedule in the time zone `Tz`. Two are equal when they allow the same values in the
/// same zone, however they were written.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Cron<Tz> {
    seconds: Field,
    minutes: Field,
    hours: Field,
    days: Field,
    months: Field,
    weekdays: Field,
    and: bool,
    on_dst_overlap: DstOverlapPolicy,
    tz: Tz,
}

impl<Tz: TimeZone> Cron<Tz> {
    /// `Cron.parse`: five fields (minute, hour, day of month, month, weekday), or six with seconds
    /// first. Each takes `*`, values, ranges (`1-5`), steps (`*/15`) and lists of them (`0,30`),
    /// and months and weekdays take names (`JAN`, `MON`).
    ///
    /// When both days are restricted a date needs to match only one, unless either starts with `*`.
    pub fn parse(expression: &str, tz: Tz) -> Result<Self, CronParseError> {
        let segments: Vec<_> = expression.split_whitespace().collect();
        let (seconds, [minutes, hours, days, months, weekdays]) = match segments[..] {
            [a, b, c, d, e] => ("0", [a, b, c, d, e]),
            [seconds, a, b, c, d, e] => (seconds, [a, b, c, d, e]),
            _ => {
                return Err(CronParseError {
                    message: "Invalid number of segments in cron expression".to_owned(),
                    input: Some(expression.to_owned()),
                });
            }
        };
        let wildcard = days.starts_with('*') || weekdays.starts_with('*');
        let mut cron = Self {
            seconds: SECONDS.parse(seconds)?,
            minutes: MINUTES.parse(minutes)?,
            hours: HOURS.parse(hours)?,
            days: DAYS.parse(days)?,
            months: MONTHS.parse(months)?,
            weekdays: WEEKDAYS.parse(weekdays)?,
            and: false,
            on_dst_overlap: DstOverlapPolicy::default(),
            tz,
        };
        cron.and = wildcard && cron.days.restricted && cron.weekdays.restricted;
        Ok(cron)
    }

    /// `Cron.make`: from the values each field allows. Fails on one that is out of range, where
    /// Effect throws a `RangeError`.
    pub fn make(fields: Fields<'_>, tz: Tz) -> Result<Self, CronParseError> {
        Ok(Self {
            seconds: SECONDS.make(fields.seconds)?,
            minutes: MINUTES.make(fields.minutes)?,
            hours: HOURS.make(fields.hours)?,
            days: DAYS.make(fields.days)?,
            months: MONTHS.make(fields.months)?,
            weekdays: WEEKDAYS.make(fields.weekdays)?,
            and: fields.and,
            on_dst_overlap: DstOverlapPolicy::default(),
            tz,
        })
    }

    /// The `onDstOverlap` option: which occurrences count when clocks move back, the first unless
    /// this says otherwise.
    pub fn on_dst_overlap(mut self, policy: DstOverlapPolicy) -> Self {
        self.on_dst_overlap = policy;
        self
    }

    /// `Cron.match`: whether `at` matches, by its whole second. A local time that comes twice
    /// matches both times, whatever the [`DstOverlapPolicy`].
    pub fn r#match(&self, at: impl Into<DateTime<Utc>>) -> bool {
        self.wall(at.into().naive_utc()).is_some_and(|wall| {
            self.seconds.has(wall.second())
                && self.minutes.has(wall.minute())
                && self.hours.has(wall.hour())
                && self.has_date(wall.date())
        })
    }

    /// `Cron.next`: the first match after `after`, never `after` itself. `None` when none comes,
    /// such as for 30 February, where Effect throws.
    pub fn next(&self, after: impl Into<DateTime<Utc>>) -> Option<DateTime<Utc>> {
        self.search(after.into(), false)
    }

    /// `Cron.prev`: the last match before `before`, never `before` itself, or `None`.
    pub fn prev(&self, before: impl Into<DateTime<Utc>>) -> Option<DateTime<Utc>> {
        self.search(before.into(), true)
    }

    /// `Cron.sequence`: every match after `after`. It has no end, unless nothing matches.
    pub fn sequence(&self, after: impl Into<DateTime<Utc>>) -> impl Iterator<Item = DateTime<Utc>> {
        let mut at = after.into();
        iter::from_fn(move || {
            at = self.next(at)?;
            Some(at)
        })
    }

    /// `Cron.format`: the expression, without seconds when they are only 0. It drops the time
    /// zone, the [`DstOverlapPolicy`] and [`Fields::and`], so parsing it may not give an equal
    /// schedule.
    pub fn format(&self) -> String {
        let expression = self.format_with_seconds();
        match expression.strip_prefix("0 ") {
            Some(without) => without.to_owned(),
            None => expression,
        }
    }

    /// `Cron.format` with `includeSeconds`: always six fields.
    pub fn format_with_seconds(&self) -> String {
        [
            self.seconds,
            self.minutes,
            self.hours,
            self.days,
            self.months,
            self.weekdays,
        ]
        .map(|field| field.to_string())
        .join(" ")
    }

    fn search(&self, from: DateTime<Utc>, back: bool) -> Option<DateTime<Utc>> {
        let from = from.naive_utc();
        let at = match self.on_dst_overlap {
            DstOverlapPolicy::Earlier => self.search_one(from, back, false),
            DstOverlapPolicy::Later => self.search_one(from, back, true),
            DstOverlapPolicy::Both => {
                let either = [false, true].map(|later| self.search_one(from, back, later));
                let either = either.into_iter().flatten();
                if back { either.max() } else { either.min() }
            }
        };
        at.map(|at| at.and_utc())
    }

    /// The nearest match beyond the instant `now` when a local time that comes twice counts once,
    /// the second time if `later`.
    fn search_one(&self, now: NaiveDateTime, back: bool, later: bool) -> Option<NaiveDateTime> {
        let beyond = |at| if back { at < now } else { at > now };

        // `now` may be in the occurrence that does not count. Start from where the one that does
        // would be on the clock, so no match in it is passed over.
        let wall = self.wall(now)?;
        let counted = wall.checked_add_signed(now - self.resolve(wall, later)?)?;
        let start = match back {
            true => wall.max(counted),
            false => wall.min(counted),
        };
        let mut from = start.with_nanosecond(0)?;
        if back && from < start {
            from = seconds_from(from, 1)?;
        }

        loop {
            let found = self.next_wall(from, back)?;
            let at = self.resolve(found, later)?;
            if beyond(at) {
                return Some(at);
            }
            from = self.last_not_beyond(found, now, back, |wall| {
                self.resolve(wall, later).is_some_and(beyond)
            })?;
        }
    }

    /// Where clocks change, a wall time ahead of `now`'s can be an instant that is not. From one
    /// such wall time, the last in a row, found by halving: `* * * * * *` has an hour of them.
    fn last_not_beyond(
        &self,
        wall: NaiveDateTime,
        now: NaiveDateTime,
        back: bool,
        beyond: impl Fn(NaiveDateTime) -> bool,
    ) -> Option<NaiveDateTime> {
        let sign = if back { -1 } else { 1 };
        let (before, after) = self.offsets_around(now)?;
        let change = i64::from(before.local_minus_utc() - after.local_minus_utc()).abs();
        let is_beyond = |seconds| seconds_from(wall, sign * seconds).is_some_and(&beyond);
        let (mut not_beyond, mut end) = (0, if is_beyond(change) { change } else { 1 });
        while end - not_beyond > 1 {
            let middle = (not_beyond + end) / 2;
            match is_beyond(middle) {
                true => end = middle,
                false => not_beyond = middle,
            }
        }
        seconds_from(wall, sign * not_beyond)
    }

    /// The nearest wall time beyond `from` that matches, whether or not clocks skip it.
    fn next_wall(&self, from: NaiveDateTime, back: bool) -> Option<NaiveDateTime> {
        let date = from.date();
        if self.has_date(date)
            && let Some(time) = self.next_time(from.time(), back)
        {
            return Some(date.and_time(time));
        }
        let step = |date: &NaiveDate| match back {
            true => date.pred_opt(),
            false => date.succ_opt(),
        };
        // The calendar repeats after 400 years, so a date it does not have by then never comes.
        let date = iter::successors(step(&date), step)
            .take(DAYS_IN_400_YEARS)
            .find(|date| self.has_date(*date))?;
        let [hour, minute, second] =
            [self.hours, self.minutes, self.seconds].map(|field| field.first(back));
        date.and_hms_opt(hour?, minute?, second?)
    }

    /// The nearest time of the same day beyond `from` that matches.
    fn next_time(&self, from: NaiveTime, back: bool) -> Option<NaiveTime> {
        let (hour, minute) = (from.hour(), from.minute());
        let (first_minute, first_second) = (self.minutes.first(back)?, self.seconds.first(back)?);
        let same_hour = self.hours.has(hour);
        let same_minute = same_hour && self.minutes.has(minute);
        let (hour, minute, second) = None
            .or_else(|| {
                let second = self.seconds.beyond(from.second(), back)?;
                same_minute.then_some((hour, minute, second))
            })
            .or_else(|| {
                let minute = self.minutes.beyond(minute, back)?;
                same_hour.then_some((hour, minute, first_second))
            })
            .or_else(|| Some((self.hours.beyond(hour, back)?, first_minute, first_second)))?;
        NaiveTime::from_hms_opt(hour, minute, second)
    }

    fn has_date(&self, date: NaiveDate) -> bool {
        let day = self.days.has(date.day());
        let weekday = self.weekdays.has(date.weekday().num_days_from_sunday());
        let either = self.days.restricted && self.weekdays.restricted && !self.and;
        self.months.has(date.month())
            && match either {
                true => day || weekday,
                false => day && weekday,
            }
    }

    fn offset_at(&self, utc: NaiveDateTime) -> FixedOffset {
        self.tz.offset_from_utc_datetime(&utc).fix()
    }

    /// The offsets a day before and a day after, which differ around a change of clocks.
    fn offsets_around(&self, at: NaiveDateTime) -> Option<(FixedOffset, FixedOffset)> {
        let day = Days::new(1);
        Some((
            self.offset_at(at.checked_sub_days(day)?),
            self.offset_at(at.checked_add_days(day)?),
        ))
    }

    /// What the zone's clocks show at an instant.
    fn wall(&self, utc: NaiveDateTime) -> Option<NaiveDateTime> {
        utc.checked_add_offset(self.offset_at(utc))
    }

    /// The instant the zone's clocks show `wall`, the second one if `later` and there are two.
    /// `TimeZone::from_local_datetime` answers nothing for a skipped time, which is needed here.
    fn resolve(&self, wall: NaiveDateTime, later: bool) -> Option<NaiveDateTime> {
        let (before, after) = self.offsets_around(wall)?;
        let shows_wall = |offset: &FixedOffset| {
            wall.checked_sub_offset(*offset)
                .is_some_and(|utc| self.offset_at(utc) == *offset)
        };
        let offsets = match later {
            true => [after, before],
            false => [before, after],
        };
        // A skipped time by the clocks before the change is as long after it.
        let offset = offsets.into_iter().find(shows_wall).unwrap_or(before);
        wall.checked_sub_offset(offset)
    }
}

const DAYS_IN_400_YEARS: usize = 146_097;

fn seconds_from(wall: NaiveDateTime, seconds: i64) -> Option<NaiveDateTime> {
    wall.checked_add_signed(TimeDelta::seconds(seconds))
}

/// The values one field allows, as a set of bits.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct Field {
    values: u64,
    /// False for `*`, which has every value but is not equal to a list of them all.
    restricted: bool,
}

impl Field {
    fn has(self, value: u32) -> bool {
        self.values >> value & 1 == 1
    }

    /// The nearest value above `value`, or below it going `back`.
    fn beyond(self, value: u32, back: bool) -> Option<u32> {
        let values = match back {
            true => self.values & ((1 << value) - 1),
            false => self.values & (!1 << value),
        };
        Self { values, ..self }.first(back)
    }

    /// The lowest value, or the highest going `back`.
    fn first(self, back: bool) -> Option<u32> {
        match back {
            true => self.values.checked_ilog2(),
            false => (self.values != 0).then(|| self.values.trailing_zeros()),
        }
    }
}

/// As `Cron.format` writes it: three values or more at the same distance become a range.
impl fmt::Display for Field {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if !self.restricted {
            return f.write_str("*");
        }
        let values: Vec<_> = (0..u64::BITS).filter(|value| self.has(*value)).collect();
        let mut rest = &values[..];
        while let [start, tail @ ..] = rest {
            if rest.len() < values.len() {
                f.write_str(",")?;
            }
            let step = tail.first().map_or(1, |second| second - start);
            let run = rest.windows(2).take_while(|pair| pair[1] - pair[0] == step);
            let run = run.count();
            match (run, step) {
                (..2, _) => write!(f, "{start}")?,
                (_, 1) => write!(f, "{start}-{}", rest[run])?,
                (_, step) => write!(f, "{start}-{}/{step}", rest[run])?,
            }
            rest = &rest[if run < 2 { 1 } else { run + 1 }..];
        }
        Ok(())
    }
}

impl fmt::Debug for Field {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

/// What one field of an expression may hold.
struct Unit {
    name: &'static str,
    min: u32,
    max: u32,
    /// Names of the values from `min` up.
    names: &'static [&'static str],
}

const SECONDS: Unit = Unit::new("seconds", 0, 59, &[]);
const MINUTES: Unit = Unit::new("minutes", 0, 59, &[]);
const HOURS: Unit = Unit::new("hours", 0, 23, &[]);
const DAYS: Unit = Unit::new("days", 1, 31, &[]);
const MONTHS: Unit = Unit::new(
    "months",
    1,
    12,
    &[
        "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
    ],
);
const WEEKDAYS: Unit = Unit::new(
    "weekdays",
    0,
    7,
    &["sun", "mon", "tue", "wed", "thu", "fri", "sat"],
);

impl Unit {
    const fn new(name: &'static str, min: u32, max: u32, names: &'static [&'static str]) -> Self {
        Self {
            name,
            min,
            max,
            names,
        }
    }

    fn field(&self, values: impl IntoIterator<Item = u32>) -> Field {
        let mut bits = values.into_iter().fold(0, |bits, value| bits | 1 << value);
        // Only a weekday goes up to 7, which is Sunday again.
        if self.max == 7 {
            bits = bits & 0x7f | bits >> 7;
        }
        Field {
            values: bits,
            restricted: true,
        }
    }

    fn any(&self) -> Field {
        Field {
            restricted: false,
            ..self.field(self.min..=self.max)
        }
    }

    fn make(&self, values: &[u32]) -> Result<Field, CronParseError> {
        let Self { name, min, max, .. } = self;
        if !values.iter().all(|value| (min..=max).contains(&value)) {
            return Err(CronParseError {
                message: format!("{name} must contain only integers between {min} and {max}"),
                input: None,
            });
        }
        Ok(match values {
            [] => self.any(),
            _ => self.field(values.iter().copied()),
        })
    }

    fn parse(&self, input: &str) -> Result<Field, CronParseError> {
        self.parse_values(input).map_err(|message| CronParseError {
            message,
            input: Some(input.to_owned()),
        })
    }

    fn parse_values(&self, input: &str) -> Result<Field, String> {
        let mut values = Vec::new();
        let mut any = false;
        for (index, item) in input.split(',').enumerate() {
            let (range, step) = match item.split_once('/') {
                Some((range, step)) => (range, Some(self.parse_step(step)?)),
                None => (item, None),
            };
            let (start, end) = if range == "*" {
                any |= index == 0 && step.is_none_or(|step| step == 1);
                (self.min, self.max)
            } else if let Some((start, end)) = range.split_once('-') {
                (self.parse_value(start)?, self.parse_value(end)?)
            } else {
                let start = self.parse_value(range)?;
                (start, if step.is_some() { self.max } else { start })
            };
            if start > end {
                return Err("Invalid value range".to_owned());
            }
            values.extend((start..=end).step_by(step.unwrap_or(1) as usize));
        }
        Ok(match any {
            true => self.any(),
            false => self.field(values),
        })
    }

    fn parse_step(&self, step: &str) -> Result<u32, String> {
        match parse_digits(step) {
            None => Err("Expected step value to be a positive integer".to_owned()),
            Some(0) => Err("Expected step value to be greater than 0".to_owned()),
            Some(step) if step > self.max => Err(format!(
                "Expected step value to be less than or equal to {}",
                self.max
            )),
            Some(step) => Ok(step),
        }
    }

    fn parse_value(&self, value: &str) -> Result<u32, String> {
        let named = |name: &&str| name.eq_ignore_ascii_case(value);
        let value = match self.names.iter().position(named) {
            Some(index) => self.min + index as u32,
            None => parse_digits(value).ok_or("Expected a positive integer")?,
        };
        let Self { min, max, .. } = self;
        match (min..=max).contains(&&value) {
            true => Ok(value),
            false => Err(format!("Expected a value between {min} and {max}")),
        }
    }
}

/// Digits only: `str::parse` takes a `+` too. One too long for a `u32` is out of any range.
fn parse_digits(text: &str) -> Option<u32> {
    let digits = !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit());
    digits.then(|| text.parse().unwrap_or(u32::MAX))
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono_tz::Tz;
    use std::collections::HashSet;

    fn cron<Z: TimeZone>(expression: &str, tz: Z) -> Cron<Z> {
        Cron::parse(expression, tz).unwrap()
    }

    fn make(fields: Fields<'_>) -> Cron<Utc> {
        Cron::make(fields, Utc).unwrap()
    }

    /// `2024-01-01T00:00:00Z` or with an offset; a local time without one is UTC.
    fn at(time: &str) -> DateTime<Utc> {
        let time = match time.len() {
            19 => format!("{time}Z"),
            _ => time.to_owned(),
        };
        time.parse().unwrap()
    }

    #[track_caller]
    fn assert_next<Z: TimeZone>(cron: &Cron<Z>, after: &str, expected: &str) {
        assert_eq!(cron.next(at(after)), Some(at(expected)), "after {after}");
    }

    #[track_caller]
    fn assert_prev<Z: TimeZone>(cron: &Cron<Z>, before: &str, expected: &str) {
        assert_eq!(cron.prev(at(before)), Some(at(expected)), "before {before}");
    }

    #[test]
    fn parse() {
        let all_days: Vec<_> = (1..=31).collect();
        let midnight = Fields {
            minutes: &[0],
            hours: &[0],
            ..Fields::default()
        };
        let any = Fields::default();
        let mondays = Fields {
            weekdays: &[1],
            ..midnight
        };
        let mondays_and_all_days = Fields {
            days: &all_days,
            ..mondays
        };
        let first_and_all_weekdays = Fields {
            days: &[1],
            weekdays: &[0, 1, 2, 3, 4, 5, 6],
            ..midnight
        };
        for (expression, fields) in [
            // A full range of weekdays is no `*`: a date matches it or the days.
            (
                "0 4 8-14 * 0-6",
                Fields {
                    hours: &[4],
                    days: &[8, 9, 10, 11, 12, 13, 14],
                    ..first_and_all_weekdays
                },
            ),
            (
                "0 0 1,15 * 3",
                Fields {
                    days: &[1, 15],
                    weekdays: &[3],
                    ..midnight
                },
            ),
            (
                "23 0-20/2 * * *",
                Fields {
                    minutes: &[23],
                    hours: &[0, 2, 4, 6, 8, 10, 12, 14, 16, 18, 20],
                    ..any
                },
            ),
            (
                "5/15 * * * *",
                Fields {
                    minutes: &[5, 20, 35, 50],
                    ..any
                },
            ),
            ("0 0 1/1 * 1", mondays_and_all_days),
            ("0 0 */1 * 1", mondays),
            ("0 0 1-31 * MON", mondays_and_all_days),
            ("0 0 1-31/1 * MON", mondays_and_all_days),
            ("0 0 1 * 0-6", first_and_all_weekdays),
            ("0 0 1 * SUN-SAT", first_and_all_weekdays),
            (
                "0\t0\t*\t*\t7",
                Fields {
                    weekdays: &[0],
                    ..midnight
                },
            ),
        ] {
            assert_eq!(cron(expression, Utc), make(fields), "{expression}");
        }
    }

    #[test]
    fn parse_fails_with_the_part_at_fault() {
        for (expression, message, input) in [
            ("", "Invalid number of segments in cron expression", ""),
            (
                "0/1,60 * * * *",
                "Expected a value between 0 and 59",
                "0/1,60",
            ),
            (
                "0 0 1/1,32 * *",
                "Expected a value between 1 and 31",
                "1/1,32",
            ),
            (
                "*/60 * * * *",
                "Expected step value to be less than or equal to 59",
                "*/60",
            ),
            (
                "*/0 * * * *",
                "Expected step value to be greater than 0",
                "*/0",
            ),
            (
                "*/1/2 * * * *",
                "Expected step value to be a positive integer",
                "*/1/2",
            ),
            ("5-1 * * * *", "Invalid value range", "5-1"),
            (
                "99999999999 * * * *",
                "Expected a value between 0 and 59",
                "99999999999",
            ),
        ] {
            let error = CronParseError {
                message: message.to_owned(),
                input: Some(input.to_owned()),
            };
            assert_eq!(Cron::parse(expression, Utc), Err(error));
        }
        for expression in [
            "0,,5 * * * *",
            ",5 * * * *",
            "-5 * * * *",
            "0- * * * *",
            "1e1 * * * *",
            "0x10 * * * *",
            "+5 * * * *",
        ] {
            let error = Cron::parse(expression, Utc).unwrap_err();
            assert_eq!(error.message, "Expected a positive integer", "{expression}");
        }
    }

    #[test]
    fn format() {
        let expression = cron("23 0-20/2 * * 0", chrono_tz::Europe::Berlin);
        assert_eq!(expression.format(), "23 0-20/2 * * 0");
        assert_eq!(expression.format_with_seconds(), "0 23 0-20/2 * * 0");

        let minutes = |minutes| {
            make(Fields {
                minutes,
                ..Fields::default()
            })
            .format()
        };
        assert_eq!(minutes(&[0, 1, 2, 10, 20, 30]), "0-2,10-30/10 * * * *");
        assert_eq!(minutes(&[1, 5, 11]), "1,5,11 * * * *");

        let seconds = |seconds| {
            make(Fields {
                seconds,
                ..Fields::default()
            })
            .format()
        };
        assert_eq!(seconds(&[0]), "* * * * *");
        assert_eq!(seconds(&[15, 30]), "15,30 * * * * *");
        assert_eq!(seconds(&[]), "* * * * * *");
    }

    #[test]
    fn make_supports_requiring_both_days_and_weekdays() {
        let fields = Fields {
            minutes: &[0],
            hours: &[0],
            days: &[1],
            weekdays: &[1],
            ..Fields::default()
        };
        let (either, both) = (
            make(fields),
            make(Fields {
                and: true,
                ..fields
            }),
        );
        assert!(either.r#match(at("2024-01-08T00:00:00Z")));
        assert!(!both.r#match(at("2024-01-08T00:00:00Z")));
        assert!(both.r#match(at("2024-01-01T00:00:00Z")));
        assert_ne!(either, both);
        assert_next(&either, "2024-01-02T00:00:00Z", "2024-01-08T00:00:00Z");
        assert_next(&both, "2024-01-02T00:00:00Z", "2024-04-01T00:00:00Z");
    }

    #[test]
    fn make_validates_values() {
        let any = Fields::default();
        for (fields, name) in [
            (
                Fields {
                    seconds: &[60],
                    ..any
                },
                "seconds",
            ),
            (
                Fields {
                    minutes: &[60],
                    ..any
                },
                "minutes",
            ),
            (
                Fields {
                    hours: &[24],
                    ..any
                },
                "hours",
            ),
            (Fields { days: &[0], ..any }, "days"),
            (
                Fields {
                    months: &[13],
                    ..any
                },
                "months",
            ),
            (
                Fields {
                    weekdays: &[8],
                    ..any
                },
                "weekdays",
            ),
        ] {
            let error = Cron::make(fields, Utc).unwrap_err();
            assert!(error.message.starts_with(name), "{error}");
        }
    }

    #[test]
    fn make_treats_weekday_7_as_sunday() {
        let sundays = make(Fields {
            minutes: &[0],
            hours: &[0],
            weekdays: &[7],
            ..Fields::default()
        });
        assert_eq!(sundays.format(), "0 0 * * 0");
        assert!(sundays.r#match(at("2024-01-07T00:00:00Z")));
        assert!(!sundays.r#match(at("2024-01-08T00:00:00Z")));
        assert_next(&sundays, "2024-01-05T00:00:00Z", "2024-01-07T00:00:00Z");
        assert_prev(&sundays, "2024-01-08T00:00:00Z", "2024-01-07T00:00:00Z");
    }

    #[test]
    fn r#match() {
        for (expression, time, expected) in [
            ("5 0 * 8 *", "2024-08-01T00:05:00", true),
            ("5 0 * 8 *", "2024-09-01T00:05:00", false),
            ("5 0 * 8 *", "2024-08-01T01:05:00", false),
            ("15 14 1 * *", "2024-02-01T14:15:00", true),
            ("15 14 1 * *", "2024-02-01T15:15:00", false),
            ("15 14 1 * *", "2024-02-02T14:15:00", false),
            ("23 0-20/2 * * 0", "2024-01-07T00:23:00", true),
            ("23 0-20/2 * * 0", "2024-01-07T03:23:00", false),
            ("23 0-20/2 * * 0", "2024-01-08T00:23:00", false),
            ("5 4 * * SUN", "2024-01-07T04:05:00", true),
            ("5 4 * * SUN", "2024-01-08T04:05:00", false),
            ("5 4 * * SUN", "2025-01-07T04:05:00", false),
            ("5 4 * DEC SUN", "2024-12-01T04:05:00", true),
            ("5 4 * DEC SUN", "2024-12-01T04:06:00", false),
            ("5 4 * DEC SUN", "2024-12-02T04:05:00", false),
            ("0 0 1/1 * 1", "2024-01-02T00:00:00", true),
            ("0 0 1-31 * 1", "2024-01-02T00:00:00", true),
            ("0 0 1 * SUN-SAT", "2024-01-02T00:00:00", true),
            ("0 0 * * 7", "2024-01-07T00:00:00", true),
            ("0 0 */2 * MON", "2024-01-03T00:00:00", false),
            ("0 0 */2 * MON", "2024-01-15T00:00:00", true),
            ("0 0 1-31/2 * MON", "2024-01-03T00:00:00", true),
            ("0 0 *,5 * MON", "2024-01-03T00:00:00", false),
            ("0 0 5,* * MON", "2024-01-03T00:00:00", true),
            ("42 5 0 * 8 *", "2024-08-01T00:05:42", true),
            ("42 5 0 * 8 *", "2024-09-01T00:05:42", false),
            ("42 5 0 * 8 *", "2024-08-01T01:05:42", false),
            ("0 0 29 2 *", "2024-02-29T00:00:00", true),
            ("0 0 29 2 *", "2025-03-01T00:00:00", false),
        ] {
            let matches = cron(expression, Utc).r#match(at(time));
            assert_eq!(matches, expected, "{expression} at {time}");
        }

        let london = cron("15 14 1 * *", chrono_tz::Europe::London);
        assert!(london.r#match(at("2024-06-01T14:15:00+01:00")));
        assert!(london.r#match(at("2024-06-01T15:15:00+02:00")));
    }

    #[test]
    fn next() {
        for (expression, expected) in [
            ("5 0 8 2 *", "2024-02-08T00:05:00"),
            ("15 14 1 * *", "2024-02-01T14:15:00"),
            ("23 0-20/2 * * 0", "2024-01-07T00:23:00"),
            ("5 4 * * SUN", "2024-01-07T04:05:00"),
            ("5 4 * DEC SUN", "2024-12-01T04:05:00"),
            ("30 5 0 8 2 *", "2024-02-08T00:05:30"),
        ] {
            assert_next(&cron(expression, Utc), "2024-01-04T16:21:00", expected);
        }
    }

    #[test]
    fn next_adheres_to_day_of_month_and_weekday_semantics() {
        for (expression, expected) in [
            ("0 0 */2 * MON", "2024-01-15T00:00:00"),
            ("0 0 1-31/2 * MON", "2024-01-03T00:00:00"),
            ("0 0 *,5 * MON", "2024-01-08T00:00:00"),
            ("0 0 5,* * MON", "2024-01-03T00:00:00"),
        ] {
            assert_next(&cron(expression, Utc), "2024-01-02T12:00:00", expected);
        }
    }

    #[test]
    fn next_handles_days_a_month_does_not_have() {
        for (expression, after, expected) in [
            ("0 0 1,16,31 * *", "2020-02-18", "2020-03-01"),
            ("0 0 */15 * *", "2020-02-18", "2020-03-01"),
            ("0 0 1,16,31 * *", "2024-06-20", "2024-07-01"),
            ("0 0 29 2 MON", "2024-01-01", "2024-02-05"),
            ("0 0 30 2 MON", "2024-01-01", "2024-02-05"),
            ("0 0 31 2 MON", "2024-01-01", "2024-02-05"),
            ("0 0 29 2 *", "2024-01-01", "2024-02-29"),
            ("0 0 29 2 *", "2025-01-01", "2028-02-29"),
            // 2100 is no leap year.
            ("0 0 29 2 *", "2096-03-01", "2104-02-29"),
        ] {
            let [after, expected] = [after, expected].map(|date| format!("{date}T00:00:00"));
            assert_next(&cron(expression, Utc), &after, &expected);
        }
    }

    #[test]
    fn prev() {
        for (expression, before, expected) in [
            ("5 0 8 2 *", "2024-01-04T16:21:00", "2023-02-08T00:05:00"),
            ("15 14 1 * *", "2024-01-04T16:21:00", "2024-01-01T14:15:00"),
            (
                "23 0-20/2 * * * 0",
                "2024-01-04T16:21:00",
                "2023-12-31T23:20:23",
            ),
            ("5 4 * * SUN", "2024-01-04T16:21:00", "2023-12-31T04:05:00"),
            (
                "5 4 * DEC SUN",
                "2024-01-04T16:21:00",
                "2023-12-31T04:05:00",
            ),
            ("30 5 0 8 2 *", "2024-01-04T16:21:00", "2023-02-08T00:05:30"),
            ("0 1 * * MON", "2025-10-22T01:00:00", "2025-10-20T01:00:00"),
            ("0 1 * * TUE", "2025-10-22T01:00:00", "2025-10-21T01:00:00"),
            // The same second, but before.
            (
                "0 0 * * *",
                "2024-01-01T00:00:00.001Z",
                "2024-01-01T00:00:00",
            ),
            ("0 0 * * *", "2024-01-01T00:00:00", "2023-12-31T00:00:00"),
            (
                "10,30 * * * * *",
                "2024-01-01T00:00:30.999Z",
                "2024-01-01T00:00:30",
            ),
            (
                "10,30 * * * * *",
                "2024-01-01T00:00:05",
                "2023-12-31T23:59:30",
            ),
            (
                "0 0 8 5,20 * *",
                "2024-06-03T00:00:00",
                "2024-05-20T08:00:00",
            ),
            (
                "0 1 * * MON,FRI",
                "2025-10-19T12:00:00",
                "2025-10-17T01:00:00",
            ),
            ("0 0 * * SAT", "2025-10-23T12:00:00", "2025-10-18T00:00:00"),
            (
                "0 0 9 1,15 * MON",
                "2024-04-02T12:00:00",
                "2024-04-01T09:00:00",
            ),
            (
                "0 */7 8-10 * * *",
                "2024-01-01T08:01:00",
                "2024-01-01T08:00:00",
            ),
            ("0 0 1 1 *", "2024-01-01T00:00:00", "2023-01-01T00:00:00"),
            ("0 0 31 * *", "2024-03-01T00:00:00", "2024-01-31T00:00:00"),
            ("0 0 31 * *", "2024-03-15T00:00:00", "2024-01-31T00:00:00"),
            ("0 0 29 2 *", "2024-01-01T00:00:00", "2020-02-29T00:00:00"),
            (
                "0 0 0 * FEB *",
                "2024-03-31T12:00:00",
                "2024-02-29T00:00:00",
            ),
            (
                "0 0 15 1,4,7,10 *",
                "2024-05-01T00:00:00",
                "2024-04-15T00:00:00",
            ),
        ] {
            assert_prev(&cron(expression, Utc), before, expected);
        }

        let offset = FixedOffset::east_opt(2 * 3600).unwrap();
        let mornings = cron("0 0 10 * * *", offset);
        assert_prev(&mornings, "2024-05-01T07:00:00", "2024-04-30T08:00:00");
    }

    #[test]
    fn next_and_prev_visit_the_same_times() {
        for (expression, lower, upper) in [
            ("5 2 * * 1", "2020-01-01T00:00:01", "2021-01-01T00:00:01"),
            ("0 12 1 * *", "2020-01-01T00:00:01", "2021-01-01T00:00:01"),
            (
                "10,30 * * * * *",
                "2024-01-01T00:00:00",
                "2024-01-02T00:00:00",
            ),
        ] {
            let (cron, lower, upper) = (cron(expression, Utc), at(lower), at(upper));
            let forward = cron.sequence(lower).take_while(|time| *time < upper);
            let mut backward: Vec<_> = iter::successors(cron.prev(upper), |time| cron.prev(*time))
                .take_while(|time| *time > lower)
                .collect();
            backward.reverse();
            assert_eq!(forward.collect::<Vec<_>>(), backward, "{expression}");
        }
    }

    #[test]
    fn a_date_that_never_comes_ends_the_search() {
        for policy in [DstOverlapPolicy::Earlier, DstOverlapPolicy::Both] {
            let never = cron("0 0 30 2 *", chrono_tz::Europe::Berlin).on_dst_overlap(policy);
            assert_eq!(never.next(at("2024-03-01T00:00:00")), None);
            assert_eq!(never.prev(at("2024-03-01T00:00:00")), None);
            assert_eq!(never.sequence(at("2024-03-01T00:00:00")).count(), 0);
        }
        // 40 years apart: a leap day on a Monday, around 1900.
        let rare = make(Fields {
            minutes: &[0],
            hours: &[0],
            days: &[29],
            months: &[2],
            weekdays: &[1],
            and: true,
            ..Fields::default()
        });
        assert_next(&rare, "1892-02-29T00:00:00", "1904-02-29T00:00:00");
        // The last times chrono holds.
        for policy in [DstOverlapPolicy::Earlier, DstOverlapPolicy::Both] {
            let daily = cron("0 0 * * *", chrono_tz::Europe::Berlin).on_dst_overlap(policy);
            assert_eq!(daily.next(DateTime::<Utc>::MAX_UTC), None);
            assert_eq!(daily.prev(DateTime::<Utc>::MIN_UTC), None);
        }
    }

    #[test]
    fn sequence() {
        let sundays = cron("23 0-20/2 * * 0", Utc);
        let hours: Vec<_> = sundays
            .sequence(at("2024-01-01T00:00:00"))
            .take(5)
            .collect();
        let expected = [0, 2, 4, 6, 8].map(|hour| at(&format!("2024-01-07T{hour:02}:23:00")));
        assert_eq!(hours, expected);
    }

    #[test]
    fn equal() {
        let berlin = cron("23 0-20/2 * * 0", Tz::Europe__Berlin);
        let utc = cron("23 0-20/2 * * 0", Tz::UTC);
        assert_eq!(utc, cron("23 0-20/2 * * SUN", Tz::UTC));
        assert_ne!(utc, berlin);
        for other in ["23 0-20/2 * * 1", "23 0-20/2 * * 0-6", "23 0-20/2 1 * 0"] {
            assert_ne!(utc, cron(other, Tz::UTC));
        }
        assert_ne!(utc, utc.clone().on_dst_overlap(DstOverlapPolicy::Both));
        assert_eq!(HashSet::from([utc.clone(), utc, berlin]).len(), 2);
    }

    /// `next` from `start`, again and again, in the zone's time.
    fn walk(expression: &str, tz: Tz, start: &str, n: usize) -> Vec<String> {
        cron(expression, tz)
            .sequence(at(start))
            .take(n)
            .map(|time| time.with_timezone(&tz).format("%d %H:%M%:z").to_string())
            .collect()
    }

    #[test]
    fn a_skipped_hour_runs_after_the_gap_and_a_repeated_one_once() {
        let berlin = Tz::Europe__Berlin;
        assert_eq!(
            walk("30 * * * *", berlin, "2024-03-31T00:00:00+01:00", 4),
            [
                "31 00:30+01:00",
                "31 01:30+01:00",
                "31 03:30+02:00",
                "31 04:30+02:00"
            ]
        );
        assert_eq!(
            walk("30 * * * *", berlin, "2024-10-27T00:00:00+02:00", 5),
            [
                "27 00:30+02:00",
                "27 01:30+02:00",
                "27 02:30+02:00",
                "27 03:30+01:00",
                "27 04:30+01:00"
            ]
        );
        // In the south, clocks move forward in October and back in April.
        let sydney = Tz::Australia__Sydney;
        assert_eq!(
            walk("30 2 * * *", sydney, "2026-10-03T00:00:00+10:00", 3),
            ["03 02:30+10:00", "04 03:30+11:00", "05 02:30+11:00"]
        );
        assert_eq!(
            walk("30 2 * * *", sydney, "2026-04-04T03:00:00+11:00", 2),
            ["05 02:30+11:00", "06 02:30+10:00"]
        );
        // Lord Howe Island moves by half an hour.
        let lord_howe = Tz::Australia__Lord_Howe;
        assert_eq!(
            walk("*/15 2 * * *", lord_howe, "2026-10-04T01:59:00+10:30", 4),
            [
                "04 02:30+11:00",
                "04 02:45+11:00",
                "05 02:00+11:00",
                "05 02:15+11:00"
            ]
        );
        assert_eq!(
            walk("*/15 1 * * *", lord_howe, "2026-04-05T01:15:00+11:00", 3),
            ["05 01:30+11:00", "05 01:45+11:00", "06 01:00+10:30"]
        );
        // Santiago skips midnight.
        assert_eq!(
            walk(
                "0 0 * * *",
                Tz::America__Santiago,
                "2026-09-05T12:00:00-04:00",
                2
            ),
            ["06 01:00-03:00", "07 00:00-03:00"]
        );
    }

    #[test]
    fn next_from_inside_the_second_occurrence_skips_the_rest_of_it() {
        let half_past = cron("30 * * * *", chrono_tz::Europe::Berlin);
        assert_next(
            &half_past,
            "2024-10-27T02:15:00+01:00",
            "2024-10-27T03:30:00+01:00",
        );
        // Casey went from +11:00 to +08:00.
        let every_second = cron("* * * * * *", chrono_tz::Antarctica::Casey);
        assert_next(
            &every_second,
            "2023-03-09T00:00:00+08:00",
            "2023-03-09T03:00:00+08:00",
        );
    }

    /// Europe/Berlin repeats 02:00 to 02:59 on 2026-10-25: from 00:00Z, and again from 01:00Z.
    #[test]
    fn on_dst_overlap() {
        use DstOverlapPolicy::{Both, Earlier, Later};
        let berlin = chrono_tz::Europe::Berlin;
        let every_5 = cron("*/5 * * * *", berlin);
        let daily = cron("30 2 * * *", berlin);
        assert_eq!(every_5, every_5.clone().on_dst_overlap(Earlier));

        for (cron, policy, after, expected) in [
            (&every_5, Earlier, "25T00:55:00", "25T02:00:00"),
            (&every_5, Later, "25T00:55:00", "25T01:00:00"),
            (&every_5, Both, "25T00:55:00", "25T01:00:00"),
            (&every_5, Earlier, "25T00:07:00", "25T00:10:00"),
            (&every_5, Later, "25T00:07:00", "25T01:00:00"),
            (&every_5, Both, "25T00:07:00", "25T00:10:00"),
            (&every_5, Earlier, "25T01:07:00", "25T02:00:00"),
            (&every_5, Later, "25T01:07:00", "25T01:10:00"),
            (&every_5, Both, "25T01:07:00", "25T01:10:00"),
            (&daily, Earlier, "24T23:00:00", "25T00:30:00"),
            (&daily, Later, "24T23:00:00", "25T01:30:00"),
            (&daily, Both, "25T00:30:00", "25T01:30:00"),
            (&daily, Both, "25T01:30:00", "26T01:30:00"),
        ] {
            let [after, expected] = [after, expected].map(|time| format!("2026-10-{time}"));
            assert_next(&cron.clone().on_dst_overlap(policy), &after, &expected);
        }

        for (policy, before, expected) in [
            (Earlier, "25T02:00:00", "25T00:55:00"),
            (Later, "25T02:00:00", "25T01:55:00"),
            (Both, "25T02:00:00", "25T01:55:00"),
            (Earlier, "25T01:07:00", "25T00:55:00"),
            (Later, "25T01:07:00", "25T01:05:00"),
            (Both, "25T01:07:00", "25T01:05:00"),
            (Earlier, "25T01:00:00", "25T00:55:00"),
            (Later, "25T01:00:00", "24T23:55:00"),
            (Both, "25T01:00:00", "25T00:55:00"),
            (Earlier, "25T00:07:00", "25T00:05:00"),
            (Later, "25T00:07:00", "24T23:55:00"),
            (Both, "25T00:07:00", "25T00:05:00"),
        ] {
            let [before, expected] = [before, expected].map(|time| format!("2026-10-{time}"));
            assert_prev(&every_5.clone().on_dst_overlap(policy), &before, &expected);
        }

        // The hour skipped in March is the same under each.
        let half_past = cron("30 * * * *", berlin);
        for policy in [Earlier, Later, Both] {
            let [daily, half_past] =
                [&daily, &half_past].map(|cron| cron.clone().on_dst_overlap(policy));
            assert_next(&daily, "2026-03-28T23:00:00", "2026-03-29T01:30:00");
            assert_prev(&daily, "2026-03-29T01:40:00", "2026-03-29T01:30:00");
            assert_prev(&daily, "2026-03-29T01:20:00", "2026-03-28T01:30:00");
            assert_prev(&half_past, "2026-03-29T01:20:00", "2026-03-29T00:30:00");
        }

        let both = every_5.on_dst_overlap(Both);
        let visited: Vec<_> = both.sequence(at("2026-10-25T00:55:00")).take(13).collect();
        let start = at("2026-10-25T01:00:00");
        let expected: Vec<_> = (0..13).map(|i| start + TimeDelta::minutes(i * 5)).collect();
        assert_eq!(visited, expected);
    }
}
