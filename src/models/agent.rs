use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AgentStatus {
    Idle,
    Running,
    Paused,
    Error,
}

impl AgentStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Running => "running",
            Self::Paused => "paused",
            Self::Error => "error",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentInfo {
    pub name: String,
    pub enabled: bool,
    pub interval_seconds: u64,
    pub last_execution: Option<DateTime<Utc>>,
    pub last_status: AgentStatus,
    pub last_error: Option<String>,
}

impl AgentInfo {
    pub fn new(name: impl Into<String>, enabled: bool, interval_seconds: u64) -> Self {
        Self {
            name: name.into(),
            enabled,
            interval_seconds,
            last_execution: None,
            last_status: if enabled { AgentStatus::Idle } else { AgentStatus::Paused },
            last_error: None,
        }
    }
}
