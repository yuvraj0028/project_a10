//! Reminder bot: `/remind` parsing (also used by voice notes) + due worker.

use crate::agents::{AgentContext, Worker};
use crate::models::event::{Event, Priority};
use crate::storage::repositories;
use crate::timeutil;
use anyhow::Result;
use async_trait::async_trait;
use chrono::{DateTime, Duration, NaiveDate, NaiveTime, Utc};

pub struct ReminderWorker {
    pub enabled: bool,
    pub interval_seconds: u64,
}

#[async_trait]
impl Worker for ReminderWorker {
    fn name(&self) -> &'static str {
        "reminders"
    }
    fn interval_seconds(&self) -> u64 {
        self.interval_seconds
    }
    fn enabled(&self) -> bool {
        self.enabled
    }
    async fn tick(&self, ctx: &AgentContext) -> Result<Vec<Event>> {
        let now_str = timeutil::fmt_utc_ts(&Utc::now());
        let due = repositories::due_reminders(&ctx.db, &now_str, 20).await?;
        let mut events = Vec::new();
        for r in &due {
            events.push(Event::new(
                "reminders",
                "reminder_due",
                r.text.clone(),
                format!("Reminder #{}: {}", r.id, r.text),
                Priority::High,
                format!("reminder:{}", r.id),
            ));
            let _ = repositories::set_reminder_status(&ctx.db, r.id, "done").await;
        }
        Ok(events)
    }
}

/// Parse the argument text after `/remind` (or a voice transcript like
/// "remind me tomorrow 9am to submit the form").
/// Returns (reminder text, due UTC). `offset_minutes` is the local UTC offset.
pub fn parse_remind_args(raw: &str, now_utc: DateTime<Utc>, offset_minutes: i32) -> Result<(String, DateTime<Utc>), String> {
    let mut text = raw.trim().to_string();
    // Strip voice-style prefixes.
    let lower_prefix = text.to_lowercase();
    for prefix in ["remind me", "reminder", "remind"] {
        if let Some(rest) = lower_prefix.strip_prefix(prefix) {
            text = rest.trim().trim_start_matches("to ").trim().to_string();
            break;
        }
    }
    if text.is_empty() {
        return Err("Usage: /remind 30m <text> · /remind tomorrow 9am <text> · /remind 2026-12-20 09:00 <text>".into());
    }

    let lower = text.to_lowercase();
    let local_now = now_utc.with_timezone(&timeutil::local_offset(offset_minutes));

    // "in 30 minutes ..." / "in 2 hours ..."
    if let Some(rest) = lower.strip_prefix("in ") {
        let mut it = rest.splitn(3, ' ');
        if let (Some(num), Some(unit)) = (it.next(), it.next()) {
            if let Ok(n) = num.parse::<i64>() {
                let mins = match unit {
                    u if u.starts_with("min") => n,
                    u if u.starts_with("hour") => n * 60,
                    u if u.starts_with("sec") => return finish(split_remainder(&text, 3), now_utc + Duration::seconds(n)),
                    u if u.starts_with("day") => n * 1440,
                    _ => -1,
                };
                if mins >= 0 {
                    return finish(split_remainder(&text, 3), now_utc + Duration::minutes(mins));
                }
            }
        }
    }

    // Relative shorthand at start: 30m / 2h / 45s / 30min <text>
    // Leading digits immediately followed by a unit suffix.
    {
        let lower_text = text.to_lowercase();
        let digit_len = lower_text.chars().take_while(|c| c.is_ascii_digit()).count();
        if digit_len > 0 && digit_len < lower_text.len() {
            let after_digits = &lower_text[digit_len..];
            for (suffix, unit_secs) in [("min", 60i64), ("m", 60), ("h", 3600), ("s", 1)] {
                if let Some(rest) = after_digits.strip_prefix(suffix) {
                    // Unit must end the token (space or end), not run into a word.
                    let unit_ends_token = rest.is_empty() || rest.starts_with(char::is_whitespace);
                    if unit_ends_token {
                        if let Ok(n) = text[..digit_len].parse::<i64>() {
                            if (1..=10_000).contains(&n) {
                                let after = rest.trim().to_string();
                                if !after.is_empty() {
                                    return finish(after, now_utc + Duration::seconds(n * unit_secs));
                                }
                            }
                        }
                    }
                    break;
                }
            }
        }
    }

    // "tomorrow [at] 9am ..." / "today 18:30 ..."
    for (kw, day_delta) in [("tomorrow", 1i64), ("today", 0)] {
        if lower.starts_with(kw) {
            let rest = text[kw.len()..].trim().trim_start_matches("at ").trim();
            let (time_part, remainder) = split_first_token(rest);
            if let Some(t) = parse_clock(&time_part) {
                let date = local_now.date_naive() + Duration::days(day_delta);
                let local_dt = date.and_time(t).and_local_timezone(timeutil::local_offset(offset_minutes));
                if let chrono::LocalResult::Single(dt) = local_dt {
                    return finish(
                        if remainder.is_empty() { "Reminder".into() } else { remainder.trim_start_matches("to ").to_string() },
                        dt.with_timezone(&Utc),
                    );
                }
            }
            return Err("Couldn't parse that time — try /remind tomorrow 9am <text>".into());
        }
    }

    // Explicit date: YYYY-MM-DD HH:MM <text>
    let trimmed = text.trim();
    if trimmed.len() >= 10 {
        if let Ok(date) = NaiveDate::parse_from_str(&trimmed[..10], "%Y-%m-%d") {
            let rest = trimmed[10..].trim();
            let (time_part, remainder) = split_first_token(rest);
            let t = parse_clock(&time_part).unwrap_or(NaiveTime::from_hms_opt(9, 0, 0).unwrap());
            let local_dt = date.and_time(t).and_local_timezone(timeutil::local_offset(offset_minutes));
            if let chrono::LocalResult::Single(dt) = local_dt {
                return finish(remainder, dt.with_timezone(&Utc));
            }
        }
    }

    Err("I didn't understand that time. Examples: /remind 30m call bank · /remind tomorrow 9am submit form".into())
}

fn finish(text: String, due: DateTime<Utc>) -> Result<(String, DateTime<Utc>), String> {
    let text = text.trim().trim_start_matches("to ").trim().to_string();
    if text.is_empty() {
        return Err("Reminder text is empty. Example: /remind 30m call the bank".into());
    }
    Ok((text, due))
}

fn split_remainder(text: &str, skip_tokens: usize) -> String {
    text.split_whitespace().skip(skip_tokens).collect::<Vec<_>>().join(" ")
}

fn split_first_token(s: &str) -> (String, String) {
    let s = s.trim();
    match s.find(char::is_whitespace) {
        Some(i) => (s[..i].to_string(), s[i..].trim().to_string()),
        None => (s.to_string(), String::new()),
    }
}

/// Parse "9am", "9:30am", "09:00", "18:30" into a NaiveTime.
pub fn parse_clock(s: &str) -> Option<NaiveTime> {
    let binding = s.trim().to_lowercase();
    let t: &str = binding.trim_end_matches('.');
    let (meridiem, core) = if let Some(c) = t.strip_suffix("am") {
        (Some(0), c)
    } else if let Some(c) = t.strip_suffix("pm") {
        (Some(12), c)
    } else {
        (None, t)
    };
    let (h_str, m_str) = match core.split_once(':') {
        Some((h, m)) => (h, m),
        None => (core, "0"),
    };
    let mut h: u32 = h_str.trim().parse().ok()?;
    let m: u32 = m_str.trim().parse().ok()?;
    if let Some(off) = meridiem {
        if h == 12 {
            h = 0;
        }
        h += off;
    }
    if h > 23 || m > 59 {
        return None;
    }
    NaiveTime::from_hms_opt(h, m, 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn now() -> DateTime<Utc> {
        // 2026-12-15T04:00Z = 09:30 IST
        chrono::DateTime::parse_from_rfc3339("2026-12-15T04:00:00+00:00").unwrap().with_timezone(&Utc)
    }

    #[test]
    fn relative_shorthand() {
        let (text, due) = parse_remind_args("30m call the bank", now(), 330).unwrap();
        assert_eq!(text, "call the bank");
        assert_eq!(due, now() + Duration::minutes(30));
        let (text2, due2) = parse_remind_args("2h submit assignment", now(), 330).unwrap();
        assert_eq!(text2, "submit assignment");
        assert_eq!(due2, now() + Duration::hours(2));
    }

    #[test]
    fn tomorrow_and_today_clock() {
        let (text, due) = parse_remind_args("tomorrow 9am submit the form", now(), 330).unwrap();
        assert_eq!(text, "submit the form");
        // Tomorrow 09:00 IST = tomorrow 03:30 UTC
        assert_eq!(due.format("%Y-%m-%d %H:%M").to_string(), "2026-12-16 03:30");
        let (_, due2) = parse_remind_args("today 18:30 gym", now(), 330).unwrap();
        assert_eq!(due2.format("%Y-%m-%d %H:%M").to_string(), "2026-12-15 13:00");
    }

    #[test]
    fn voice_style_and_explicit_date() {
        let (text, due) = parse_remind_args("remind me tomorrow at 9am to submit the form", now(), 330).unwrap();
        assert_eq!(text, "submit the form");
        assert_eq!(due.format("%Y-%m-%d %H:%M").to_string(), "2026-12-16 03:30");
        let (text2, due2) = parse_remind_args("2026-12-20 09:00 dentist", now(), 330).unwrap();
        assert_eq!(text2, "dentist");
        assert_eq!(due2.format("%Y-%m-%d %H:%M").to_string(), "2026-12-20 03:30");
        let (_, due3) = parse_remind_args("in 45 minutes stretch", now(), 330).unwrap();
        assert_eq!(due3, now() + Duration::minutes(45));
    }

    #[test]
    fn rejects_garbage_and_empty() {
        assert!(parse_remind_args("", now(), 330).is_err());
        assert!(parse_remind_args("whenever stuff", now(), 330).is_err());
        assert_eq!(parse_clock("9am"), NaiveTime::from_hms_opt(9, 0, 0));
        assert_eq!(parse_clock("12pm"), NaiveTime::from_hms_opt(12, 0, 0));
        assert_eq!(parse_clock("12:30am"), NaiveTime::from_hms_opt(0, 30, 0));
        assert_eq!(parse_clock("18:30"), NaiveTime::from_hms_opt(18, 30, 0));
        assert_eq!(parse_clock("25:00"), None);
    }
}
