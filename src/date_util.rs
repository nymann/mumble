//! Tiny UTC date/time formatting helpers shared by adapters that need a
//! `YYYY-MM-DD` (or full ISO-8601 / compact) string out of a `SystemTime`.
//! We deliberately avoid `chrono` / `time` — only a few small functions
//! are needed, and pulling a calendar crate just for this would be
//! overkill.

use std::time::{SystemTime, UNIX_EPOCH};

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

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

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
}
