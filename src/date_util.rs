//! Tiny UTC date/time formatting helpers shared by adapters that need a
//! `YYYY-MM-DD` (or full ISO-8601 / compact) string out of a `SystemTime`.
//! We deliberately avoid `chrono` / `time` — only a few small functions
//! are needed, and pulling a calendar crate just for this would be
//! overkill.
//!
//! Shared between the `mumble` and `mumble-stats` binaries via `#[path]`,
//! which means each binary only uses a subset of the helpers — the
//! `dead_code` allow is per-module rather than littering every helper.

#![allow(dead_code)]

use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// `YYYY-MM-DD` for the UTC date containing `ts`.
pub fn ymd(ts: SystemTime) -> String {
    let (y, mo, d, _, _, _) = ymd_hms(ts);
    format!("{y:04}-{mo:02}-{d:02}")
}

/// `YYYYMMDDTHHMMSS` (UTC). Used as a filename-safe timestamp.
pub fn compact_timestamp(ts: SystemTime) -> String {
    let (y, mo, d, h, mi, s) = ymd_hms(ts);
    format!("{y:04}{mo:02}{d:02}T{h:02}{mi:02}{s:02}")
}

/// `YYYY-MM-DDTHH:MM:SSZ` (UTC, ISO-8601, second precision).
pub fn iso8601_utc(ts: SystemTime) -> String {
    let (y, mo, d, h, mi, s) = ymd_hms(ts);
    format!("{y:04}-{mo:02}-{d:02}T{h:02}:{mi:02}:{s:02}Z")
}

/// Convert a `SystemTime` into UTC Y/M/D h/m/s using the standard
/// civil-from-days algorithm (Howard Hinnant).
pub fn ymd_hms(ts: SystemTime) -> (i32, u32, u32, u32, u32, u32) {
    let secs = ts
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let days = secs.div_euclid(86_400);
    let tod = secs.rem_euclid(86_400) as u32;
    let h = tod / 3600;
    let mi = (tod % 3600) / 60;
    let s = tod % 60;

    // Shift so that the era begins on 0000-03-01.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097) as u32;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let mo = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if mo <= 2 { y + 1 } else { y };
    (y as i32, mo, d, h, mi, s)
}

/// Day number since the Unix epoch (1970-01-01 = 0). Negative for
/// pre-epoch dates. Comparable as an integer; useful when iterating
/// over `[since, until]` ranges without dragging in a calendar crate.
pub type DayNum = i64;

/// Days since the Unix epoch for the UTC date containing `ts`.
pub fn day_num(ts: SystemTime) -> DayNum {
    let secs = ts
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    secs.div_euclid(86_400)
}

/// `SystemTime` at the start (00:00:00 UTC) of `day`.
pub fn system_time_for_day(day: DayNum) -> SystemTime {
    if day >= 0 {
        UNIX_EPOCH + Duration::from_secs((day as u64) * 86_400)
    } else {
        // Pre-epoch — shouldn't be reachable in practice, but stay total.
        UNIX_EPOCH
    }
}

/// Parse `YYYY-MM-DD` (UTC) into a day number. Strict: rejects bad
/// shapes, out-of-range months/days, ASCII only.
pub fn parse_ymd(s: &str) -> Option<DayNum> {
    let s = s.trim();
    let bytes = s.as_bytes();
    if bytes.len() != 10 || bytes[4] != b'-' || bytes[7] != b'-' {
        return None;
    }
    let y: i64 = s.get(0..4)?.parse().ok()?;
    let mo: u32 = s.get(5..7)?.parse().ok()?;
    let d: u32 = s.get(8..10)?.parse().ok()?;
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) {
        return None;
    }
    Some(days_from_civil(y, mo, d))
}

/// Howard Hinnant's `days_from_civil` — inverse of `ymd_hms`'s civil
/// algorithm. Returns days since 1970-01-01 (negative for pre-epoch).
fn days_from_civil(y: i64, mo: u32, d: u32) -> i64 {
    let y = if mo <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = (y - era * 400) as i64; // 0..=399
    let m = mo as i64;
    let d = d as i64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1; // 0..=365
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy; // 0..=146096
    era * 146_097 + doe - 719_468
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(secs: u64) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(secs)
    }

    #[test]
    fn ymd_unix_epoch() {
        assert_eq!(ymd(UNIX_EPOCH), "1970-01-01");
    }

    #[test]
    fn ymd_known_date() {
        // 2026-05-17 00:00:00 UTC
        // Seconds from 1970-01-01: 56 years = 56*365 + 14 leap days = 20454 days
        // Then + 31+28+31+30+17 - 1 = 136 days into 2026 → 20454 + 136 = 20590 days
        let secs = 20590u64 * 86_400;
        assert_eq!(ymd(at(secs)), "2026-05-17");
    }

    #[test]
    fn iso8601_utc_format() {
        // 2026-05-17 12:34:56 UTC
        let secs = 20590u64 * 86_400 + 12 * 3600 + 34 * 60 + 56;
        assert_eq!(iso8601_utc(at(secs)), "2026-05-17T12:34:56Z");
    }

    #[test]
    fn compact_timestamp_format() {
        let secs = 20590u64 * 86_400 + 12 * 3600 + 34 * 60 + 56;
        assert_eq!(compact_timestamp(at(secs)), "20260517T123456");
    }

    #[test]
    fn parse_ymd_round_trip() {
        // Epoch.
        assert_eq!(parse_ymd("1970-01-01"), Some(0));
        // 2026-05-17 (the known date used elsewhere in this file).
        let day = parse_ymd("2026-05-17").expect("parsed");
        assert_eq!(day, 20_590);
        assert_eq!(ymd(system_time_for_day(day)), "2026-05-17");
    }

    #[test]
    fn parse_ymd_rejects_garbage() {
        assert!(parse_ymd("not-a-date").is_none());
        assert!(parse_ymd("2026/05/17").is_none());
        assert!(parse_ymd("2026-13-01").is_none());
        assert!(parse_ymd("2026-00-10").is_none());
        assert!(parse_ymd("2026-05-32").is_none());
        assert!(parse_ymd("2026-05-1").is_none());
        // Surrounding whitespace is trimmed.
        assert_eq!(parse_ymd(" 2026-05-17 "), Some(20_590));
    }

    #[test]
    fn day_num_matches_ymd() {
        let secs = 20_590u64 * 86_400 + 12 * 3600;
        assert_eq!(day_num(at(secs)), 20_590);
        // Round-trip back to a YYYY-MM-DD string.
        let day = day_num(at(secs));
        assert_eq!(ymd(system_time_for_day(day)), "2026-05-17");
    }
}
