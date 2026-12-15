//! External uptime checks: configured URLs, transition alerts only.

use crate::agents::{AgentContext, Worker};
use crate::models::event::{Event, Priority};
use crate::storage::repositories;
use anyhow::Result;
use async_trait::async_trait;
use chrono::Utc;
use std::time::Duration;

pub struct UptimeAgent {
    pub enabled: bool,
    pub interval_seconds: u64,
    pub targets: Vec<String>, // raw "name=url" entries
}

pub fn parse_targets(entries: &[String]) -> Vec<(String, String)> {
    entries
        .iter()
        .filter_map(|e| {
            let (name, url) = e.split_once('=')?;
            let (name, url) = (name.trim().to_string(), url.trim().to_string());
            if name.is_empty() || !(url.starts_with("http://") || url.starts_with("https://")) {
                None
            } else {
                Some((name, url))
            }
        })
        .collect()
}

#[async_trait]
impl Worker for UptimeAgent {
    fn name(&self) -> &'static str {
        "uptime"
    }
    fn interval_seconds(&self) -> u64 {
        self.interval_seconds
    }
    fn enabled(&self) -> bool {
        self.enabled
    }
    async fn tick(&self, ctx: &AgentContext) -> Result<Vec<Event>> {
        let targets = parse_targets(&self.targets);
        if targets.is_empty() {
            return Ok(vec![]);
        }
        let now = Utc::now().timestamp();
        let mut events = Vec::new();
        for (name, url) in &targets {
            let reachable = tokio::time::timeout(
                Duration::from_secs(10),
                ctx.http.get(url).send(),
            )
            .await
            .map(|r| {
                r.map(|resp| {
                    resp.status().is_success()
                        || resp.status().is_client_error()
                        || resp.status().is_server_error()
                })
                .unwrap_or(false)
            })
            .unwrap_or(false);
            let key = format!("target:{name}");
            let prev = repositories::get_worker_state(&ctx.db, "uptime", &key)
                .await
                .ok()
                .flatten()
                .map(|v| v == "up");
            match (prev, reachable) {
                (Some(true), false) => events.push(Event::with_url(
                    "uptime",
                    "target_down",
                    format!("{name} is down"),
                    format!("{name} ({url}) stopped responding."),
                    Priority::High,
                    format!("uptime:{name}:down:{now}"),
                    Some(url.clone()),
                )),
                (Some(false), true) => events.push(Event::with_url(
                    "uptime",
                    "target_up",
                    format!("{name} is back up"),
                    format!("{name} ({url}) is responding again."),
                    Priority::Low,
                    format!("uptime:{name}:up:{now}"),
                    Some(url.clone()),
                )),
                _ => {}
            }
            let _ = repositories::set_worker_state(&ctx.db, "uptime", &key, if reachable { "up" } else { "down" }).await;
        }
        Ok(events)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_targets() {
        let t = parse_targets(&[
            "blog=https://example.com".into(),
            "api = https://api.example.com/health".into(),
            "bad".into(),
            "ftp=ftp://x".into(),
        ]);
        assert_eq!(t.len(), 2);
        assert_eq!(t[0].0, "blog");
        assert_eq!(t[1].1, "https://api.example.com/health");
    }
}
