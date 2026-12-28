//! Embedded IANA timezone database & POSIX TZ rule evaluator replacing `chrono-tz`.

use std::fmt;
use std::str::FromStr;

#[path = "tz_data.rs"]
mod tz_data;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ParseTzError;

impl fmt::Display for ParseTzError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("unknown IANA timezone")
    }
}

impl std::error::Error for ParseTzError {}

/// An IANA timezone handle backed by embedded TZif transitions + POSIX future rules.
#[derive(Clone, Copy, Eq, PartialEq, Hash)]
pub struct Tz {
    blob_idx: u16,
    name: &'static str,
}

pub const UTC: Tz = Tz {
    blob_idx: find_utc_blob(),
    name: "UTC",
};

const fn find_utc_blob() -> u16 {
    let zones = tz_data::ZONES;
    let mut i = 0;
    while i < zones.len() {
        let b = zones[i].0.as_bytes();
        if b.len() == 3 && b[0] == b'U' && b[1] == b'T' && b[2] == b'C' {
            return zones[i].1;
        }
        i += 1;
    }
    0
}

impl fmt::Debug for Tz {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name)
    }
}

impl fmt::Display for Tz {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name)
    }
}

impl FromStr for Tz {
    type Err = ParseTzError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let idx = tz_data::ZONES
            .binary_search_by(|&(name, _)| name.cmp(s))
            .map_err(|_| ParseTzError)?;
        let (name, blob_idx) = tz_data::ZONES[idx];
        Ok(Self { blob_idx, name })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct OffsetInfo {
    pub utc_offset_secs: i32,
    pub is_dst: bool,
}

impl Tz {
    pub const fn name(&self) -> &'static str {
        self.name
    }

    /// Returns the UTC offset (in seconds east of UTC) and DST flag at `unix_secs`.
    pub fn offset_at(&self, unix_secs: i64) -> OffsetInfo {
        let blob = &tz_data::BLOBS[self.blob_idx as usize];
        let start = blob.trans_start as usize;
        let end = start + blob.trans_len as usize;
        let trans = &tz_data::TRANSITIONS[start..end];

        if trans.is_empty() {
            if !blob.posix.is_empty() {
                if let Some(info) = eval_posix_tz(blob.posix, unix_secs) {
                    return info;
                }
            }
            return OffsetInfo {
                utc_offset_secs: blob.init_offset,
                is_dst: false,
            };
        }

        if unix_secs < trans[0].0 {
            return OffsetInfo {
                utc_offset_secs: blob.init_offset,
                is_dst: false,
            };
        }

        let last = trans[trans.len() - 1];
        if unix_secs >= last.0 && !blob.posix.is_empty() {
            if let Some(info) = eval_posix_tz(blob.posix, unix_secs) {
                return info;
            }
        }

        // Binary search for greatest transition <= unix_secs
        let pos = trans.partition_point(|&(ts, _, _)| ts <= unix_secs);
        let (_, off, is_dst) = trans[pos - 1];
        OffsetInfo {
            utc_offset_secs: off,
            is_dst,
        }
    }

    /// Convert a UTC `unix_secs` timestamp to local civil `(year, month, day)`.
    pub fn local_date(&self, unix_secs: i64) -> (i32, u8, u8) {
        let off = self.offset_at(unix_secs).utc_offset_secs as i64;
        civil_from_days(unix_secs.saturating_add(off).div_euclid(86_400))
    }

    /// Convert a UTC `unix_secs` timestamp to local civil `(year, month, day, hour, minute, second, offset_secs)`.
    pub fn local_datetime(&self, unix_secs: i64) -> (i32, u8, u8, u8, u8, u8, i32) {
        let off = self.offset_at(unix_secs).utc_offset_secs;
        let local_secs = unix_secs.saturating_add(off as i64);
        let days = local_secs.div_euclid(86_400);
        let sod = local_secs.rem_euclid(86_400) as u32;
        let (y, m, d) = civil_from_days(days);
        let hour = (sod / 3600) as u8;
        let min = ((sod % 3600) / 60) as u8;
        let sec = (sod % 60) as u8;
        (y, m, d, hour, min, sec, off)
    }
}

fn eval_posix_tz(spec: &str, unix_secs: i64) -> Option<OffsetInfo> {
    let mut rest = spec;
    let _std_name = take_tz_name(&mut rest)?;
    let std_west = take_tz_offset(&mut rest)?;
    let std_east = -std_west;

    if rest.is_empty() {
        return Some(OffsetInfo {
            utc_offset_secs: std_east,
            is_dst: false,
        });
    }

    let _dst_name = take_tz_name(&mut rest)?;
    let dst_east = if rest.starts_with(',') {
        std_east + 3600
    } else {
        -take_tz_offset(&mut rest)?
    };

    if !rest.starts_with(',') {
        return Some(OffsetInfo {
            utc_offset_secs: std_east,
            is_dst: false,
        });
    }
    rest = &rest[1..];
    let (start_rule, after_start) = rest.split_once(',')?;
    let local_ref = unix_secs.checked_add(std_east as i64)?;
    let (year, _, _) = civil_from_days(local_ref.div_euclid(86_400));

    let t_start_local = eval_posix_rule(start_rule, year)?;
    let t_end_local = eval_posix_rule(after_start, year)?;

    let t_start_utc = t_start_local.checked_sub(std_east as i64)?;
    let t_end_utc = t_end_local.checked_sub(dst_east as i64)?;

    let in_dst = if t_start_utc < t_end_utc {
        unix_secs >= t_start_utc && unix_secs < t_end_utc
    } else {
        // Southern hemisphere: DST wraps across Dec 31
        unix_secs >= t_start_utc || unix_secs < t_end_utc
    };

    Some(OffsetInfo {
        utc_offset_secs: if in_dst { dst_east } else { std_east },
        is_dst: in_dst,
    })
}

fn take_tz_name<'a>(s: &mut &'a str) -> Option<&'a str> {
    if s.starts_with('<') {
        let end = s.find('>')?;
        let name = &s[1..end];
        *s = &s[end + 1..];
        Some(name)
    } else {
        let end = s
            .find(|c: char| !c.is_ascii_alphabetic())
            .unwrap_or(s.len());
        if end == 0 {
            return None;
        }
        let name = &s[..end];
        *s = &s[end..];
        Some(name)
    }
}

fn take_tz_offset(s: &mut &str) -> Option<i32> {
    let mut sign = 1i32;
    if let Some(rest) = s.strip_prefix('+') {
        *s = rest;
    } else if let Some(rest) = s.strip_prefix('-') {
        sign = -1;
        *s = rest;
    }
    let end = s
        .find(|c: char| !c.is_ascii_digit() && c != ':')
        .unwrap_or(s.len());
    let tok = &s[..end];
    *s = &s[end..];
    let mut parts = tok.split(':');
    let h: i32 = parts.next()?.parse().ok()?;
    let m: i32 = parts.next().map(|v| v.parse()).transpose().ok()?.unwrap_or(0);
    let sec: i32 = parts.next().map(|v| v.parse()).transpose().ok()?.unwrap_or(0);
    let total = h
        .checked_mul(3600)?
        .checked_add(m.checked_mul(60)?)?
        .checked_add(sec)?;
    sign.checked_mul(total)
}

fn eval_posix_rule(rule: &str, year: i32) -> Option<i64> {
    let (date_part, time_part) = match rule.split_once('/') {
        Some((d, t)) => (d, Some(t)),
        None => (rule, None),
    };
    let time_secs = if let Some(mut t) = time_part {
        take_tz_offset(&mut t)? as i64
    } else {
        2 * 3600
    };

    let day_num = if let Some(rest) = date_part.strip_prefix('M') {
        let mut parts = rest.split('.');
        let month: u8 = parts.next()?.parse().ok()?;
        let week: u8 = parts.next()?.parse().ok()?;
        let dow: u8 = parts.next()?.parse().ok()?; // 0 = Sun..6 = Sat
        let dim = days_in_month(year, month);
        let first_dow = weekday_from_days(days_from_civil(year, month, 1));
        let mut day = 1 + ((dow as i32 - first_dow as i32).rem_euclid(7)) + ((week as i32 - 1) * 7);
        if week == 5 {
            while day > dim as i32 {
                day -= 7;
            }
        }
        days_from_civil(year, month, day as u8)
    } else if let Some(rest) = date_part.strip_prefix('J') {
        let n: i64 = rest.parse().ok()?; // 1..365 skipping Feb 29
        let jan1 = days_from_civil(year, 1, 1);
        let adj = if is_leap_year(year) && n >= 60 { 1 } else { 0 };
        jan1.checked_add(n)?.checked_sub(1)?.checked_add(adj)?
    } else {
        let n: i64 = date_part.parse().ok()?; // 0..365 counting Feb 29
        days_from_civil(year, 1, 1).checked_add(n)?
    };

    day_num.checked_mul(86_400)?.checked_add(time_secs)
}

fn is_leap_year(y: i32) -> bool {
    (y % 4 == 0 && y % 100 != 0) || (y % 400 == 0)
}

fn days_in_month(y: i32, m: u8) -> u8 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => if is_leap_year(y) { 29 } else { 28 },
        _ => 30,
    }
}

fn weekday_from_days(days: i64) -> u8 {
    // 1970-01-01 was Thursday (4)
    (days + 4).rem_euclid(7) as u8
}

fn days_from_civil(y: i32, m: u8, d: u8) -> i64 {
    let y = y as i64 - if m <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let m = m as i64;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_days(z: i64) -> (i32, u8, u8) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    let y = y + if m <= 2 { 1 } else { 0 };
    (y as i32, m as u8, d as u8)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_utc_new_york_and_lord_howe_dst_transitions() {
        assert_eq!("UTC".parse::<Tz>().unwrap(), UTC);
        let ny: Tz = "America/New_York".parse().unwrap();
        // 2026-01-01T04:59:59Z -> 2025-12-31 in New York (EST -05:00)
        assert_eq!(ny.local_date(1_767_243_599), (2025, 12, 31));
        // 2026-01-01T05:00:00Z -> 2026-01-01 in New York
        assert_eq!(ny.local_date(1_767_243_600), (2026, 1, 1));
        // 2026-07-01T00:00:00Z -> EDT -04:00 (2026-06-30 20:00)
        assert_eq!(ny.offset_at(1_782_864_000).utc_offset_secs, -4 * 3600);

        let lh: Tz = "Australia/Lord_Howe".parse().unwrap();
        // Standard +10:30 (winter July), DST +11:00 (summer Jan)
        assert_eq!(lh.offset_at(1_782_864_000).utc_offset_secs, 10 * 3600 + 1800);
        assert_eq!(lh.offset_at(1_767_243_600).utc_offset_secs, 11 * 3600);

        // Far-future POSIX evaluation (year 2099)
        let ts_2099_jul = days_from_civil(2099, 7, 15) * 86_400;
        assert_eq!(ny.offset_at(ts_2099_jul).utc_offset_secs, -4 * 3600);
        assert!("Invalid/Zone_Name".parse::<Tz>().is_err());

        // Extreme timestamp bounds must never panic with signed overflow
        let _ = ny.offset_at(i64::MAX);
        let _ = ny.offset_at(i64::MIN);
        let _ = ny.local_datetime(i64::MAX);
        let _ = ny.local_datetime(i64::MIN);
        assert!(eval_posix_tz("BAD9999999", 0).is_none());
    }
}
