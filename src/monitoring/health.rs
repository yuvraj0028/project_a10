use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HealthSnapshot {
    pub checked_at: DateTime<Utc>,
    pub db_ok: bool,
    pub network_ok: bool,
    pub mem_used_percent: Option<u64>,
    pub battery_percent: Option<i64>,
}

impl Default for HealthSnapshot {
    fn default() -> Self {
        Self {
            checked_at: Utc::now(),
            db_ok: false,
            network_ok: false,
            mem_used_percent: None,
            battery_percent: None,
        }
    }
}

impl HealthSnapshot {
    pub fn healthy(&self) -> bool {
        self.db_ok
            && self.network_ok
            && self.mem_used_percent.map(|m| m < 85).unwrap_or(true)
            && self.battery_percent.map(|b| b >= 20).unwrap_or(true)
    }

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
            "Health: db={} network={} memory={} battery={} at {}",
            if self.db_ok { "ok" } else { "DOWN" },
            if self.network_ok { "ok" } else { "DOWN" },
            mem,
            bat,
            self.checked_at.to_rfc3339()
        )
    }
}
