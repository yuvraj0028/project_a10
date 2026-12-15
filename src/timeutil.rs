//! Local-time helpers for daily/weekly/plant scheduling.
//! The phone's timezone is expressed as a fixed UTC offset in minutes
//! (config `LOCAL_UTC_OFFSET_MINUTES`, default 330 = IST) to avoid pulling
//! a tz database onto a 2 GB device.

use chrono::{DateTime, FixedOffset, Utc};

pub fn local_offset(minutes: i32) -> FixedOffset {
    let clamped = minutes.clamp(-12 * 60, 14 * 60);
    FixedOffset::east_opt(clamped * 60).unwrap_or_else(|| FixedOffset::east_opt(0).unwrap())
}

pub fn local_now(offset_minutes: i32) -> DateTime<FixedOffset> {
    Utc::now().with_timezone(&local_offset(offset_minutes))
}

/// Weekday as 0=Sunday..6=Saturday (matches config WEEKLY_WEEKDAY_LOCAL).
pub fn local_weekday_sunday0(dt: &DateTime<FixedOffset>) -> u32 {
    dt.format("%w").to_string().parse().unwrap_or(0)
}

/// YYYY-MM-DD in local time.
pub fn local_date_str(dt: &DateTime<FixedOffset>) -> String {
    dt.format("%Y-%m-%d").to_string()
}

/// True when local time is exactly the configured hour (minute ignored by
/// callers that also guard with a last-sent date in worker_state).
pub fn is_local_hour(dt: &DateTime<FixedOffset>, hour: u32) -> bool {
    dt.format("%H").to_string().parse::<u32>().unwrap_or(99) == hour % 24
}

/// Format a UTC instant for reminders table comparisons (%Y-%m-%dT%H:%M:%SZ).
pub fn fmt_utc_ts(dt: &DateTime<Utc>) -> String {
    dt.format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

pub fn parse_utc_ts(s: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(s)
        .map(|d| d.with_timezone(&Utc))
        .ok()
        .or_else(|| {
            chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%SZ")
                .ok()
                .map(|n| n.and_utc())
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offset_and_weekday() {
        let ist = local_offset(330);
        assert_eq!(ist.local_minus_utc(), 330 * 60);
        // 2026-12-15 is a Tuesday; in IST same day.
        let dt = chrono::DateTime::parse_from_rfc3339("2026-12-15T04:00:00+00:00").unwrap();
        let local = dt.with_timezone(&ist);
        assert_eq!(local.format("%H").to_string(), "09");
        assert_eq!(local_weekday_sunday0(&local), 2); // Tuesday
        assert!(is_local_hour(&local, 9));
        assert!(!is_local_hour(&local, 8));
        assert_eq!(local_date_str(&local), "2026-12-15");
    }

    #[test]
    fn ts_roundtrip() {
        let dt = Utc::now();
        let s = fmt_utc_ts(&dt);
        let back = parse_utc_ts(&s).unwrap();
        assert_eq!(back.timestamp(), dt.timestamp());
    }
}
