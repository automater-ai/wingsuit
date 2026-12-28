//! Compact `chrono`-compatible date/time API built on `automater_std::time` and `tz`.

use std::cmp::Ordering;
use std::fmt;
use std::ops::{Add, Neg, Sub};
use std::str::FromStr;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::time::{now_unix_nanos, TimeError};
use crate::tz::Tz;

const SECS_PER_DAY: i64 = 86_400;
const NANOS_PER_SEC: i128 = 1_000_000_000;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SecondsFormat {
    Secs,
    Millis,
    Micros,
    Nanos,
    AutoSi,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub enum Weekday {
    Mon = 0,
    Tue = 1,
    Wed = 2,
    Thu = 3,
    Fri = 4,
    Sat = 5,
    Sun = 6,
}

impl Weekday {
    pub fn num_days_from_monday(&self) -> u32 {
        *self as u32
    }
    pub fn num_days_from_sunday(&self) -> u32 {
        (*self as u32 + 1) % 7
    }
    pub fn number_from_monday(&self) -> u32 {
        self.num_days_from_monday() + 1
    }
    pub fn number_from_sunday(&self) -> u32 {
        self.num_days_from_sunday() + 1
    }
}

pub trait Datelike {
    fn year(&self) -> i32;
    fn month(&self) -> u32;
    fn month0(&self) -> u32 {
        self.month() - 1
    }
    fn day(&self) -> u32;
    fn day0(&self) -> u32 {
        self.day() - 1
    }
    fn ordinal(&self) -> u32;
    fn ordinal0(&self) -> u32 {
        self.ordinal() - 1
    }
    fn weekday(&self) -> Weekday;
}

pub trait Timelike {
    fn hour(&self) -> u32;
    fn minute(&self) -> u32;
    fn second(&self) -> u32;
    fn nanosecond(&self) -> u32;
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub struct TimeDelta(i128);

pub type Duration = TimeDelta;

impl TimeDelta {
    pub const ZERO: Self = Self(0);

    pub const fn nanoseconds(nanos: i64) -> Self {
        Self(nanos as i128)
    }
    pub const fn microseconds(micros: i64) -> Self {
        Self((micros as i128) * 1_000)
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

    pub const fn num_nanoseconds(&self) -> Option<i64> {
        if self.0 >= i64::MIN as i128 && self.0 <= i64::MAX as i128 {
            Some(self.0 as i64)
        } else {
            None
        }
    }
    pub const fn num_microseconds(&self) -> Option<i64> {
        Some((self.0 / 1_000) as i64)
    }
    pub const fn num_milliseconds(&self) -> i64 {
        (self.0 / 1_000_000) as i64
    }
    pub const fn num_seconds(&self) -> i64 {
        (self.0 / NANOS_PER_SEC) as i64
    }
    pub const fn num_minutes(&self) -> i64 {
        (self.0 / (60 * NANOS_PER_SEC)) as i64
    }
    pub const fn num_hours(&self) -> i64 {
        (self.0 / (3600 * NANOS_PER_SEC)) as i64
    }
    pub const fn num_days(&self) -> i64 {
        (self.0 / ((SECS_PER_DAY as i128) * NANOS_PER_SEC)) as i64
    }
    pub const fn abs(&self) -> Self {
        Self(self.0.abs())
    }
    pub fn to_std(&self) -> Result<std::time::Duration, TimeError> {
        if self.0 < 0 {
            return Err(TimeError("negative duration"));
        }
        let secs = (self.0 / NANOS_PER_SEC) as u64;
        let nanos = (self.0 % NANOS_PER_SEC) as u32;
        Ok(std::time::Duration::new(secs, nanos))
    }
    pub fn from_std(d: std::time::Duration) -> Result<Self, TimeError> {
        i128::try_from(d.as_nanos())
            .map(Self)
            .map_err(|_| TimeError("duration overflow"))
    }
}

impl Add for TimeDelta {
    type Output = Self;
    fn add(self, rhs: Self) -> Self {
        Self(self.0.saturating_add(rhs.0))
    }
}

impl Sub for TimeDelta {
    type Output = Self;
    fn sub(self, rhs: Self) -> Self {
        Self(self.0.saturating_sub(rhs.0))
    }
}

impl Neg for TimeDelta {
    type Output = Self;
    fn neg(self) -> Self {
        Self(self.0.saturating_neg())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub struct NaiveDate {
    year: i32,
    month: u8,
    day: u8,
}

impl NaiveDate {
    pub fn from_ymd_opt(year: i32, month: u32, day: u32) -> Option<Self> {
        if !(1..=12).contains(&month) {
            return None;
        }
        let max_d = days_in_month(year as i64, month);
        if !(1..=max_d).contains(&day) {
            return None;
        }
        Some(Self {
            year,
            month: month as u8,
            day: day as u8,
        })
    }

    pub fn from_num_days_from_ce_opt(days: i32) -> Option<Self> {
        let unix_days = days as i64 - 719_163;
        let (y, m, d) = civil_from_days(unix_days);
        i32::try_from(y).ok().and_then(|yi| Self::from_ymd_opt(yi, m, d))
    }

    pub fn parse_from_str(s: &str, fmt: &str) -> Result<Self, TimeError> {
        if fmt == "%Y-%m-%d" {
            let b = s.as_bytes();
            if !s.is_ascii() || b.len() != 10 || b[4] != b'-' || b[7] != b'-' {
                return Err(TimeError("invalid YYYY-MM-DD date"));
            }
            let y: i32 = s[0..4].parse().map_err(|_| TimeError("invalid year"))?;
            let m: u32 = s[5..7].parse().map_err(|_| TimeError("invalid month"))?;
            let d: u32 = s[8..10].parse().map_err(|_| TimeError("invalid day"))?;
            Self::from_ymd_opt(y, m, d).ok_or(TimeError("date out of range"))
        } else {
            Err(TimeError("unsupported NaiveDate format"))
        }
    }

    pub fn and_hms_opt(self, hour: u32, min: u32, sec: u32) -> Option<NaiveDateTime> {
        let time = NaiveTime::from_hms_opt(hour, min, sec)?;
        Some(NaiveDateTime { date: self, time })
    }

    pub fn and_hms_nano_opt(
        self,
        hour: u32,
        min: u32,
        sec: u32,
        nano: u32,
    ) -> Option<NaiveDateTime> {
        let time = NaiveTime::from_hms_nano_opt(hour, min, sec, nano)?;
        Some(NaiveDateTime { date: self, time })
    }

    pub fn and_time(self, time: NaiveTime) -> NaiveDateTime {
        NaiveDateTime { date: self, time }
    }

    pub fn succ_opt(self) -> Option<Self> {
        let days = days_from_civil(self.year as i64, self.month as u32, self.day as u32) + 1;
        let (y, m, d) = civil_from_days(days);
        i32::try_from(y).ok().and_then(|yi| Self::from_ymd_opt(yi, m, d))
    }

    pub fn pred_opt(self) -> Option<Self> {
        let days = days_from_civil(self.year as i64, self.month as u32, self.day as u32) - 1;
        let (y, m, d) = civil_from_days(days);
        i32::try_from(y).ok().and_then(|yi| Self::from_ymd_opt(yi, m, d))
    }

    pub fn signed_duration_since(self, rhs: Self) -> TimeDelta {
        let d1 = days_from_civil(self.year as i64, self.month as u32, self.day as u32);
        let d2 = days_from_civil(rhs.year as i64, rhs.month as u32, rhs.day as u32);
        TimeDelta::days(d1 - d2)
    }

    pub fn format<'a>(&'a self, fmt: &'a str) -> FormattedDate<'a> {
        FormattedDate { date: *self, fmt }
    }
}

pub struct FormattedDate<'a> {
    date: NaiveDate,
    fmt: &'a str,
}

impl fmt::Display for FormattedDate<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.fmt {
            "%Y-%m-%d" => write!(f, "{:04}-{:02}-{:02}", self.date.year, self.date.month, self.date.day),
            "%Y-%m" => write!(f, "{:04}-{:02}", self.date.year, self.date.month),
            _ => write!(f, "{:04}-{:02}-{:02}", self.date.year, self.date.month, self.date.day),
        }
    }
}

impl Datelike for NaiveDate {
    fn year(&self) -> i32 {
        self.year
    }
    fn month(&self) -> u32 {
        self.month as u32
    }
    fn day(&self) -> u32 {
        self.day as u32
    }
    fn ordinal(&self) -> u32 {
        let start = days_from_civil(self.year as i64, 1, 1);
        let cur = days_from_civil(self.year as i64, self.month as u32, self.day as u32);
        (cur - start + 1) as u32
    }
    fn weekday(&self) -> Weekday {
        // 1970-01-01 was Thursday (index 3 from Monday)
        let days = days_from_civil(self.year as i64, self.month as u32, self.day as u32);
        match (days + 3).rem_euclid(7) {
            0 => Weekday::Mon,
            1 => Weekday::Tue,
            2 => Weekday::Wed,
            3 => Weekday::Thu,
            4 => Weekday::Fri,
            5 => Weekday::Sat,
            _ => Weekday::Sun,
        }
    }
}

impl fmt::Display for NaiveDate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:04}-{:02}-{:02}", self.year, self.month, self.day)
    }
}

impl FromStr for NaiveDate {
    type Err = TimeError;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse_from_str(s, "%Y-%m-%d")
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub struct NaiveTime {
    hour: u8,
    minute: u8,
    second: u8,
    nanosecond: u32,
}

impl NaiveTime {
    pub fn from_hms_opt(hour: u32, min: u32, sec: u32) -> Option<Self> {
        Self::from_hms_nano_opt(hour, min, sec, 0)
    }

    pub fn from_hms_nano_opt(hour: u32, min: u32, sec: u32, nano: u32) -> Option<Self> {
        if hour > 23 || min > 59 || sec > 59 || nano >= 1_000_000_000 {
            return None;
        }
        Some(Self {
            hour: hour as u8,
            minute: min as u8,
            second: sec as u8,
            nanosecond: nano,
        })
    }
}

impl Timelike for NaiveTime {
    fn hour(&self) -> u32 {
        self.hour as u32
    }
    fn minute(&self) -> u32 {
        self.minute as u32
    }
    fn second(&self) -> u32 {
        self.second as u32
    }
    fn nanosecond(&self) -> u32 {
        self.nanosecond
    }
}

impl fmt::Display for NaiveTime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.nanosecond == 0 {
            write!(f, "{:02}:{:02}:{:02}", self.hour, self.minute, self.second)
        } else {
            write!(
                f,
                "{:02}:{:02}:{:02}.{:09}",
                self.hour, self.minute, self.second, self.nanosecond
            )
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub struct NaiveDateTime {
    date: NaiveDate,
    time: NaiveTime,
}

impl NaiveDateTime {
    pub fn date(&self) -> NaiveDate {
        self.date
    }
    pub fn time(&self) -> NaiveTime {
        self.time
    }
    pub fn and_utc(&self) -> DateTime<Utc> {
        let nanos = self.unix_nanos();
        DateTime {
            utc_nanos: nanos,
            offset: Utc,
        }
    }
    fn unix_nanos(&self) -> i128 {
        let days = days_from_civil(
            self.date.year as i64,
            self.date.month as u32,
            self.date.day as u32,
        );
        let secs = days * SECS_PER_DAY
            + (self.time.hour as i64) * 3600
            + (self.time.minute as i64) * 60
            + (self.time.second as i64);
        (secs as i128) * NANOS_PER_SEC + (self.time.nanosecond as i128)
    }
    fn from_unix_nanos(nanos: i128) -> Self {
        let secs = nanos.div_euclid(NANOS_PER_SEC) as i64;
        let subsec = nanos.rem_euclid(NANOS_PER_SEC) as u32;
        let days = secs.div_euclid(SECS_PER_DAY);
        let sod = secs.rem_euclid(SECS_PER_DAY) as u32;
        let (y, m, d) = civil_from_days(days);
        Self {
            date: NaiveDate {
                year: y as i32,
                month: m as u8,
                day: d as u8,
            },
            time: NaiveTime {
                hour: (sod / 3600) as u8,
                minute: ((sod % 3600) / 60) as u8,
                second: (sod % 60) as u8,
                nanosecond: subsec,
            },
        }
    }
}

impl Datelike for NaiveDateTime {
    fn year(&self) -> i32 {
        self.date.year()
    }
    fn month(&self) -> u32 {
        self.date.month()
    }
    fn day(&self) -> u32 {
        self.date.day()
    }
    fn ordinal(&self) -> u32 {
        self.date.ordinal()
    }
    fn weekday(&self) -> Weekday {
        self.date.weekday()
    }
}

impl Timelike for NaiveDateTime {
    fn hour(&self) -> u32 {
        self.time.hour()
    }
    fn minute(&self) -> u32 {
        self.time.minute()
    }
    fn second(&self) -> u32 {
        self.time.second()
    }
    fn nanosecond(&self) -> u32 {
        self.time.nanosecond()
    }
}

pub trait Offset: Clone + Copy + fmt::Debug + PartialEq + Eq {
    fn local_minus_utc(&self) -> i32;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LocalResult<T> {
    None,
    Single(T),
    Ambiguous(T, T),
}

impl<T> LocalResult<T> {
    pub fn single(self) -> Option<T> {
        match self {
            Self::Single(v) => Some(v),
            _ => None,
        }
    }
    pub fn earliest(self) -> Option<T> {
        match self {
            Self::Single(v) | Self::Ambiguous(v, _) => Some(v),
            Self::None => None,
        }
    }
    pub fn latest(self) -> Option<T> {
        match self {
            Self::Single(v) | Self::Ambiguous(_, v) => Some(v),
            Self::None => None,
        }
    }
    pub fn unwrap(self) -> T {
        match self {
            Self::Single(v) => v,
            Self::None => panic!("called LocalResult::unwrap() on None"),
            Self::Ambiguous(..) => panic!("called LocalResult::unwrap() on Ambiguous"),
        }
    }
    pub fn map<U>(self, f: impl FnOnce(T) -> U) -> LocalResult<U> {
        match self {
            Self::None => LocalResult::None,
            Self::Single(v) => LocalResult::Single(f(v)),
            Self::Ambiguous(_a, _b) => panic!("ambiguous LocalResult::map unsupported"),
        }
    }
}

pub trait TimeZone: Sized + Clone {
    type Offset: Offset;

    fn from_utc_datetime(&self, naive: &NaiveDateTime) -> DateTime<Self>;
    fn from_local_datetime(&self, naive: &NaiveDateTime) -> LocalResult<DateTime<Self>>;

    fn with_ymd_and_hms(
        &self,
        year: i32,
        month: u32,
        day: u32,
        hour: u32,
        min: u32,
        sec: u32,
    ) -> LocalResult<DateTime<Self>> {
        let Some(ndt) = NaiveDate::from_ymd_opt(year, month, day)
            .and_then(|d| d.and_hms_opt(hour, min, sec))
        else {
            return LocalResult::None;
        };
        self.from_local_datetime(&ndt)
    }

    fn timestamp_opt(&self, secs: i64, nsecs: u32) -> LocalResult<DateTime<Self>> {
        if nsecs >= 1_000_000_000 || !(-8_200_000_000_000..=8_200_000_000_000).contains(&secs) {
            return LocalResult::None;
        }
        let nanos = (secs as i128) * NANOS_PER_SEC + (nsecs as i128);
        let ndt = NaiveDateTime::from_unix_nanos(nanos);
        LocalResult::Single(self.from_utc_datetime(&ndt))
    }

    fn timestamp_millis_opt(&self, millis: i64) -> LocalResult<DateTime<Self>> {
        let secs = millis.div_euclid(1_000);
        let nsecs = (millis.rem_euclid(1_000) as u32) * 1_000_000;
        self.timestamp_opt(secs, nsecs)
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
pub struct Utc;

impl Utc {
    pub fn now() -> DateTime<Utc> {
        DateTime {
            utc_nanos: now_unix_nanos(),
            offset: Utc,
        }
    }
}

impl Offset for Utc {
    fn local_minus_utc(&self) -> i32 {
        0
    }
}

impl TimeZone for Utc {
    type Offset = Utc;

    fn from_utc_datetime(&self, naive: &NaiveDateTime) -> DateTime<Self> {
        DateTime {
            utc_nanos: naive.unix_nanos(),
            offset: Utc,
        }
    }

    fn from_local_datetime(&self, naive: &NaiveDateTime) -> LocalResult<DateTime<Self>> {
        LocalResult::Single(self.from_utc_datetime(naive))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct FixedOffset {
    secs: i32,
}

impl FixedOffset {
    pub fn east_opt(secs: i32) -> Option<Self> {
        if secs.abs() >= SECS_PER_DAY as i32 {
            return None;
        }
        Some(Self { secs })
    }

    pub fn west_opt(secs: i32) -> Option<Self> {
        secs.checked_neg().and_then(Self::east_opt)
    }

    pub fn local_minus_utc(&self) -> i32 {
        self.secs
    }
}

impl Offset for FixedOffset {
    fn local_minus_utc(&self) -> i32 {
        self.secs
    }
}

impl TimeZone for FixedOffset {
    type Offset = FixedOffset;

    fn from_utc_datetime(&self, naive: &NaiveDateTime) -> DateTime<Self> {
        DateTime {
            utc_nanos: naive.unix_nanos(),
            offset: *self,
        }
    }

    fn from_local_datetime(&self, naive: &NaiveDateTime) -> LocalResult<DateTime<Self>> {
        let utc_nanos = naive.unix_nanos() - (self.secs as i128) * NANOS_PER_SEC;
        LocalResult::Single(DateTime {
            utc_nanos,
            offset: *self,
        })
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Local;

impl Local {
    pub fn now() -> DateTime<Local> {
        let utc_nanos = now_unix_nanos();
        let secs = utc_nanos.div_euclid(NANOS_PER_SEC) as i64;
        DateTime {
            utc_nanos,
            offset: FixedOffset {
                secs: local_offset_for_utc_secs(secs),
            },
        }
    }
}

impl TimeZone for Local {
    type Offset = FixedOffset;

    fn from_utc_datetime(&self, naive: &NaiveDateTime) -> DateTime<Self> {
        let utc_nanos = naive.unix_nanos();
        let secs = utc_nanos.div_euclid(NANOS_PER_SEC) as i64;
        DateTime {
            utc_nanos,
            offset: FixedOffset {
                secs: local_offset_for_utc_secs(secs),
            },
        }
    }

    fn from_local_datetime(&self, naive: &NaiveDateTime) -> LocalResult<DateTime<Self>> {
        let local_secs = naive.unix_nanos().div_euclid(NANOS_PER_SEC) as i64;
        let off = local_offset_for_local_secs(local_secs);
        let utc_nanos = naive.unix_nanos() - (off as i128) * NANOS_PER_SEC;
        LocalResult::Single(DateTime {
            utc_nanos,
            offset: FixedOffset { secs: off },
        })
    }
}

impl Offset for crate::tz::OffsetInfo {
    fn local_minus_utc(&self) -> i32 {
        self.utc_offset_secs
    }
}

impl TimeZone for Tz {
    type Offset = crate::tz::OffsetInfo;

    fn from_utc_datetime(&self, naive: &NaiveDateTime) -> DateTime<Self> {
        let utc_nanos = naive.unix_nanos();
        let secs = utc_nanos.div_euclid(NANOS_PER_SEC) as i64;
        DateTime {
            utc_nanos,
            offset: self.offset_at(secs),
        }
    }

    fn from_local_datetime(&self, naive: &NaiveDateTime) -> LocalResult<DateTime<Self>> {
        let approx_local = naive.unix_nanos().div_euclid(NANOS_PER_SEC) as i64;
        let off1 = self.offset_at(approx_local).utc_offset_secs;
        let utc_secs = approx_local - off1 as i64;
        let off2 = self.offset_at(utc_secs);
        let utc_nanos = naive.unix_nanos() - (off2.utc_offset_secs as i128) * NANOS_PER_SEC;
        LocalResult::Single(DateTime {
            utc_nanos,
            offset: off2,
        })
    }
}

#[derive(Clone, Copy)]
pub struct DateTime<Tz: TimeZone> {
    utc_nanos: i128,
    offset: Tz::Offset,
}

impl<Tz: TimeZone> fmt::Debug for DateTime<Tz> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.to_rfc3339())
    }
}

impl<Tz: TimeZone> fmt::Display for DateTime<Tz> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.to_rfc3339())
    }
}

impl<Tz1: TimeZone, Tz2: TimeZone> PartialEq<DateTime<Tz2>> for DateTime<Tz1> {
    fn eq(&self, other: &DateTime<Tz2>) -> bool {
        self.utc_nanos == other.utc_nanos
    }
}

impl<Tz: TimeZone> Eq for DateTime<Tz> {}

impl<Tz1: TimeZone, Tz2: TimeZone> PartialOrd<DateTime<Tz2>> for DateTime<Tz1> {
    fn partial_cmp(&self, other: &DateTime<Tz2>) -> Option<Ordering> {
        self.utc_nanos.partial_cmp(&other.utc_nanos)
    }
}

impl<Tz: TimeZone> Ord for DateTime<Tz> {
    fn cmp(&self, other: &Self) -> Ordering {
        self.utc_nanos.cmp(&other.utc_nanos)
    }
}

impl<Tz: TimeZone> std::hash::Hash for DateTime<Tz> {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.utc_nanos.hash(state);
    }
}

impl DateTime<Utc> {
    pub const UNIX_EPOCH: Self = Self {
        utc_nanos: 0,
        offset: Utc,
    };

    pub fn from_timestamp(secs: i64, nsecs: u32) -> Option<Self> {
        if nsecs >= 1_000_000_000 {
            return None;
        }
        Some(Self {
            utc_nanos: (secs as i128) * NANOS_PER_SEC + (nsecs as i128),
            offset: Utc,
        })
    }

    pub fn from_timestamp_millis(millis: i64) -> Option<Self> {
        Some(Self {
            utc_nanos: (millis as i128) * 1_000_000,
            offset: Utc,
        })
    }

    pub fn from_timestamp_nanos(nanos: i64) -> Self {
        Self {
            utc_nanos: nanos as i128,
            offset: Utc,
        }
    }
}

impl DateTime<FixedOffset> {
    pub fn parse_from_rfc3339(s: &str) -> Result<Self, TimeError> {
        let (utc_nanos, offset_secs) = parse_rfc3339_with_offset(s)?;
        Ok(Self {
            utc_nanos,
            offset: FixedOffset { secs: offset_secs },
        })
    }

    pub fn parse_from_str(s: &str, fmt: &str) -> Result<Self, TimeError> {
        if fmt == "%Y-%m-%d %H:%M:%S%.f%:z" {
            return parse_sqlite_datetime_with_tz(s);
        }
        if fmt == "%+" || fmt == "%Y-%m-%dT%H:%M:%S%.f%:z" {
            return Self::parse_from_rfc3339(s);
        }
        Err(TimeError("unsupported DateTime::parse_from_str format"))
    }
}

impl<Tz: TimeZone> DateTime<Tz> {
    pub fn with_timezone<Tz2: TimeZone>(&self, tz: &Tz2) -> DateTime<Tz2> {
        let ndt = self.naive_utc();
        tz.from_utc_datetime(&ndt)
    }

    pub fn offset(&self) -> &Tz::Offset {
        &self.offset
    }

    pub fn naive_utc(&self) -> NaiveDateTime {
        NaiveDateTime::from_unix_nanos(self.utc_nanos)
    }

    pub fn naive_local(&self) -> NaiveDateTime {
        let local_nanos = self.utc_nanos + (self.offset.local_minus_utc() as i128) * NANOS_PER_SEC;
        NaiveDateTime::from_unix_nanos(local_nanos)
    }

    pub fn date_naive(&self) -> NaiveDate {
        self.naive_local().date()
    }

    pub fn time(&self) -> NaiveTime {
        self.naive_local().time()
    }

    pub fn timestamp(&self) -> i64 {
        self.utc_nanos.div_euclid(NANOS_PER_SEC) as i64
    }

    pub fn timestamp_millis(&self) -> i64 {
        self.utc_nanos.div_euclid(1_000_000) as i64
    }

    pub fn timestamp_nanos_opt(&self) -> Option<i64> {
        i64::try_from(self.utc_nanos).ok()
    }

    pub fn timestamp_subsec_nanos(&self) -> u32 {
        self.utc_nanos.rem_euclid(NANOS_PER_SEC) as u32
    }

    pub fn checked_add_signed(self, rhs: TimeDelta) -> Option<Self> {
        self.utc_nanos.checked_add(rhs.0).map(|utc_nanos| Self {
            utc_nanos,
            offset: self.offset,
        })
    }

    pub fn checked_sub_signed(self, rhs: TimeDelta) -> Option<Self> {
        self.utc_nanos.checked_sub(rhs.0).map(|utc_nanos| Self {
            utc_nanos,
            offset: self.offset,
        })
    }

    pub fn signed_duration_since<Tz2: TimeZone>(self, rhs: DateTime<Tz2>) -> TimeDelta {
        TimeDelta(self.utc_nanos.saturating_sub(rhs.utc_nanos))
    }

    pub fn to_rfc3339(&self) -> String {
        self.to_rfc3339_opts(SecondsFormat::AutoSi, false)
    }

    pub fn to_rfc3339_opts(&self, secform: SecondsFormat, use_z: bool) -> String {
        let off = self.offset.local_minus_utc();
        let local = self.naive_local();
        let d = local.date();
        let t = local.time();
        let frac = match secform {
            SecondsFormat::Secs => String::new(),
            SecondsFormat::Millis => format!(".{:03}", t.nanosecond / 1_000_000),
            SecondsFormat::Micros => format!(".{:06}", t.nanosecond / 1_000),
            SecondsFormat::Nanos => format!(".{:09}", t.nanosecond),
            SecondsFormat::AutoSi => {
                if t.nanosecond == 0 {
                    String::new()
                } else if t.nanosecond % 1_000_000 == 0 {
                    format!(".{:03}", t.nanosecond / 1_000_000)
                } else if t.nanosecond % 1_000 == 0 {
                    format!(".{:06}", t.nanosecond / 1_000)
                } else {
                    format!(".{:09}", t.nanosecond)
                }
            }
        };
        let tz_suffix = if off == 0 && use_z {
            "Z".to_string()
        } else {
            let sign = if off >= 0 { '+' } else { '-' };
            let abs = off.abs();
            let hh = abs / 3600;
            let mm = (abs % 3600) / 60;
            format!("{sign}{hh:02}:{mm:02}")
        };
        format!(
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}{}{}",
            d.year, d.month, d.day, t.hour, t.minute, t.second, frac, tz_suffix
        )
    }
}

impl<Tz: TimeZone> Datelike for DateTime<Tz> {
    fn year(&self) -> i32 {
        self.naive_local().year()
    }
    fn month(&self) -> u32 {
        self.naive_local().month()
    }
    fn day(&self) -> u32 {
        self.naive_local().day()
    }
    fn ordinal(&self) -> u32 {
        self.naive_local().ordinal()
    }
    fn weekday(&self) -> Weekday {
        self.naive_local().weekday()
    }
}

impl<Tz: TimeZone> Timelike for DateTime<Tz> {
    fn hour(&self) -> u32 {
        self.naive_local().hour()
    }
    fn minute(&self) -> u32 {
        self.naive_local().minute()
    }
    fn second(&self) -> u32 {
        self.naive_local().second()
    }
    fn nanosecond(&self) -> u32 {
        self.naive_local().nanosecond()
    }
}

impl<Tz: TimeZone> Add<TimeDelta> for DateTime<Tz> {
    type Output = Self;
    fn add(self, rhs: TimeDelta) -> Self {
        Self {
            utc_nanos: self.utc_nanos + rhs.0,
            offset: self.offset,
        }
    }
}

impl<Tz: TimeZone> Sub<TimeDelta> for DateTime<Tz> {
    type Output = Self;
    fn sub(self, rhs: TimeDelta) -> Self {
        Self {
            utc_nanos: self.utc_nanos - rhs.0,
            offset: self.offset,
        }
    }
}

impl<Tz: TimeZone> Sub for DateTime<Tz> {
    type Output = TimeDelta;
    fn sub(self, rhs: Self) -> TimeDelta {
        TimeDelta(self.utc_nanos.saturating_sub(rhs.utc_nanos))
    }
}

impl From<SystemTime> for DateTime<Utc> {
    fn from(st: SystemTime) -> Self {
        let utc_nanos = match st.duration_since(UNIX_EPOCH) {
            Ok(d) => d.as_nanos() as i128,
            Err(e) => -(e.duration().as_nanos() as i128),
        };
        Self {
            utc_nanos,
            offset: Utc,
        }
    }
}

impl From<DateTime<FixedOffset>> for DateTime<Utc> {
    fn from(dt: DateTime<FixedOffset>) -> Self {
        dt.with_timezone(&Utc)
    }
}

impl From<DateTime<Local>> for DateTime<Utc> {
    fn from(dt: DateTime<Local>) -> Self {
        dt.with_timezone(&Utc)
    }
}

impl From<DateTime<Utc>> for DateTime<FixedOffset> {
    fn from(dt: DateTime<Utc>) -> Self {
        Self {
            utc_nanos: dt.utc_nanos,
            offset: FixedOffset { secs: 0 },
        }
    }
}

impl FromStr for DateTime<Utc> {
    type Err = TimeError;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ok(DateTime::<FixedOffset>::parse_from_rfc3339(s)?.with_timezone(&Utc))
    }
}

impl FromStr for DateTime<FixedOffset> {
    type Err = TimeError;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse_from_rfc3339(s)
    }
}

fn parse_rfc3339_with_offset(input: &str) -> Result<(i128, i32), TimeError> {
    if !input.is_ascii() {
        return Err(TimeError("non-ASCII characters in RFC 3339 timestamp"));
    }
    let bytes = input.as_bytes();
    if bytes.len() < 20 {
        return Err(TimeError("RFC 3339 timestamp too short"));
    }
    let year: i64 = input[0..4].parse().map_err(|_| TimeError("bad year"))?;
    if bytes[4] != b'-' || bytes[7] != b'-' {
        return Err(TimeError("expected '-'"));
    }
    let month: u32 = input[5..7].parse().map_err(|_| TimeError("bad month"))?;
    let day: u32 = input[8..10].parse().map_err(|_| TimeError("bad day"))?;
    if !matches!(bytes[10], b'T' | b't' | b' ') {
        return Err(TimeError("expected T/space separator"));
    }
    if bytes[13] != b':' || bytes[16] != b':' {
        return Err(TimeError("expected ':'"));
    }
    let hour: u32 = input[11..13].parse().map_err(|_| TimeError("bad hour"))?;
    let minute: u32 = input[14..16].parse().map_err(|_| TimeError("bad minute"))?;
    let second: u32 = input[17..19].parse().map_err(|_| TimeError("bad second"))?;
    if !(1..=12).contains(&month) || !(1..=days_in_month(year, month)).contains(&day) {
        return Err(TimeError("date out of range"));
    }
    if hour > 23 || minute > 59 || second > 59 {
        return Err(TimeError("time out of range"));
    }

    let mut idx = 19;
    let mut nanos: i128 = 0;
    if idx < bytes.len() && bytes[idx] == b'.' {
        idx += 1;
        let start = idx;
        let mut scale: i128 = 100_000_000;
        while idx < bytes.len() && bytes[idx].is_ascii_digit() {
            if scale > 0 {
                nanos += ((bytes[idx] - b'0') as i128) * scale;
                scale /= 10;
            }
            idx += 1;
        }
        if idx == start {
            return Err(TimeError("empty fractional seconds"));
        }
    }
    if idx >= bytes.len() {
        return Err(TimeError("missing timezone offset"));
    }
    let offset_secs: i32 = match bytes[idx] {
        b'Z' | b'z' => {
            if idx + 1 != bytes.len() {
                return Err(TimeError("trailing characters after Z"));
            }
            0
        }
        b'+' | b'-' => {
            let sign: i32 = if bytes[idx] == b'+' { 1 } else { -1 };
            let rest = &input[idx + 1..];
            let (oh, om) = if rest.len() == 5 && rest.as_bytes()[2] == b':' {
                (&rest[0..2], &rest[3..5])
            } else if rest.len() == 4 {
                (&rest[0..2], &rest[2..4])
            } else {
                return Err(TimeError("invalid timezone offset"));
            };
            let h: i32 = oh.parse().map_err(|_| TimeError("bad offset hour"))?;
            let m: i32 = om.parse().map_err(|_| TimeError("bad offset minute"))?;
            if h > 23 || m > 59 {
                return Err(TimeError("offset out of range"));
            }
            sign * (h * 3600 + m * 60)
        }
        _ => return Err(TimeError("invalid timezone designator")),
    };

    let days = days_from_civil(year, month, day);
    let base_local_secs = days * SECS_PER_DAY + (hour as i64) * 3600 + (minute as i64) * 60;
    let base_utc_secs = base_local_secs - offset_secs as i64;
    let utc_secs = base_utc_secs + second as i64;
    Ok(((utc_secs as i128) * NANOS_PER_SEC + nanos, offset_secs))
}

fn parse_sqlite_datetime_with_tz(s: &str) -> Result<DateTime<FixedOffset>, TimeError> {
    // Handles `"%Y-%m-%d %H:%M:%S%.f%:z"`, e.g. "2026-01-02 03:04:05.123+00:00" or without frac
    DateTime::parse_from_rfc3339(s)
}

#[cfg(unix)]
fn local_offset_for_utc_secs(utc_secs: i64) -> i32 {
    #[allow(irrefutable_let_patterns)]
    let Ok(t) = libc::time_t::try_from(utc_secs) else {
        return 0;
    };
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    let res = unsafe { libc::localtime_r(&t, &mut tm) };
    if res.is_null() {
        return 0;
    }
    tm.tm_gmtoff as i32
}

#[cfg(unix)]
fn local_offset_for_local_secs(local_secs: i64) -> i32 {
    let off1 = local_offset_for_utc_secs(local_secs);
    local_offset_for_utc_secs(local_secs - off1 as i64)
}

#[cfg(windows)]
fn local_offset_for_utc_secs(utc_secs: i64) -> i32 {
    use windows_sys::Win32::Foundation::{FILETIME, SYSTEMTIME};
    use windows_sys::Win32::System::Time::{
        FileTimeToSystemTime, SystemTimeToFileTime, SystemTimeToTzSpecificLocalTime,
    };

    const EPOCH_DIFF_SECS: i64 = 11_644_473_600;
    let Some(win_secs) = utc_secs.checked_add(EPOCH_DIFF_SECS) else {
        return 0;
    };
    if win_secs < 0 {
        return 0;
    }
    let utc_ticks = (win_secs as u64).saturating_mul(10_000_000);
    let utc_ft = FILETIME {
        dwLowDateTime: utc_ticks as u32,
        dwHighDateTime: (utc_ticks >> 32) as u32,
    };
    let mut utc_st: SYSTEMTIME = unsafe { std::mem::zeroed() };
    let mut local_st: SYSTEMTIME = unsafe { std::mem::zeroed() };
    let mut local_ft: FILETIME = unsafe { std::mem::zeroed() };
    unsafe {
        if FileTimeToSystemTime(&utc_ft, &mut utc_st) == 0 {
            return 0;
        }
        if SystemTimeToTzSpecificLocalTime(std::ptr::null(), &utc_st, &mut local_st) == 0 {
            return 0;
        }
        if SystemTimeToFileTime(&local_st, &mut local_ft) == 0 {
            return 0;
        }
    }
    let local_ticks =
        ((local_ft.dwHighDateTime as u64) << 32) | (local_ft.dwLowDateTime as u64);
    ((local_ticks as i64 - utc_ticks as i64) / 10_000_000) as i32
}

#[cfg(windows)]
fn local_offset_for_local_secs(local_secs: i64) -> i32 {
    let off1 = local_offset_for_utc_secs(local_secs);
    local_offset_for_utc_secs(local_secs - off1 as i64)
}

#[cfg(not(any(unix, windows)))]
fn local_offset_for_utc_secs(_utc_secs: i64) -> i32 {
    0
}

#[cfg(not(any(unix, windows)))]
fn local_offset_for_local_secs(_local_secs: i64) -> i32 {
    0
}

fn is_leap_year(year: i64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0)
}

fn days_in_month(year: i64, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap_year(year) {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let m = month as u64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + day as u64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + (doe as i64) - 719_468
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + if m <= 2 { 1 } else { 0 };
    (year, m as u32, d as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc3339_roundtrip_and_tz() {
        let dt = DateTime::parse_from_rfc3339("2026-10-03T15:30:00.250+02:00").unwrap();
        assert_eq!(dt.year(), 2026);
        assert_eq!(dt.month(), 10);
        assert_eq!(dt.day(), 3);
        assert_eq!(dt.hour(), 15);
        assert_eq!(dt.minute(), 30);
        assert_eq!(dt.offset().local_minus_utc(), 7200);
        assert_eq!(dt.with_timezone(&Utc).hour(), 13);
        assert_eq!(
            dt.with_timezone(&Utc)
                .to_rfc3339_opts(SecondsFormat::AutoSi, true),
            "2026-10-03T13:30:00.250Z"
        );

        let ny: Tz = "America/New_York".parse().unwrap();
        let in_ny = dt.with_timezone(&ny);
        assert_eq!(in_ny.hour(), 9);
        assert_eq!(in_ny.day(), 3);
    }

    #[test]
    fn naive_date_and_time_delta() {
        let d = NaiveDate::parse_from_str("2026-02-28", "%Y-%m-%d").unwrap();
        assert_eq!(d.succ_opt().unwrap().to_string(), "2026-03-01");
        let t = NaiveDate::from_ymd_opt(2026, 7, 1)
            .unwrap()
            .and_hms_opt(0, 5, 0)
            .unwrap()
            .and_utc();
        let later = t + TimeDelta::hours(1);
        assert_eq!(later.timestamp() - t.timestamp(), 3600);
    }

    #[test]
    fn rejects_multibyte_utf8_without_panicking() {
        assert!(NaiveDate::parse_from_str("202é-01-01", "%Y-%m-%d").is_err());
        assert!(NaiveDate::parse_from_str("2026-é-01", "%Y-%m-%d").is_err());
        assert!(DateTime::parse_from_rfc3339("2026-01-01T€:00:00Z").is_err());
        assert!(DateTime::parse_from_rfc3339("2026-01-01T00:00:00+€a").is_err());
        assert!(DateTime::parse_from_rfc3339("2026-01-01T00:00:00+é€").is_err());
    }
}
