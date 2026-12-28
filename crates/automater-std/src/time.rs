//! Zero-dependency UTC RFC 3339 formatting and parsing built on `std::time`.
//!
//! Uses Howard Hinnant's proleptic Gregorian civil calendar algorithms so leaf
//! crates do not need to pull in `time` or `chrono` just for RFC 3339 timestamps.

use std::fmt;
use std::ops::{Add, Neg, Sub};
use std::time::{SystemTime, UNIX_EPOCH};

const SECS_PER_DAY: i64 = 86_400;
const NANOS_PER_SEC: i128 = 1_000_000_000;

/// Error returned when formatting or parsing an RFC 3339 timestamp fails.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TimeError(pub &'static str);

impl fmt::Display for TimeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for TimeError {}

/// Compatibility error module matching `time::error::Parse`.
pub mod error {
    pub type Parse = super::TimeError;
}

/// Compatibility format-description module matching `time::format_description::well_known::Rfc3339`.
pub mod format_description {
    pub mod well_known {
        #[derive(Clone, Copy, Debug, Eq, PartialEq)]
        pub struct Rfc3339;

        #[derive(Clone, Copy, Debug, Eq, PartialEq)]
        pub struct Iso8601;

        impl Iso8601 {
            pub const DATE: Self = Self;
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub struct UtcOffset(i32);

impl UtcOffset {
    pub const UTC: Self = Self(0);

    pub fn from_whole_seconds(seconds: i32) -> Result<Self, TimeError> {
        if !(-86_399..=86_399).contains(&seconds) {
            return Err(TimeError("offset out of range"));
        }
        Ok(Self(seconds))
    }

    pub const fn whole_seconds(self) -> i32 {
        self.0
    }
}

/// Calendar month (1 = January .. 12 = December).
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
#[repr(u8)]
pub enum Month {
    January = 1,
    February = 2,
    March = 3,
    April = 4,
    May = 5,
    June = 6,
    July = 7,
    August = 8,
    September = 9,
    October = 10,
    November = 11,
    December = 12,
}

impl TryFrom<u8> for Month {
    type Error = TimeError;

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        match value {
            1 => Ok(Self::January),
            2 => Ok(Self::February),
            3 => Ok(Self::March),
            4 => Ok(Self::April),
            5 => Ok(Self::May),
            6 => Ok(Self::June),
            7 => Ok(Self::July),
            8 => Ok(Self::August),
            9 => Ok(Self::September),
            10 => Ok(Self::October),
            11 => Ok(Self::November),
            12 => Ok(Self::December),
            _ => Err(TimeError("month out of range")),
        }
    }
}

impl From<Month> for u8 {
    fn from(month: Month) -> u8 {
        month as u8
    }
}

impl fmt::Display for Month {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::January => "January",
            Self::February => "February",
            Self::March => "March",
            Self::April => "April",
            Self::May => "May",
            Self::June => "June",
            Self::July => "July",
            Self::August => "August",
            Self::September => "September",
            Self::October => "October",
            Self::November => "November",
            Self::December => "December",
        })
    }
}

/// Signed nanosecond-precision duration built on `i128`.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub struct Duration(i128);

impl Duration {
    pub const ZERO: Self = Self(0);

    pub const fn nanoseconds(nanos: i64) -> Self {
        Self(nanos as i128)
    }

    pub const fn milliseconds(millis: i64) -> Self {
        Self((millis as i128) * 1_000_000)
    }

    pub const fn seconds(secs: i64) -> Self {
        Self((secs as i128) * NANOS_PER_SEC)
    }

    pub const fn minutes(mins: i64) -> Self {
        Self((mins as i128) * 60 * NANOS_PER_SEC)
    }

    pub const fn hours(hours: i64) -> Self {
        Self((hours as i128) * 3600 * NANOS_PER_SEC)
    }

    pub const fn days(days: i64) -> Self {
        Self((days as i128) * (SECS_PER_DAY as i128) * NANOS_PER_SEC)
    }

    pub const fn whole_nanoseconds(self) -> i128 {
        self.0
    }

    pub const fn whole_milliseconds(self) -> i128 {
        self.0 / 1_000_000
    }

    pub const fn whole_seconds(self) -> i64 {
        (self.0 / NANOS_PER_SEC) as i64
    }

    pub const fn whole_minutes(self) -> i64 {
        (self.0 / (60 * NANOS_PER_SEC)) as i64
    }

    pub const fn whole_hours(self) -> i64 {
        (self.0 / (3600 * NANOS_PER_SEC)) as i64
    }

    pub const fn whole_days(self) -> i64 {
        (self.0 / ((SECS_PER_DAY as i128) * NANOS_PER_SEC)) as i64
    }

    pub const fn is_negative(self) -> bool {
        self.0 < 0
    }

    pub const fn is_positive(self) -> bool {
        self.0 > 0
    }

    pub const fn is_zero(self) -> bool {
        self.0 == 0
    }

    pub const fn abs(self) -> Self {
        Self(self.0.abs())
    }

    pub fn unsigned_abs(self) -> std::time::Duration {
        let abs = self.0.unsigned_abs();
        let secs = (abs / (NANOS_PER_SEC as u128)) as u64;
        let nanos = (abs % (NANOS_PER_SEC as u128)) as u32;
        std::time::Duration::new(secs, nanos)
    }
}

impl TryFrom<std::time::Duration> for Duration {
    type Error = TimeError;

    fn try_from(value: std::time::Duration) -> Result<Self, Self::Error> {
        let nanos = i128::try_from(value.as_nanos())
            .map_err(|_| TimeError("duration out of range"))?;
        Ok(Self(nanos))
    }
}

impl Add for Duration {
    type Output = Self;

    fn add(self, rhs: Self) -> Self::Output {
        Self(self.0 + rhs.0)
    }
}

impl Sub for Duration {
    type Output = Self;

    fn sub(self, rhs: Self) -> Self::Output {
        Self(self.0 - rhs.0)
    }
}

impl Neg for Duration {
    type Output = Self;

    fn neg(self) -> Self::Output {
        Self(-self.0)
    }
}

impl fmt::Display for Duration {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let secs = self.0 / NANOS_PER_SEC;
        let nanos = (self.0 % NANOS_PER_SEC).abs();
        if nanos == 0 {
            write!(f, "{secs}s")
        } else {
            write!(f, "{secs}.{nanos:09}s")
        }
    }
}

/// Clock time of day (`00:00:00` .. `23:59:59.999999999`).
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub struct Time {
    hour: u8,
    minute: u8,
    second: u8,
    nanosecond: u32,
}

impl Time {
    pub const MIDNIGHT: Self = Self {
        hour: 0,
        minute: 0,
        second: 0,
        nanosecond: 0,
    };

    pub fn from_hms(hour: u8, minute: u8, second: u8) -> Result<Self, TimeError> {
        Self::from_hms_nano(hour, minute, second, 0)
    }

    pub fn from_hms_nano(
        hour: u8,
        minute: u8,
        second: u8,
        nanosecond: u32,
    ) -> Result<Self, TimeError> {
        if hour > 23 || minute > 59 || second > 59 || nanosecond >= 1_000_000_000 {
            return Err(TimeError("time component out of range"));
        }
        Ok(Self {
            hour,
            minute,
            second,
            nanosecond,
        })
    }

    pub const fn hour(self) -> u8 {
        self.hour
    }

    pub const fn minute(self) -> u8 {
        self.minute
    }

    pub const fn second(self) -> u8 {
        self.second
    }

    pub const fn nanosecond(self) -> u32 {
        self.nanosecond
    }

    const fn nanos_since_midnight(self) -> i128 {
        ((self.hour as i128) * 3600 + (self.minute as i128) * 60 + (self.second as i128))
            * NANOS_PER_SEC
            + (self.nanosecond as i128)
    }
}

/// Proleptic Gregorian calendar date.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub struct Date {
    year: i32,
    month: Month,
    day: u8,
}

impl Date {
    pub fn from_calendar_date(year: i32, month: Month, day: u8) -> Result<Self, TimeError> {
        let max_day = days_in_month(year as i64, month as u32) as u8;
        if day < 1 || day > max_day {
            return Err(TimeError("day out of range"));
        }
        Ok(Self { year, month, day })
    }

    pub const fn year(self) -> i32 {
        self.year
    }

    pub const fn month(self) -> Month {
        self.month
    }

    pub const fn day(self) -> u8 {
        self.day
    }

    pub fn previous_day(self) -> Option<Self> {
        let days = days_from_civil(self.year as i64, self.month as u32, self.day as u32)
            .checked_sub(1)?;
        let (y, m, d) = civil_from_days(days);
        Some(Self {
            year: i32::try_from(y).ok()?,
            month: Month::try_from(m as u8).ok()?,
            day: d as u8,
        })
    }

    pub fn next_day(self) -> Option<Self> {
        let days = days_from_civil(self.year as i64, self.month as u32, self.day as u32)
            .checked_add(1)?;
        let (y, m, d) = civil_from_days(days);
        Some(Self {
            year: i32::try_from(y).ok()?,
            month: Month::try_from(m as u8).ok()?,
            day: d as u8,
        })
    }

    pub fn checked_sub(self, duration: Duration) -> Option<Self> {
        let days = days_from_civil(self.year as i64, self.month as u32, self.day as u32)
            .checked_sub(duration.whole_days())?;
        let (y, m, d) = civil_from_days(days);
        Some(Self {
            year: i32::try_from(y).ok()?,
            month: Month::try_from(m as u8).ok()?,
            day: d as u8,
        })
    }

    pub const fn with_time(self, time: Time) -> PrimitiveDateTime {
        PrimitiveDateTime { date: self, time }
    }

    pub const fn midnight(self) -> PrimitiveDateTime {
        PrimitiveDateTime {
            date: self,
            time: Time::MIDNIGHT,
        }
    }

    pub fn parse(
        input: &str,
        _format: &format_description::well_known::Iso8601,
    ) -> Result<Self, TimeError> {
        let bytes = input.as_bytes();
        if bytes.len() != 10 || bytes[4] != b'-' || bytes[7] != b'-' {
            return Err(TimeError("invalid ISO 8601 date"));
        }
        let year: i32 = input[0..4].parse().map_err(|_| TimeError("invalid year"))?;
        let month_u8: u8 = input[5..7].parse().map_err(|_| TimeError("invalid month"))?;
        let day: u8 = input[8..10].parse().map_err(|_| TimeError("invalid day"))?;
        let month = Month::try_from(month_u8)?;
        Self::from_calendar_date(year, month, day)
    }
}

impl std::ops::Add<Duration> for Date {
    type Output = Self;
    fn add(self, rhs: Duration) -> Self {
        let days = days_from_civil(self.year as i64, self.month as u32, self.day as u32)
            + rhs.whole_days();
        let (y, m, d) = civil_from_days(days);
        Self {
            year: y as i32,
            month: Month::try_from(m as u8).unwrap_or(Month::January),
            day: d as u8,
        }
    }
}

impl std::ops::Sub<Duration> for Date {
    type Output = Self;
    fn sub(self, rhs: Duration) -> Self {
        let days = days_from_civil(self.year as i64, self.month as u32, self.day as u32)
            - rhs.whole_days();
        let (y, m, d) = civil_from_days(days);
        Self {
            year: y as i32,
            month: Month::try_from(m as u8).unwrap_or(Month::January),
            day: d as u8,
        }
    }
}

impl std::ops::Sub<Date> for Date {
    type Output = Duration;
    fn sub(self, rhs: Date) -> Duration {
        let a = days_from_civil(self.year as i64, self.month as u32, self.day as u32);
        let b = days_from_civil(rhs.year as i64, rhs.month as u32, rhs.day as u32);
        Duration::days(a - b)
    }
}

impl fmt::Display for Date {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:04}-{:02}-{:02}", self.year, self.month as u8, self.day)
    }
}

/// Calendar date and wall-clock time without timezone offset.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub struct PrimitiveDateTime {
    date: Date,
    time: Time,
}

impl PrimitiveDateTime {
    pub const fn new(date: Date, time: Time) -> Self {
        Self { date, time }
    }

    pub const fn date(self) -> Date {
        self.date
    }

    pub const fn time(self) -> Time {
        self.time
    }

    pub const fn year(self) -> i32 {
        self.date.year
    }

    pub const fn month(self) -> Month {
        self.date.month
    }

    pub const fn day(self) -> u8 {
        self.date.day
    }

    pub const fn hour(self) -> u8 {
        self.time.hour
    }

    pub const fn minute(self) -> u8 {
        self.time.minute
    }

    pub const fn second(self) -> u8 {
        self.time.second
    }

    pub fn assume_utc(self) -> OffsetDateTime {
        let days = days_from_civil(
            self.date.year as i64,
            self.date.month as u32,
            self.date.day as u32,
        );
        let nanos = (days as i128) * (SECS_PER_DAY as i128) * NANOS_PER_SEC
            + self.time.nanos_since_midnight();
        OffsetDateTime(nanos)
    }
}

impl Sub for PrimitiveDateTime {
    type Output = Duration;

    fn sub(self, rhs: Self) -> Self::Output {
        self.assume_utc() - rhs.assume_utc()
    }
}

impl Add<Duration> for PrimitiveDateTime {
    type Output = Self;

    fn add(self, rhs: Duration) -> Self::Output {
        let dt = self.assume_utc() + rhs;
        Self::new(dt.date(), dt.time())
    }
}

impl Sub<Duration> for PrimitiveDateTime {
    type Output = Self;

    fn sub(self, rhs: Duration) -> Self::Output {
        let dt = self.assume_utc() - rhs;
        Self::new(dt.date(), dt.time())
    }
}

/// UTC instant with nanosecond precision (drop-in replacement for `time::OffsetDateTime` in UTC).
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub struct OffsetDateTime(i128);

impl OffsetDateTime {
    pub const UNIX_EPOCH: Self = Self(0);

    pub fn now_utc() -> Self {
        Self(now_unix_nanos())
    }

    pub fn parse(
        input: &str,
        _format: &format_description::well_known::Rfc3339,
    ) -> Result<Self, TimeError> {
        Ok(Self(parse_rfc3339_unix_nanos(input)?))
    }

    pub fn format(
        &self,
        _format: &format_description::well_known::Rfc3339,
    ) -> Result<String, TimeError> {
        let secs = self.0.div_euclid(NANOS_PER_SEC) as i64;
        let subsec = self.0.rem_euclid(NANOS_PER_SEC) as u32;
        format_rfc3339_utc(secs, subsec)
    }

    pub fn from_unix_timestamp(unix_secs: i64) -> Result<Self, TimeError> {
        let days = unix_secs.div_euclid(SECS_PER_DAY);
        let (year, _, _) = civil_from_days(days);
        if !(-9999..=9999).contains(&year) {
            return Err(TimeError("timestamp out of range"));
        }
        Ok(Self((unix_secs as i128) * NANOS_PER_SEC))
    }

    pub fn from_unix_timestamp_nanos(unix_nanos: i128) -> Result<Self, TimeError> {
        let secs = unix_nanos.div_euclid(NANOS_PER_SEC);
        let secs_i64 = i64::try_from(secs).map_err(|_| TimeError("timestamp out of range"))?;
        let days = secs_i64.div_euclid(SECS_PER_DAY);
        let (year, _, _) = civil_from_days(days);
        if !(-9999..=9999).contains(&year) {
            return Err(TimeError("timestamp out of range"));
        }
        Ok(Self(unix_nanos))
    }

    pub const fn unix_timestamp(self) -> i64 {
        self.0.div_euclid(NANOS_PER_SEC) as i64
    }

    pub const fn unix_timestamp_nanos(self) -> i128 {
        self.0
    }

    pub const fn to_offset(self, _offset: UtcOffset) -> Self {
        self
    }

    pub fn date(self) -> Date {
        let secs = self.0.div_euclid(NANOS_PER_SEC) as i64;
        let days = secs.div_euclid(SECS_PER_DAY);
        let (year, month, day) = civil_from_days(days);
        Date {
            year: year as i32,
            month: Month::try_from(month as u8).expect("valid month"),
            day: day as u8,
        }
    }

    pub fn time(self) -> Time {
        let secs = self.0.div_euclid(NANOS_PER_SEC) as i64;
        let subsec = self.0.rem_euclid(NANOS_PER_SEC) as u32;
        let secs_of_day = secs.rem_euclid(SECS_PER_DAY) as u32;
        Time {
            hour: (secs_of_day / 3600) as u8,
            minute: ((secs_of_day % 3600) / 60) as u8,
            second: (secs_of_day % 60) as u8,
            nanosecond: subsec,
        }
    }

    pub fn year(self) -> i32 {
        self.date().year()
    }

    pub fn month(self) -> Month {
        self.date().month()
    }

    pub fn day(self) -> u8 {
        self.date().day()
    }

    pub fn hour(self) -> u8 {
        self.time().hour()
    }

    pub fn minute(self) -> u8 {
        self.time().minute()
    }

    pub fn second(self) -> u8 {
        self.time().second()
    }

    pub fn nanosecond(self) -> u32 {
        self.time().nanosecond()
    }

    pub fn millisecond(self) -> u16 {
        (self.nanosecond() / 1_000_000) as u16
    }

    pub fn replace_nanosecond(self, nanosecond: u32) -> Result<Self, TimeError> {
        if nanosecond >= 1_000_000_000 {
            return Err(TimeError("nanosecond out of range"));
        }
        let secs = self.0.div_euclid(NANOS_PER_SEC);
        Ok(Self(secs * NANOS_PER_SEC + (nanosecond as i128)))
    }

    pub fn replace_millisecond(self, millisecond: u16) -> Result<Self, TimeError> {
        if millisecond >= 1_000 {
            return Err(TimeError("millisecond out of range"));
        }
        self.replace_nanosecond((millisecond as u32) * 1_000_000)
    }

    pub fn checked_add(self, rhs: Duration) -> Option<Self> {
        self.0
            .checked_add(rhs.0)
            .and_then(|n| Self::from_unix_timestamp_nanos(n).ok())
    }

    pub fn checked_sub(self, rhs: Duration) -> Option<Self> {
        self.0
            .checked_sub(rhs.0)
            .and_then(|n| Self::from_unix_timestamp_nanos(n).ok())
    }

    pub fn saturating_add(self, rhs: Duration) -> Self {
        Self(self.0.saturating_add(rhs.0))
    }

    pub fn saturating_sub(self, rhs: Duration) -> Self {
        Self(self.0.saturating_sub(rhs.0))
    }
}

impl fmt::Display for OffsetDateTime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.format(&format_description::well_known::Rfc3339) {
            Ok(s) => f.write_str(&s),
            Err(_) => write!(f, "{}", self.0),
        }
    }
}

impl Sub for OffsetDateTime {
    type Output = Duration;

    fn sub(self, rhs: Self) -> Self::Output {
        Duration(self.0 - rhs.0)
    }
}

impl Add<Duration> for OffsetDateTime {
    type Output = Self;

    fn add(self, rhs: Duration) -> Self::Output {
        Self(self.0 + rhs.0)
    }
}

impl Sub<Duration> for OffsetDateTime {
    type Output = Self;

    fn sub(self, rhs: Duration) -> Self::Output {
        Self(self.0 - rhs.0)
    }
}

impl Add<std::time::Duration> for OffsetDateTime {
    type Output = Self;

    fn add(self, rhs: std::time::Duration) -> Self::Output {
        Self(self.0 + (rhs.as_nanos() as i128))
    }
}

impl Sub<std::time::Duration> for OffsetDateTime {
    type Output = Self;

    fn sub(self, rhs: std::time::Duration) -> Self::Output {
        Self(self.0 - (rhs.as_nanos() as i128))
    }
}

impl From<OffsetDateTime> for SystemTime {
    fn from(dt: OffsetDateTime) -> SystemTime {
        if dt.0 >= 0 {
            let secs = (dt.0 / NANOS_PER_SEC) as u64;
            let nanos = (dt.0 % NANOS_PER_SEC) as u32;
            UNIX_EPOCH + std::time::Duration::new(secs, nanos)
        } else {
            let abs = dt.0.unsigned_abs();
            let secs = (abs / (NANOS_PER_SEC as u128)) as u64;
            let nanos = (abs % (NANOS_PER_SEC as u128)) as u32;
            UNIX_EPOCH - std::time::Duration::new(secs, nanos)
        }
    }
}

impl From<SystemTime> for OffsetDateTime {
    fn from(st: SystemTime) -> OffsetDateTime {
        match st.duration_since(UNIX_EPOCH) {
            Ok(d) => Self(d.as_nanos() as i128),
            Err(e) => Self(-(e.duration().as_nanos() as i128)),
        }
    }
}

/// Current wall-clock time as nanoseconds since the Unix epoch (UTC).
pub fn now_unix_nanos() -> i128 {
    match SystemTime::now().duration_since(UNIX_EPOCH) {
        Ok(d) => d.as_nanos() as i128,
        Err(e) => -(e.duration().as_nanos() as i128),
    }
}

/// Current wall-clock time as whole milliseconds since the Unix epoch (UTC).
pub fn now_unix_millis() -> i64 {
    (now_unix_nanos() / 1_000_000) as i64
}

/// Current wall-clock time as whole seconds since the Unix epoch (UTC).
pub fn now_unix_secs() -> i64 {
    now_unix_nanos().div_euclid(NANOS_PER_SEC) as i64
}

/// Current UTC wall-clock time formatted as RFC 3339 (`YYYY-MM-DDTHH:MM:SS[.frac]Z`).
pub fn now_rfc3339() -> String {
    let nanos = now_unix_nanos();
    let secs = nanos.div_euclid(NANOS_PER_SEC) as i64;
    let subsec = nanos.rem_euclid(NANOS_PER_SEC) as u32;
    format_rfc3339_utc(secs, subsec).unwrap_or_else(|_| "1970-01-01T00:00:00Z".to_string())
}

/// Format a whole-second Unix timestamp as UTC RFC 3339 (`YYYY-MM-DDTHH:MM:SSZ`).
pub fn format_rfc3339_unix_secs(unix_secs: i64) -> Result<String, TimeError> {
    format_rfc3339_utc(unix_secs, 0)
}

/// Format `(unix_secs, subsec_nanos)` as UTC RFC 3339 (`YYYY-MM-DDTHH:MM:SS[.frac]Z`).
pub fn format_rfc3339_utc(unix_secs: i64, subsec_nanos: u32) -> Result<String, TimeError> {
    if subsec_nanos >= 1_000_000_000 {
        return Err(TimeError("nanoseconds out of range"));
    }
    let days = unix_secs.div_euclid(SECS_PER_DAY);
    let secs_of_day = unix_secs.rem_euclid(SECS_PER_DAY) as u32;
    let (year, month, day) = civil_from_days(days);
    if !(0..=9999).contains(&year) {
        return Err(TimeError("year out of RFC 3339 4-digit range"));
    }
    let hour = secs_of_day / 3600;
    let minute = (secs_of_day % 3600) / 60;
    let second = secs_of_day % 60;

    if subsec_nanos == 0 {
        Ok(format!(
            "{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z"
        ))
    } else {
        let mut frac = format!("{subsec_nanos:09}");
        while frac.ends_with('0') {
            frac.pop();
        }
        Ok(format!(
            "{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{frac}Z"
        ))
    }
}

/// Parse an RFC 3339 timestamp string into nanoseconds since the Unix epoch (UTC).
pub fn parse_rfc3339_unix_nanos(input: &str) -> Result<i128, TimeError> {
    let bytes = input.as_bytes();
    // Minimum valid RFC 3339: "YYYY-MM-DDTHH:MM:SSZ" (20 bytes)
    if bytes.len() < 20 {
        return Err(TimeError("RFC 3339 timestamp too short"));
    }

    let year = parse_digits(&bytes[0..4])? as i64;
    if bytes[4] != b'-' {
        return Err(TimeError("expected '-' after year"));
    }
    let month = parse_digits(&bytes[5..7])? as u32;
    if bytes[7] != b'-' {
        return Err(TimeError("expected '-' after month"));
    }
    let day = parse_digits(&bytes[8..10])? as u32;
    if !matches!(bytes[10], b'T' | b't' | b' ') {
        return Err(TimeError("expected 'T' separator between date and time"));
    }
    let hour = parse_digits(&bytes[11..13])? as u32;
    if bytes[13] != b':' {
        return Err(TimeError("expected ':' after hour"));
    }
    let minute = parse_digits(&bytes[14..16])? as u32;
    if bytes[16] != b':' {
        return Err(TimeError("expected ':' after minute"));
    }
    let second = parse_digits(&bytes[17..19])? as u32;

    if !(1..=12).contains(&month) {
        return Err(TimeError("month out of range"));
    }
    let max_day = days_in_month(year, month);
    if !(1..=max_day).contains(&day) {
        return Err(TimeError("day out of range"));
    }
    if hour > 23 || minute > 59 || second > 60 {
        return Err(TimeError("time component out of range"));
    }

    let mut idx = 19;
    let mut nanos: i128 = 0;
    if idx < bytes.len() && bytes[idx] == b'.' {
        idx += 1;
        let frac_start = idx;
        let mut scale: i128 = 100_000_000;
        while idx < bytes.len() && bytes[idx].is_ascii_digit() {
            if scale > 0 {
                nanos += ((bytes[idx] - b'0') as i128) * scale;
                scale /= 10;
            }
            idx += 1;
        }
        if idx == frac_start {
            return Err(TimeError("expected digits after decimal point"));
        }
    }

    if idx >= bytes.len() {
        return Err(TimeError("missing timezone offset"));
    }

    let offset_secs: i64 = match bytes[idx] {
        b'Z' | b'z' => {
            if idx + 1 != bytes.len() {
                return Err(TimeError("trailing characters after Z"));
            }
            0
        }
        b'+' | b'-' => {
            if idx + 6 != bytes.len() || bytes[idx + 3] != b':' {
                return Err(TimeError("invalid timezone offset format"));
            }
            let sign: i64 = if bytes[idx] == b'+' { 1 } else { -1 };
            let off_h = parse_digits(&bytes[idx + 1..idx + 3])? as i64;
            let off_m = parse_digits(&bytes[idx + 4..idx + 6])? as i64;
            if off_h > 23 || off_m > 59 {
                return Err(TimeError("timezone offset out of range"));
            }
            sign * (off_h * 3600 + off_m * 60)
        }
        _ => return Err(TimeError("invalid timezone designator")),
    };

    let days = days_from_civil(year, month, day);
    let base_local_secs = days * SECS_PER_DAY + (hour as i64) * 3600 + (minute as i64) * 60;
    let base_utc_secs = base_local_secs - offset_secs;
    if second == 60 {
        // RFC 3339 §5.7: leap seconds are only permitted at UTC 23:59:60.
        if base_utc_secs.rem_euclid(SECS_PER_DAY) != 23 * 3600 + 59 * 60 {
            return Err(TimeError("leap second only permitted at UTC 23:59:60"));
        }
    }
    let utc_secs = base_utc_secs + (second as i64);
    Ok((utc_secs as i128) * NANOS_PER_SEC + nanos)
}

/// Parse an RFC 3339 timestamp string into whole seconds since the Unix epoch (UTC).
pub fn parse_rfc3339_unix_secs(input: &str) -> Result<i64, TimeError> {
    Ok(parse_rfc3339_unix_nanos(input)?.div_euclid(NANOS_PER_SEC) as i64)
}

/// Return `true` when `input` is a valid RFC 3339 timestamp.
pub fn is_valid_rfc3339(input: &str) -> bool {
    parse_rfc3339_unix_nanos(input).is_ok()
}

/// Whole milliseconds elapsed between the RFC 3339 timestamp `input` and now.
pub fn age_millis_since_rfc3339(input: &str) -> Result<i128, TimeError> {
    let then = parse_rfc3339_unix_nanos(input)?;
    Ok((now_unix_nanos() - then) / 1_000_000)
}

fn parse_digits(slice: &[u8]) -> Result<u32, TimeError> {
    let mut val: u32 = 0;
    for &b in slice {
        if !b.is_ascii_digit() {
            return Err(TimeError("expected ASCII digit"));
        }
        val = val * 10 + (b - b'0') as u32;
    }
    Ok(val)
}

fn is_leap_year(year: i64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0)
}

fn days_in_month(year: i64, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => if is_leap_year(year) { 29 } else { 28 },
        _ => 0,
    }
}

/// Howard Hinnant's `days_from_civil`: days since 1970-01-01.
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = year - if month <= 2 { 1 } else { 0 };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let m = month as i64;
    let d = day as i64;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Howard Hinnant's `civil_from_days`: proleptic Gregorian `(year, month, day)`.
fn civil_from_days(days_since_epoch: i64) -> (i64, u32, u32) {
    let z = days_since_epoch + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    let year = y + if m <= 2 { 1 } else { 0 };
    (year, m as u32, d as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn epoch_and_known_dates_roundtrip() {
        assert_eq!(format_rfc3339_unix_secs(0).unwrap(), "1970-01-01T00:00:00Z");
        assert_eq!(parse_rfc3339_unix_secs("1970-01-01T00:00:00Z").unwrap(), 0);
        assert_eq!(
            format_rfc3339_unix_secs(1_700_000_000).unwrap(),
            "2023-11-14T22:13:20Z"
        );
        assert_eq!(
            parse_rfc3339_unix_secs("2023-11-14T22:13:20Z").unwrap(),
            1_700_000_000
        );
        assert_eq!(
            format_rfc3339_utc(1_700_000_000, 123_400_000).unwrap(),
            "2023-11-14T22:13:20.1234Z"
        );
        assert_eq!(
            parse_rfc3339_unix_nanos("2023-11-14T22:13:20.1234Z").unwrap(),
            1_700_000_000 * NANOS_PER_SEC + 123_400_000
        );
    }

    #[test]
    fn offsets_and_leap_years() {
        assert_eq!(
            parse_rfc3339_unix_secs("2024-02-29T02:00:00+02:00").unwrap(),
            parse_rfc3339_unix_secs("2024-02-29T00:00:00Z").unwrap()
        );
        assert_eq!(
            parse_rfc3339_unix_secs("2026-09-02T07:00:00-05:00").unwrap(),
            parse_rfc3339_unix_secs("2026-09-02T12:00:00Z").unwrap()
        );
        assert!(is_valid_rfc3339("2000-02-29T12:00:00Z"));
        assert!(!is_valid_rfc3339("1900-02-29T12:00:00Z"));
        assert!(!is_valid_rfc3339("2023-02-29T12:00:00Z"));
        assert!(!is_valid_rfc3339("not-a-timestamp"));
        assert!(!is_valid_rfc3339("2026-09-02T12:00:00"));
    }

    #[test]
    fn leap_second_timestamps_are_accepted() {
        // RFC 3339 §5.7 leap seconds (:60) map cleanly to the POSIX epoch second boundary.
        assert!(is_valid_rfc3339("2016-12-31T23:59:60Z"));
        assert_eq!(
            parse_rfc3339_unix_secs("2016-12-31T23:59:60Z").unwrap(),
            parse_rfc3339_unix_secs("2017-01-01T00:00:00Z").unwrap()
        );
        assert_eq!(
            parse_rfc3339_unix_secs("1990-12-31T15:59:60-08:00").unwrap(),
            parse_rfc3339_unix_secs("1991-01-01T00:00:00Z").unwrap()
        );
        assert_eq!(
            parse_rfc3339_unix_secs("1991-01-01T00:59:60+01:00").unwrap(),
            parse_rfc3339_unix_secs("1991-01-01T00:00:00Z").unwrap()
        );
        // Arbitrary non-23:59 UTC leap seconds must be rejected (RFC 3339 §5.7).
        assert!(!is_valid_rfc3339("2025-03-12T12:34:60Z"));
        assert!(!is_valid_rfc3339("2025-03-12T23:58:60Z"));
        assert!(!is_valid_rfc3339("2025-03-12T23:59:60+01:00"));
        // :61 remains invalid.
        assert!(!is_valid_rfc3339("2016-12-31T23:59:61Z"));
    }

    #[test]
    fn now_rfc3339_parses_back() {
        let now = now_rfc3339();
        assert!(is_valid_rfc3339(&now), "invalid now_rfc3339: {now}");
        let age = age_millis_since_rfc3339(&now).unwrap();
        assert!(age.abs() < 5_000, "unexpected age_ms: {age}");
    }
}
