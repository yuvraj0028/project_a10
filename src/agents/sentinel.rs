//! Home Sentinel: power-outage monitor, ISP-outage diary, unknown-LAN-device
//! alerts, battery-health coach, and an optional smoke-alarm listener.
//! Only a plugged-in phone on the home LAN can witness these signals.

use crate::agents::{AgentContext, Worker};
use crate::models::event::{Event, Priority};
use crate::storage::repositories;
use anyhow::Result;
use async_trait::async_trait;
use chrono::Utc;
use std::time::Duration;

pub struct SentinelAgent {
    pub enabled: bool,
    pub interval_seconds: u64,
    pub router_ip: Option<String>,
    pub smoke_enabled: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum PowerTransition {
    Cut,
    Restored,
    None,
}

pub fn classify_power(prev: Option<bool>, cur: Option<bool>) -> PowerTransition {
    match (prev, cur) {
        (Some(true), Some(false)) => PowerTransition::Cut,
        (Some(false), Some(true)) => PowerTransition::Restored,
        _ => PowerTransition::None,
    }
}

/// Very rough backup estimate: ~8h from a full charge under light load.
pub fn estimate_backup_hours(percent: i64) -> i64 {
    ((percent.max(0) as f64) * 8.0 / 100.0).round() as i64
}

pub fn power_cut_event(percent: Option<i64>, outage_started_unix: i64, now_unix: i64) -> Event {
    let pct = percent.unwrap_or(-1);
    let est = if pct >= 0 { estimate_backup_hours(pct) } else { 0 };
    let title = if pct >= 0 {
        format!("Power cut — battery {pct}% (~{est}h backup est.)")
    } else {
        "Power cut — battery level unknown".to_string()
    };
    let _ = (outage_started_unix, now_unix);
    Event::new(
        "sentinel",
        "power_cut",
        title.clone(),
        title,
        Priority::High,
        format!("sentinel:power_cut:{now_unix}:{pct}"),
    )
}

pub fn power_restored_event(down_minutes: i64, percent: Option<i64>) -> Event {
    let pct = percent.map(|p| format!(" · battery {p}%")).unwrap_or_default();
    let title = format!("Power restored — outage lasted {down_minutes} min{pct}");
    let now = Utc::now().timestamp();
    Event::new(
        "sentinel",
        "power_restored",
        title.clone(),
        title,
        Priority::Low,
        format!("sentinel:power_restored:{now}"),
    )
}

/// Battery coach: nag when left plugged at 100% for >48h, at most weekly.
pub fn should_coach(full_since: Option<i64>, last_coach: Option<i64>, now: i64) -> bool {
    let Some(since) = full_since else { return false };
    if now - since < 48 * 3600 {
        return false;
    }
    match last_coach {
        Some(t) => now - t >= 7 * 86400,
        None => true,
    }
}

async fn get_state(ctx: &AgentContext, key: &str) -> Option<String> {
    repositories::get_worker_state(&ctx.db, "sentinel", key).await.ok().flatten()
}

async fn set_state(ctx: &AgentContext, key: &str, value: &str) {
    let _ = repositories::set_worker_state(&ctx.db, "sentinel", key, value).await;
}

fn parse_i64(s: Option<String>) -> Option<i64> {
    s.and_then(|v| v.parse().ok())
}

#[async_trait]
impl Worker for SentinelAgent {
    fn name(&self) -> &'static str {
        "sentinel"
    }
    fn interval_seconds(&self) -> u64 {
        self.interval_seconds
    }
    fn enabled(&self) -> bool {
        self.enabled
    }

    async fn tick(&self, ctx: &AgentContext) -> Result<Vec<Event>> {
        let mut events: Vec<Event> = Vec::new();
        let now = Utc::now().timestamp();

        // --- Power state + battery coach + black-box samples ---
        let bat = crate::device::battery_info().await;
        if let Some(pct) = bat.percentage {
            let _ = repositories::insert_sensor_sample(
                &ctx.db,
                "battery_percent",
                Some(pct as f64),
                bat.status.as_deref(),
            )
            .await;
        }
        let prev_plugged = get_state(ctx, "plugged").await.map(|v| v == "1");
        let plugged_since = parse_i64(get_state(ctx, "plugged_since").await);
        match classify_power(prev_plugged, bat.plugged) {
            PowerTransition::Cut => {
                events.push(power_cut_event(bat.percentage, now, now));
                let _ = repositories::insert_sensor_sample(
                    &ctx.db,
                    "power_cut",
                    bat.percentage.map(|p| p as f64),
                    None,
                )
                .await;
                set_state(ctx, "unplugged_since", &now.to_string()).await;
            }
            PowerTransition::Restored => {
                let since = parse_i64(get_state(ctx, "unplugged_since").await).unwrap_or(now);
                let down_min = ((now - since) / 60).max(0);
                events.push(power_restored_event(down_min, bat.percentage));
                let _ = repositories::insert_sensor_sample(
                    &ctx.db,
                    "power_restored",
                    Some(down_min as f64),
                    None,
                )
                .await;
            }
            PowerTransition::None => {}
        }
        if let Some(plugged) = bat.plugged {
            let prev_val = if plugged { "1" } else { "0" };
            if prev_plugged != Some(plugged) {
                set_state(ctx, "plugged", prev_val).await;
                set_state(ctx, "plugged_since", &now.to_string()).await;
            }
        }
        // Battery-health coach.
        let full_since = if bat.percentage.map(|p| p >= 100).unwrap_or(false) && bat.plugged.unwrap_or(false) {
            match parse_i64(get_state(ctx, "full_since").await) {
                Some(t) => Some(t),
                None => {
                    set_state(ctx, "full_since", &now.to_string()).await;
                    Some(now)
                }
            }
        } else {
            if get_state(ctx, "full_since").await.is_some() {
                set_state(ctx, "full_since", "").await;
            }
            None
        };
        let last_coach = parse_i64(get_state(ctx, "battery_coach_at").await);
        if let Some(since) = full_since {
            if should_coach(Some(since), last_coach, now) {
                let days = ((now - since) / 86400).max(1);
                let title = format!("Battery has been at 100% plugged for ~{days}d — consider unplugging to slow wear");
                events.push(Event::new(
                    "sentinel",
                    "battery_coach",
                    title.clone(),
                    title,
                    Priority::Low,
                    format!("sentinel:battery_coach:{now}"),
                ));
                set_state(ctx, "battery_coach_at", &now.to_string()).await;
            }
        }
        let _ = plugged_since;

        // --- ISP / router reachability diary ---
        let gateway = match &self.router_ip {
            Some(ip) => Some(ip.clone()),
            None => crate::device::default_gateway().await,
        };
        if let Some(gw) = &gateway {
            let reachable = tokio::time::timeout(
                Duration::from_secs(2),
                tokio::net::TcpStream::connect((gw.as_str(), 80u16)),
            )
            .await
            .map(|r| r.is_ok())
            .unwrap_or(false);
            let prev_up = get_state(ctx, "isp_up").await.map(|v| v == "1");
            match (prev_up, reachable) {
                (Some(true), false) => {
                    events.push(Event::new(
                        "sentinel",
                        "isp_down",
                        format!("Internet/router {gw} unreachable"),
                        format!("Router {gw} stopped responding (ISP outage diary started)"),
                        Priority::High,
                        format!("sentinel:isp_down:{now}"),
                    ));
                    let _ = repositories::insert_sensor_sample(&ctx.db, "isp_down", None, Some(gw)).await;
                    set_state(ctx, "isp_down_since", &now.to_string()).await;
                }
                (Some(false), true) => {
                    let since = parse_i64(get_state(ctx, "isp_down_since").await).unwrap_or(now);
                    let down_min = ((now - since) / 60).max(0);
                    events.push(Event::new(
                        "sentinel",
                        "isp_up",
                        format!("Internet back — was down {down_min} min"),
                        format!("Router {gw} reachable again after {down_min} min"),
                        Priority::Low,
                        format!("sentinel:isp_up:{now}"),
                    ));
                    let _ = repositories::insert_sensor_sample(
                        &ctx.db,
                        "isp_up",
                        Some(down_min as f64),
                        Some(gw),
                    )
                    .await;
                }
                _ => {}
            }
            set_state(ctx, "isp_up", if reachable { "1" } else { "0" }).await;
        }

        // --- Unknown devices on LAN ---
        let seeded = get_state(ctx, "lan_seeded").await.as_deref() == Some("1");
        for entry in crate::device::arp_entries().await {
            match repositories::upsert_lan_device(&ctx.db, &entry.ip, &entry.mac).await {
                Ok(is_new) if is_new && seeded => {
                    events.push(Event::new(
                        "sentinel",
                        "new_lan_device",
                        format!("New device on LAN: {} ({})", entry.ip, entry.mac),
                        format!(
                            "Unknown device appeared on your Wi-Fi: IP {} · MAC {}. If this isn't you, check your router.",
                            entry.ip, entry.mac
                        ),
                        Priority::Medium,
                        format!("sentinel:lan_new:{}:{}", entry.mac, now),
                    ));
                }
                Ok(_) => {}
                Err(e) => tracing::warn!(error = %e, "lan device upsert failed"),
            }
        }
        if !seeded {
            set_state(ctx, "lan_seeded", "1").await;
        }

        // --- Smoke/CO alarm listener (opt-in, duty-cycled, nothing retained) ---
        if self.smoke_enabled {
            let last_smoke = parse_i64(get_state(ctx, "smoke_alert_at").await).unwrap_or(0);
            if now - last_smoke >= 600 {
                let work = std::path::PathBuf::from("data/recordings/smoke-sample.m4a");
                if let Some(samples) = crate::device::sample_microphone(2, &work).await {
                    if crate::device::looks_like_smoke_alarm(&samples, 8000.0) {
                        events.push(Event::new(
                            "sentinel",
                            "smoke_alarm",
                            "🚨 Smoke/CO alarm tone detected by the phone microphone",
                            "The ~3.1 kHz alarm pattern was detected locally. Check your home immediately. (No audio was stored.)",
                            Priority::Critical,
                            format!("sentinel:smoke_alarm:{now}"),
                        ));
                        set_state(ctx, "smoke_alert_at", &now.to_string()).await;
                    }
                }
            }
        }

        Ok(events)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn power_transitions() {
        assert_eq!(classify_power(Some(true), Some(false)), PowerTransition::Cut);
        assert_eq!(classify_power(Some(false), Some(true)), PowerTransition::Restored);
        assert_eq!(classify_power(Some(true), Some(true)), PowerTransition::None);
        assert_eq!(classify_power(None, Some(true)), PowerTransition::None);
        assert_eq!(estimate_backup_hours(100), 8);
        assert_eq!(estimate_backup_hours(84), 7);
        assert!(power_cut_event(Some(84), 0, 1000).title.contains("84%"));
    }

    #[test]
    fn coach_gating() {
        let now = 10_000_000;
        assert!(!should_coach(None, None, now));
        assert!(!should_coach(Some(now - 3600), None, now)); // <48h
        assert!(should_coach(Some(now - 49 * 3600), None, now));
        assert!(!should_coach(Some(now - 49 * 3600), Some(now - 3600), now)); // weekly cap
        assert!(should_coach(Some(now - 49 * 3600), Some(now - 8 * 86400), now));
    }
}
