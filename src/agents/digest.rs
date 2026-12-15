//! Daily digest + weekly report workers, and Jaccard title clustering
//! (used to fold "3 stories about Rust" into one line).

use crate::agents::{AgentContext, Worker};
use crate::models::event::{Event, Priority};
use crate::storage::repositories::{self, StoredEvent};
use crate::timeutil;
use anyhow::Result;
use async_trait::async_trait;
use std::collections::{HashMap, HashSet};

const STOPWORDS: &[&str] = &["the", "and", "for", "with", "from", "this", "that", "are", "was", "were", "into", "over", "after", "new"];

pub fn title_tokens(title: &str) -> HashSet<String> {
    title
        .to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|t| t.len() > 2 && !STOPWORDS.contains(t))
        .map(|s| s.to_string())
        .collect()
}

pub fn title_similarity(a: &str, b: &str) -> f64 {
    let ta = title_tokens(a);
    let tb = title_tokens(b);
    if ta.is_empty() || tb.is_empty() {
        return 0.0;
    }
    let inter = ta.intersection(&tb).count() as f64;
    let union = ta.union(&tb).count() as f64;
    inter / union
}

/// Greedy clustering: each event joins the first cluster whose representative
/// title is similar enough (>= 0.45 Jaccard), else starts a new cluster.
pub fn cluster_events(events: &[StoredEvent]) -> Vec<(String, Vec<String>)> {
    let mut clusters: Vec<(String, Vec<String>)> = Vec::new();
    for ev in events {
        let mut placed = false;
        for (rep, titles) in clusters.iter_mut() {
            if title_similarity(rep, &ev.title) >= 0.45 {
                titles.push(ev.title.clone());
                placed = true;
                break;
            }
        }
        if !placed {
            clusters.push((ev.title.clone(), vec![ev.title.clone()]));
        }
    }
    clusters
}

fn counts_line(counts: &[(String, i64)]) -> String {
    if counts.is_empty() {
        "no events".to_string()
    } else {
        counts.iter().map(|(s, c)| format!("{s}:{c}")).collect::<Vec<_>>().join(" · ")
    }
}

pub fn build_daily_text(events: &[StoredEvent], counts: &[(String, i64)]) -> String {
    let today = timeutil::local_date_str(&timeutil::local_now(0));
    let _ = today;
    let mut lines = vec![format!("Yesterday's / today's quiet summary — {}", counts_line(counts)), String::new()];
    if events.is_empty() {
        lines.push("No new events in the last 24h. All quiet. 🌙".to_string());
        return lines.join("\n");
    }
    lines.push("Highlights:".to_string());
    for (rep, titles) in cluster_events(events).iter().take(10) {
        if titles.len() > 1 {
            lines.push(format!("• {} (×{} similar stories)", rep, titles.len()));
        } else {
            lines.push(format!("• {rep}"));
        }
    }
    lines.join("\n")
}

pub async fn build_weekly_report(db: &crate::storage::sqlite::DbPool) -> String {
    let mut lines: Vec<String> = vec!["📅 Weekly report (last 7 days)".to_string(), String::new()];
    match repositories::event_counts_since(db, 7).await {
        Ok(counts) => lines.push(format!("Events: {}", counts_line(&counts))),
        Err(_) => lines.push("Events: n/a".to_string()),
    }
    if let Ok(stats) = repositories::ai_usage_stats(db).await {
        lines.push(format!(
            "AI: {} calls · {} in / {} out tokens · last model {}",
            stats.calls,
            stats.input_tokens,
            stats.output_tokens,
            if stats.last_model.is_empty() { "n/a" } else { &stats.last_model }
        ));
    }
    // Sensor diary: power cuts, ISP downtime, noise.
    if let Ok(stats) = repositories::sensor_stats_since(db, 7).await {
        let get = |k: &str| stats.iter().find(|s| s.kind == k);
        let count_of = |k: &str| get(k).map(|s| s.count).unwrap_or(0);
        let sum_down = |k: &str| get(k).map(|st| (st.avg.unwrap_or(0.0) * st.count as f64) as i64).unwrap_or(0);
        lines.push(format!(
            "Power cuts: {} ({} min total) · ISP downs: {} ({} min total)",
            count_of("power_cut"),
            sum_down("power_cut"),
            count_of("isp_down"),
            sum_down("isp_up")
        ));
        if let Some(noise) = get("noise_db") {
            lines.push(format!(
                "Noise: avg {:.1} dB · max {:.1} dB over {} samples",
                noise.avg.unwrap_or(0.0),
                noise.max.unwrap_or(0.0),
                noise.count
            ));
        }
        if let Some(bat) = get("battery_percent") {
            lines.push(format!(
                "Battery samples: avg {:.0}% over {} checks",
                bat.avg.unwrap_or(0.0),
                bat.count
            ));
        }
    }
    if let Ok(n) = repositories::count_lan_devices_new_since(db, 7).await {
        if n > 0 {
            lines.push(format!("New LAN devices this week: {n}"));
        }
    }
    // Money (only if tracker has data).
    if let Ok((deb, cred, cnt)) = repositories::transaction_totals_since(db, 7).await {
        if cnt > 0 {
            lines.push(format!("Money: spent ₹{:.0} · received ₹{:.0} ({cnt} txns)", deb, cred));
        }
    }
    if let Ok(events) = repositories::events_since(db, 7, 30).await {
        if !events.is_empty() {
            lines.push(String::new());
            lines.push("Top topics:".to_string());
            for (rep, titles) in cluster_events(&events).iter().take(8) {
                if titles.len() > 1 {
                    lines.push(format!("• {rep} (×{})", titles.len()));
                } else {
                    lines.push(format!("• {rep}"));
                }
            }
        }
    }
    lines.join("\n")
}

pub struct DigestAgent {
    pub enabled: bool,
    pub interval_seconds: u64,
    pub hour_local: u32,
    pub offset_minutes: i32,
    pub tts_enabled: bool,
    pub home_wifi_ssid: Option<String>,
}

pub struct WeeklyAgent {
    pub enabled: bool,
    pub interval_seconds: u64,
    pub weekday_local: u32, // 0=Sunday
    pub offset_minutes: i32,
}

#[async_trait]
impl Worker for DigestAgent {
    fn name(&self) -> &'static str {
        "digest"
    }
    fn interval_seconds(&self) -> u64 {
        self.interval_seconds
    }
    fn enabled(&self) -> bool {
        self.enabled
    }
    async fn tick(&self, ctx: &AgentContext) -> Result<Vec<Event>> {
        let local = timeutil::local_now(self.offset_minutes);
        if !timeutil::is_local_hour(&local, self.hour_local) {
            return Ok(vec![]);
        }
        let today = timeutil::local_date_str(&local);
        let last = repositories::get_worker_state(&ctx.db, "digest", "last_date")
            .await
            .ok()
            .flatten();
        if last.as_deref() == Some(today.as_str()) {
            return Ok(vec![]);
        }
        let events = repositories::events_since(&ctx.db, 1, 50).await.unwrap_or_default();
        let counts = repositories::event_counts_since(&ctx.db, 1).await.unwrap_or_default();
        let text = build_daily_text(&events, &counts);
        let spoken = if self.tts_enabled {
            let ssid = crate::device::wifi_ssid().await;
            crate::device::is_home_wifi(ssid.as_deref(), self.home_wifi_ssid.as_deref())
        } else {
            false
        };
        if spoken {
            let plain: String = text.chars().filter(|c| !c.is_control()).collect();
            tokio::spawn(async move {
                crate::device::tts_speak(&plain).await;
            });
        }
        let _ = repositories::set_worker_state(&ctx.db, "digest", "last_date", &today).await;
        Ok(vec![Event::new(
            "digest",
            "daily_digest",
            format!("Daily digest · {today}"),
            text,
            Priority::Low,
            format!("digest:daily:{today}"),
        )])
    }
}

#[async_trait]
impl Worker for WeeklyAgent {
    fn name(&self) -> &'static str {
        "weekly"
    }
    fn interval_seconds(&self) -> u64 {
        self.interval_seconds
    }
    fn enabled(&self) -> bool {
        self.enabled
    }
    async fn tick(&self, ctx: &AgentContext) -> Result<Vec<Event>> {
        let local = timeutil::local_now(self.offset_minutes);
        if timeutil::local_weekday_sunday0(&local) != self.weekday_local % 7 {
            return Ok(vec![]);
        }
        if !timeutil::is_local_hour(&local, 9) {
            return Ok(vec![]);
        }
        let today = timeutil::local_date_str(&local);
        let last = repositories::get_worker_state(&ctx.db, "weekly", "last_date")
            .await
            .ok()
            .flatten();
        if last.as_deref() == Some(today.as_str()) {
            return Ok(vec![]);
        }
        let text = build_weekly_report(&ctx.db).await;
        let _ = repositories::set_worker_state(&ctx.db, "weekly", "last_date", &today).await;
        Ok(vec![Event::new(
            "weekly",
            "weekly_report",
            format!("Weekly report · week of {today}"),
            text,
            Priority::Low,
            format!("weekly:report:{today}"),
        )])
    }
}

// Keep HashMap import referenced for future grouping extensions.
#[allow(dead_code)]
fn _unused(_m: &HashMap<String, i64>) {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::repositories::StoredEvent;

    fn ev(title: &str) -> StoredEvent {
        StoredEvent {
            source: "rss".into(),
            event_type: "new_article".into(),
            title: title.into(),
            description: "d".into(),
            priority: "low".into(),
            url: None,
        }
    }

    #[test]
    fn similarity_and_clustering() {
        assert!(title_similarity("Rust 1.85 released today", "Rust 1.85 released now") > 0.4);
        assert!(title_similarity("Cats are great", "Rust compilers explained") < 0.2);
        let events = vec![
            ev("Rust 1.85 released with fixes"),
            ev("Rust 1.85 released today"),
            ev("Go concurrency patterns explained"),
        ];
        let clusters = cluster_events(&events);
        assert_eq!(clusters.len(), 2);
        assert_eq!(clusters[0].1.len(), 2);
        let text = build_daily_text(&events, &[("rss".into(), 3)]);
        assert!(text.contains("×2 similar"));
        assert!(build_daily_text(&[], &[]).contains("All quiet"));
    }

    #[test]
    fn tokens_ignore_stopwords() {
        let t = title_tokens("The Rust Programming Language");
        assert!(!t.contains("the"));
        assert!(t.contains("rust"));
    }
}
