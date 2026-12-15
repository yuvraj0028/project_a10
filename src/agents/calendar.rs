//! ICS calendar feed watcher: emits upcoming events (next 7 days).
//! The ICS URL is a secret (private feed) — keep it only in .env.

use crate::agents::{AgentContext, Worker};
use crate::models::event::{Event, Priority};
use anyhow::{Context, Result};
use async_trait::async_trait;
use chrono::{DateTime, Utc};

#[derive(Debug, Clone, PartialEq)]
pub struct IcsEvent {
    pub uid: String,
    pub summary: String,
    pub location: Option<String>,
    pub start_unix: i64,
}

fn unfold(content: &str) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    for raw in content.lines() {
        if (raw.starts_with(' ') || raw.starts_with('\t')) && !lines.is_empty() {
            let last = lines.last_mut().unwrap();
            last.push_str(raw.trim());
        } else {
            lines.push(raw.trim_end().to_string());
        }
    }
    lines
}

fn parse_dtstart(value: &str) -> Option<i64> {
    let v = value.trim();
    // DATE: 20261220
    if v.len() == 8 && v.chars().all(|c| c.is_ascii_digit()) {
        let dt = chrono::NaiveDate::parse_from_str(v, "%Y%m%d").ok()?;
        return Some(dt.and_hms_opt(9, 0, 0)?.and_utc().timestamp());
    }
    // DATE-TIME UTC: 20261220T090000Z ; floating: 20261220T090000 (treated UTC)
    let cleaned = v.trim_end_matches('Z');
    chrono::NaiveDateTime::parse_from_str(cleaned, "%Y%m%dT%H%M%S")
        .ok()
        .map(|n| n.and_utc().timestamp())
        .or_else(|| {
            chrono::NaiveDateTime::parse_from_str(cleaned, "%Y%m%dT%H%M")
                .ok()
                .map(|n| n.and_utc().timestamp())
        })
}

pub fn parse_ics(content: &str) -> Vec<IcsEvent> {
    let mut out = Vec::new();
    let mut cur: Option<(String, String, Option<String>, Option<i64>)> = None; // uid, summary, location, start
    for line in unfold(content) {
        if line == "BEGIN:VEVENT" {
            cur = Some((String::new(), String::new(), None, None));
            continue;
        }
        if line == "END:VEVENT" {
            if let Some((uid, summary, location, start)) = cur.take() {
                if let Some(start_unix) = start {
                    if !summary.is_empty() {
                        out.push(IcsEvent {
                            uid: if uid.is_empty() { format!("{summary}:{start_unix}") } else { uid },
                            summary,
                            location,
                            start_unix,
                        });
                    }
                }
            }
            continue;
        }
        let Some((uid, summary, location, start)) = cur.as_mut() else { continue };
        // Split name[;params]:value
        let Some((name_part, value)) = line.split_once(':') else { continue };
        let name = name_part.split(';').next().unwrap_or("");
        match name {
            "UID" => *uid = value.trim().to_string(),
            "SUMMARY" => *summary = value.trim().to_string(),
            "LOCATION" => *location = Some(value.trim().to_string()),
            "DTSTART" => *start = parse_dtstart(value),
            _ => {}
        }
    }
    out
}

pub struct CalendarAgent {
    pub enabled: bool,
    pub interval_seconds: u64,
    pub ics_url: Option<String>,
}

#[async_trait]
impl Worker for CalendarAgent {
    fn name(&self) -> &'static str {
        "calendar"
    }
    fn interval_seconds(&self) -> u64 {
        self.interval_seconds
    }
    fn enabled(&self) -> bool {
        self.enabled
    }
    async fn tick(&self, ctx: &AgentContext) -> Result<Vec<Event>> {
        let Some(url) = &self.ics_url else {
            tracing::debug!("calendar: CALENDAR_ICS_URL not set");
            return Ok(vec![]);
        };
        let resp = ctx.http.get(url).send().await.context("ics fetch failed")?;
        if !resp.status().is_success() {
            anyhow::bail!("ics fetch status={}", resp.status());
        }
        // Cap at 1 MiB.
        let mut resp = resp;
        let mut bytes: Vec<u8> = Vec::new();
        while let Some(chunk) = resp.chunk().await.context("ics body read failed")? {
            if bytes.len() + chunk.len() > 1024 * 1024 {
                anyhow::bail!("ics feed exceeded 1 MiB cap");
            }
            bytes.extend_from_slice(&chunk);
        }
        let content = String::from_utf8_lossy(&bytes).to_string();
        let now = Utc::now().timestamp();
        let mut events = Vec::new();
        for ev in parse_ics(&content) {
            // Upcoming window: started within last hour through next 7 days.
            if ev.start_unix < now - 3600 || ev.start_unix > now + 7 * 86400 {
                continue;
            }
            let when = DateTime::from_timestamp(ev.start_unix, 0)
                .map(|d| d.format("%a %Y-%m-%d %H:%M UTC").to_string())
                .unwrap_or_default();
            let within_24h = ev.start_unix - now <= 86400;
            let mut desc = format!("Starts {when}.");
            if let Some(loc) = &ev.location {
                if !loc.is_empty() {
                    desc.push_str(&format!(" Location: {loc}"));
                }
            }
            events.push(Event::new(
                "calendar",
                "upcoming_event",
                ev.summary.clone(),
                desc,
                if within_24h { Priority::Medium } else { Priority::Low },
                format!("calendar:{}:{}", ev.uid, ev.start_unix),
            ));
        }
        events.sort_by_key(|e| e.title.clone());
        Ok(events)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ics_events() {
        let ics = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:abc-1\r\nDTSTART:20261220T090000Z\r\nSUMMARY:Submit assignment\r\nLOCATION:Portal\r\nEND:VEVENT\r\nBEGIN:VEVENT\r\nUID:no-start\r\nSUMMARY:Skipped\r\nEND:VEVENT\r\nBEGIN:VEVENT\r\nUID:fold-1\r\nDTSTART;VALUE=DATE:20261221\r\nSUMMARY:A very long title that \r\n continues here\r\nEND:VEVENT\r\nEND:VCALENDAR";
        let events = parse_ics(ics);
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].summary, "Submit assignment");
        assert_eq!(events[0].location.as_deref(), Some("Portal"));
        assert_eq!(events[0].start_unix, parse_dtstart("20261220T090000Z").unwrap());
        assert_eq!(
            DateTime::from_timestamp(events[0].start_unix, 0).unwrap().format("%Y-%m-%d %H:%M").to_string(),
            "2026-12-20 09:00"
        );
        assert!(events[1].summary.contains("continues here"));
    }
}
