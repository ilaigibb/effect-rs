//! `DateTimeUtc`: chrono's UTC instant, which crosses the wire as Effect's `Schema.DateTimeUtc`
//! does, an ISO 8601 string such as `"2024-05-01T12:00:00.000Z"`.
//!
//! Effect parses with JavaScript's `Date`, which also accepts informal forms (`"Jan 1 2020"`).
//! Rust accepts the ISO 8601 forms only; Effect itself always writes ISO, so values Effect sends
//! always decode.

use std::fmt;
use std::ops::Deref;
use std::time::SystemTime;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;

use super::codec::JsonCodec;

/// `Schema.DateTimeUtc`: chrono's UTC instant, read and written to the millisecond as Effect
/// holds it. It has its own serde because chrono's writes `10:00:00Z` where Effect writes
/// `10:00:00.000Z`, and a year outside 0 to 9999 in a form `Date` cannot read.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DateTimeUtc(pub chrono::DateTime<chrono::Utc>);

impl DateTimeUtc {
    /// `None` outside the years chrono holds, -262143 to 262142.
    pub fn from_timestamp_millis(millis: i64) -> Option<Self> {
        chrono::DateTime::from_timestamp_millis(millis).map(Self)
    }
}

impl Deref for DateTimeUtc {
    type Target = chrono::DateTime<chrono::Utc>;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl From<chrono::DateTime<chrono::Utc>> for DateTimeUtc {
    fn from(date: chrono::DateTime<chrono::Utc>) -> Self {
        Self(date)
    }
}

impl From<DateTimeUtc> for chrono::DateTime<chrono::Utc> {
    fn from(date: DateTimeUtc) -> Self {
        date.0
    }
}

impl From<SystemTime> for DateTimeUtc {
    fn from(time: SystemTime) -> Self {
        Self(time.into())
    }
}

impl Serialize for DateTimeUtc {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.to_json().serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for DateTimeUtc {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Self::from_json(Value::String(String::deserialize(deserializer)?))
            .map_err(serde::de::Error::custom)
    }
}

// A column holds it as chrono's `DateTime<Utc>`, so either reads what the other wrote.
#[cfg(feature = "sql")]
mod sql {
    use chrono::{DateTime, Utc};
    use sqlx::encode::IsNull;
    use sqlx::error::BoxDynError;
    use sqlx::{Database, Decode, Encode, Type};

    use super::DateTimeUtc;

    impl<DB: Database> Type<DB> for DateTimeUtc
    where
        DateTime<Utc>: Type<DB>,
    {
        fn type_info() -> DB::TypeInfo {
            <DateTime<Utc> as Type<DB>>::type_info()
        }

        fn compatible(ty: &DB::TypeInfo) -> bool {
            <DateTime<Utc> as Type<DB>>::compatible(ty)
        }
    }

    impl<'q, DB: Database> Encode<'q, DB> for DateTimeUtc
    where
        DateTime<Utc>: Encode<'q, DB>,
    {
        fn encode_by_ref(&self, buf: &mut DB::ArgumentBuffer) -> Result<IsNull, BoxDynError> {
            self.0.encode_by_ref(buf)
        }

        fn produces(&self) -> Option<DB::TypeInfo> {
            self.0.produces()
        }

        fn size_hint(&self) -> usize {
            self.0.size_hint()
        }
    }

    impl<'r, DB: Database> Decode<'r, DB> for DateTimeUtc
    where
        DateTime<Utc>: Decode<'r, DB>,
    {
        fn decode(value: DB::ValueRef<'r>) -> Result<Self, BoxDynError> {
            DateTime::<Utc>::decode(value).map(Self)
        }
    }
}

/// Milliseconds in JavaScript's `Date` range (±100,000,000 days from the epoch).
const MAX_MILLIS: i64 = 8_640_000_000_000_000;

/// Epoch milliseconds as `Date.prototype.toISOString` spells them.
pub(crate) struct Iso(pub i64);

impl fmt::Display for Iso {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let days = self.0.div_euclid(86_400_000);
        let millis_of_day = self.0.rem_euclid(86_400_000);
        let (year, month, day) = civil_from_days(days);
        let (hour, minute) = (millis_of_day / 3_600_000, millis_of_day / 60_000 % 60);
        let (second, millis) = (millis_of_day / 1000 % 60, millis_of_day % 1000);
        match year {
            0..=9999 => write!(f, "{year:04}")?,
            year if year < 0 => write!(f, "-{:06}", -year)?,
            year => write!(f, "+{year:06}")?,
        }
        write!(
            f,
            "-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{millis:03}Z"
        )
    }
}

/// Parses the ISO 8601 forms JavaScript's `Date` accepts. Forms without an offset are read as UTC.
pub(crate) fn parse_millis(text: &str) -> Option<i64> {
    let bytes = text.as_bytes();
    let mut cursor = 0;
    let number = |cursor: &mut usize, width: usize| -> Option<i64> {
        let slice = bytes.get(*cursor..*cursor + width)?;
        if !slice.iter().all(u8::is_ascii_digit) {
            return None;
        }
        *cursor += width;
        std::str::from_utf8(slice).ok()?.parse().ok()
    };
    let expect = |cursor: &mut usize, byte: u8| -> bool {
        let ok = bytes.get(*cursor) == Some(&byte);
        if ok {
            *cursor += 1;
        }
        ok
    };
    let year = match bytes.first()? {
        b'+' | b'-' => {
            let negative = bytes[0] == b'-';
            cursor = 1;
            let year = number(&mut cursor, 6)?;
            if negative && year == 0 {
                return None;
            }
            if negative { -year } else { year }
        }
        _ => number(&mut cursor, 4)?,
    };
    let (mut month, mut day) = (1, 1);
    if expect(&mut cursor, b'-') {
        month = number(&mut cursor, 2)?;
        if expect(&mut cursor, b'-') {
            day = number(&mut cursor, 2)?;
        }
    }
    let (mut hour, mut minute, mut second, mut millis) = (0, 0, 0, 0);
    let mut offset_minutes = 0;
    if expect(&mut cursor, b'T') {
        hour = number(&mut cursor, 2)?;
        if !expect(&mut cursor, b':') {
            return None;
        }
        minute = number(&mut cursor, 2)?;
        if expect(&mut cursor, b':') {
            second = number(&mut cursor, 2)?;
            if expect(&mut cursor, b'.') {
                let start = cursor;
                while bytes.get(cursor).is_some_and(u8::is_ascii_digit) {
                    cursor += 1;
                }
                if cursor == start {
                    return None;
                }
                for (digit, scale) in bytes[start..cursor].iter().zip([100, 10, 1]) {
                    millis += i64::from(digit - b'0') * scale;
                }
            }
        }
        match bytes.get(cursor) {
            Some(b'Z') => cursor += 1,
            Some(sign @ (b'+' | b'-')) => {
                let negative = *sign == b'-';
                cursor += 1;
                let offset_hour = number(&mut cursor, 2)?;
                if !expect(&mut cursor, b':') {
                    return None;
                }
                let offset_minute = number(&mut cursor, 2)?;
                if offset_hour > 23 || offset_minute > 59 {
                    return None;
                }
                offset_minutes = (offset_hour * 60 + offset_minute) * if negative { -1 } else { 1 };
            }
            _ => {}
        }
    }
    if cursor != bytes.len() {
        return None;
    }
    let valid_time = hour < 24 && minute < 60 && second < 60
        || (hour == 24 && minute == 0 && second == 0 && millis == 0);
    if !(1..=12).contains(&month) || day < 1 || day > days_in_month(year, month) || !valid_time {
        return None;
    }
    let days = days_from_civil(year, month, day);
    let millis =
        days * 86_400_000 + ((hour * 60 + minute - offset_minutes) * 60 + second) * 1000 + millis;
    (millis.abs() <= MAX_MILLIS).then_some(millis)
}

fn days_in_month(year: i64, month: i64) -> i64 {
    match month {
        2 if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

// Howard Hinnant's civil calendar algorithms.
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year - era * 400;
    let day_of_year = (153 * (if month > 2 { month - 3 } else { month + 9 }) + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let days = days + 719_468;
    let era = days.div_euclid(146_097);
    let day_of_era = days - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_index + 2) / 5 + 1;
    let month = if month_index < 10 {
        month_index + 3
    } else {
        month_index - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_like_to_iso_string() {
        let cases = [
            (0, "1970-01-01T00:00:00.000Z"),
            (-1, "1969-12-31T23:59:59.999Z"),
            (MAX_MILLIS, "+275760-09-13T00:00:00.000Z"),
            (-MAX_MILLIS, "-271821-04-20T00:00:00.000Z"),
            (-62_198_755_200_000, "-000001-01-01T00:00:00.000Z"),
        ];
        for (millis, iso) in cases {
            assert_eq!(Iso(millis).to_string(), iso);
            assert_eq!(parse_millis(iso), Some(millis), "{iso}");
        }
    }

    #[test]
    fn parses_iso_forms_and_offsets() {
        assert_eq!(
            parse_millis("2020-01-01"),
            parse_millis("2020-01-01T00:00:00.000Z")
        );
        assert_eq!(
            parse_millis("2020-01-01T02:00+02:00"),
            parse_millis("2020-01-01T00:00Z")
        );
        assert_eq!(parse_millis("2020-02-30"), None);
        assert_eq!(parse_millis("-000000-01-01"), None);
        assert_eq!(parse_millis("Jan 1 2020"), None);
    }
}
