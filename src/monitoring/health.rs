use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HealthSnapshot {
    pub checked_at: DateTime<Utc>,
    pub db_ok: bool,
    pub network_ok: bool,
    pub mem_used_percent: Option<u64>,
    pub battery_percent: Option<i64>,
    #[serde(default)]
    pub battery_plugged: Option<bool>,
    #[serde(default)]
    pub battery_status: Option<String>,
}

impl Default for HealthSnapshot {
    fn default() -> Self {
        Self {
            checked_at: Utc::now(),
            db_ok: false,
            network_ok: false,
            mem_used_percent: None,
            battery_percent: None,
            battery_plugged: None,
            battery_status: None,
        }
    }
}

impl HealthSnapshot {
    pub fn to_status_line(&self) -> String {
        let mem = self
            .mem_used_percent
            .map(|m| format!("{m}%"))
            .unwrap_or_else(|| "n/a".to_string());
        let bat = self
            .battery_percent
            .map(|b| format!("{b}%"))
            .unwrap_or_else(|| "n/a".to_string());
        format!(
            "db={} · network={} · memory={} · battery={} · checked {}",
            if self.db_ok { "ok" } else { "DOWN" },
            if self.network_ok { "ok" } else { "DOWN" },
            mem,
            bat,
            self.checked_at.format("%Y-%m-%d %H:%M UTC")
        )
    }
}
