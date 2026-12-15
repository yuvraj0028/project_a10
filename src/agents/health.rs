use crate::agents::{AgentContext, Worker};
use crate::models::event::{Event, Priority};
use crate::monitoring::health::HealthSnapshot;
use crate::storage::repositories;
use anyhow::Result;
use async_trait::async_trait;
use chrono::Utc;
use std::collections::HashMap;
use std::time::Duration;

const MEM_ALERT_PERCENT: u64 = 85;
const BATTERY_LOW_PERCENT: i64 = 20;
const REALERT_AFTER_SECS: i64 = 6 * 60 * 60;

pub struct HealthAgent {
    pub enabled: bool,
    pub interval_seconds: u64,
}

#[async_trait]
impl Worker for HealthAgent {
    fn name(&self) -> &'static str {
        "health"
    }

    fn interval_seconds(&self) -> u64 {
        self.interval_seconds
    }

    fn enabled(&self) -> bool {
        self.enabled
    }

    async fn tick(&self, ctx: &AgentContext) -> Result<Vec<Event>> {
        let snapshot = collect(ctx).await;

        // Persist snapshot for /status.
        if let Ok(json) = serde_json::to_string(&snapshot) {
            let _ = repositories::set_worker_state(&ctx.db, "health", "snapshot", &json).await;
        }
        tracing::info!(
            node = %ctx.node_name,
            db_ok = snapshot.db_ok,
            network_ok = snapshot.network_ok,
            mem_used_percent = ?snapshot.mem_used_percent,
            battery_percent = ?snapshot.battery_percent,
            "health snapshot"
        );

        // Load previous alert states: key -> "active:<unix>" | "clear"
        let mut prev: HashMap<String, String> = HashMap::new();
        for key in ["db", "network", "memory", "battery"] {
            if let Ok(Some(v)) = repositories::get_worker_state(&ctx.db, "health", &format!("alert:{key}")).await {
                prev.insert(key.to_string(), v);
            }
        }

        let now = Utc::now().timestamp();
        let (events, new_state) = evaluate(&snapshot, &prev, now);

        for (key, value) in &new_state {
            let _ =
                repositories::set_worker_state(&ctx.db, "health", &format!("alert:{key}"), value).await;
        }

        Ok(events)
    }
}

async fn collect(ctx: &AgentContext) -> HealthSnapshot {
    let db_ok = tokio::time::timeout(
        Duration::from_secs(3),
        sqlx::query("SELECT 1").execute(&ctx.db),
    )
    .await
    .map(|r| r.is_ok())
    .unwrap_or(false);

    let network_ok = tokio::time::timeout(
        Duration::from_secs(5),
        ctx.http
            .get("https://api.telegram.org/")
            .timeout(Duration::from_secs(5))
            .send(),
    )
    .await
    .map(|r| {
        // Any HTTP response (even 404) proves DNS+connectivity works.
        r.map(|resp| resp.status().is_success() || resp.status().is_client_error() || resp.status().is_server_error())
            .unwrap_or(false)
    })
    .unwrap_or(false);

    let mem_used_percent = read_mem_used_percent().await;
    let bat = crate::device::battery_info().await;

    HealthSnapshot {
        checked_at: Utc::now(),
        db_ok,
        network_ok,
        mem_used_percent,
        battery_percent: bat.percentage,
        battery_plugged: bat.plugged,
        battery_status: bat.status,
    }
}

/// Returns (events, new alert states). Emits on transitions into bad state,
/// re-alerts if still bad after REALERT_AFTER_SECS, and a Low "recovered"
/// event on transition back to ok.
fn evaluate(
    snap: &HealthSnapshot,
    prev: &HashMap<String, String>,
    now_unix: i64,
) -> (Vec<Event>, HashMap<String, String>) {
    let conditions: Vec<(&str, bool, &str, Priority, String, String)> = vec![
        (
            "db",
            !snap.db_ok,
            "db_unreachable",
            Priority::Critical,
            "Health: database unreachable".to_string(),
            "Health recovered: database reachable again".to_string(),
        ),
        (
            "network",
            !snap.network_ok,
            "network_unreachable",
            Priority::High,
            "Health: network unreachable (api.telegram.org probe failed)".to_string(),
            "Health recovered: network reachable again".to_string(),
        ),
        (
            "memory",
            snap.mem_used_percent.map(|m| m >= MEM_ALERT_PERCENT).unwrap_or(false),
            "high_memory",
            Priority::Medium,
            format!(
                "Health: memory usage {}% (threshold {}%)",
                snap.mem_used_percent.unwrap_or_default(),
                MEM_ALERT_PERCENT
            ),
            "Health recovered: memory usage back to normal".to_string(),
        ),
        (
            "battery",
            snap.battery_percent.map(|b| b < BATTERY_LOW_PERCENT).unwrap_or(false),
            "low_battery",
            Priority::Medium,
            format!(
                "Health: battery {}% (threshold {}%)",
                snap.battery_percent.unwrap_or_default(),
                BATTERY_LOW_PERCENT
            ),
            "Health recovered: battery back above threshold".to_string(),
        ),
    ];

    let mut events = Vec::new();
    let mut new_state: HashMap<String, String> = HashMap::new();

    for (key, is_bad, event_type, priority, bad_msg, ok_msg) in conditions {
        let prev_val = prev.get(key).map(|s| s.as_str()).unwrap_or("clear");
        let (prev_active, prev_since) = parse_alert_state(prev_val);

        let should_alert = if is_bad {
            !prev_active || now_unix - prev_since >= REALERT_AFTER_SECS
        } else {
            false
        };
        let recovered = !is_bad && prev_active;

        if should_alert {
            events.push(Event::new(
                "health",
                event_type,
                bad_msg.clone(),
                bad_msg,
                priority.clone(),
                format!("health:{key}:{event_type}:{now_unix}"),
            ));
            new_state.insert(key.to_string(), format!("active:{now_unix}"));
        } else if recovered {
            events.push(Event::new(
                "health",
                format!("{event_type}_recovered"),
                ok_msg.clone(),
                ok_msg,
                Priority::Low,
                format!("health:{key}:{event_type}_recovered:{now_unix}"),
            ));
            new_state.insert(key.to_string(), "clear".to_string());
        } else if is_bad && prev_active {
            // Still bad, alert recently sent: keep original timestamp.
            new_state.insert(key.to_string(), format!("active:{prev_since}"));
        } else {
            new_state.insert(key.to_string(), "clear".to_string());
        }
    }

    (events, new_state)
}

fn parse_alert_state(v: &str) -> (bool, i64) {
    if let Some(rest) = v.strip_prefix("active:") {
        (true, rest.parse::<i64>().unwrap_or(0))
    } else {
        (false, 0)
    }
}

async fn read_mem_used_percent() -> Option<u64> {
    let content = tokio::fs::read_to_string("/proc/meminfo").await.ok()?;
    parse_meminfo_used_percent(&content)
}

pub fn parse_meminfo_used_percent(content: &str) -> Option<u64> {
    let (mut total, mut available) = (0u64, 0u64);
    for line in content.lines() {
        if let Some(rest) = line.strip_prefix("MemTotal:") {
            total = rest.split_whitespace().next()?.parse().ok()?;
        } else if let Some(rest) = line.strip_prefix("MemAvailable:") {
            available = rest.split_whitespace().next()?.parse().ok()?;
        }
    }
    if total == 0 {
        return None;
    }
    Some(((total - available) * 100) / total)
}

async fn read_battery_percent() -> Option<i64> {
    // Preferred on Termux: Termux:API app provides termux-battery-status.
    if let Ok(output) = tokio::time::timeout(
        Duration::from_secs(3),
        tokio::process::Command::new("termux-battery-status")
            .kill_on_drop(true)
            .output(),
    )
    .await
    {
        if let Ok(out) = output {
            if out.status.success() {
                let text = String::from_utf8_lossy(&out.stdout);
                if let Some(p) = parse_battery_json(&text) {
                    return Some(p);
                }
            }
        }
    }
    // Fallback: sysfs (may be permission-denied on some devices).
    let raw = tokio::fs::read_to_string("/sys/class/power_supply/battery/capacity")
        .await
        .ok()?;
    raw.trim().parse::<i64>().ok()
}

pub fn parse_battery_json(text: &str) -> Option<i64> {
    let v: serde_json::Value = serde_json::from_str(text).ok()?;
    v.get("percentage")?.as_i64().or_else(|| v.get("percentage")?.as_f64().map(|f| f as i64))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_meminfo() {
        let s = "MemTotal:        2048000 kB\nMemFree:          512000 kB\nMemAvailable:    1024000 kB\n";
        assert_eq!(parse_meminfo_used_percent(s), Some(50));
        assert_eq!(parse_meminfo_used_percent("MemTotal: 0 kB"), None);
    }

    #[test]
    fn parses_battery() {
        assert_eq!(parse_battery_json(r#"{"percentage": 42, "plugged": true}"#), Some(42));
        assert_eq!(parse_battery_json("nope"), None);
    }

    #[test]
    fn alerts_on_transition_and_recovers() {
        let snap = HealthSnapshot {
            checked_at: Utc::now(),
            db_ok: false,
            network_ok: true,
            mem_used_percent: Some(50),
            battery_percent: Some(80),
            ..Default::default()
        };
        let mut prev = HashMap::new();
        prev.insert("db".to_string(), "clear".to_string());
        let (events, state) = evaluate(&snap, &prev, 1000);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].event_type, "db_unreachable");
        assert_eq!(state.get("db").map(|s| s.as_str()), Some("active:1000"));

        // Still bad shortly after: no re-alert.
        let (events2, _) = evaluate(&snap, &state, 1100);
        assert!(events2.is_empty());

        // Recovered.
        let ok_snap = HealthSnapshot { db_ok: true, ..snap.clone() };
        let (events3, state3) = evaluate(&ok_snap, &state, 1200);
        assert_eq!(events3.len(), 1);
        assert_eq!(events3[0].event_type, "db_unreachable_recovered");
        assert_eq!(state3.get("db").map(|s| s.as_str()), Some("clear"));
    }

    #[test]
    fn low_battery_alerts() {
        let snap = HealthSnapshot {
            checked_at: Utc::now(),
            db_ok: true,
            network_ok: true,
            mem_used_percent: Some(10),
            battery_percent: Some(15),
            ..Default::default()
        };
        let (events, _) = evaluate(&snap, &HashMap::new(), 5000);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].event_type, "low_battery");
    }
}
