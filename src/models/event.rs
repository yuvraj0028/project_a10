use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Priority {
    Low,
    Medium,
    High,
    Critical,
}

impl Priority {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::Critical => "critical",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Event {
    pub source: String,
    pub event_type: String,
    pub title: String,
    pub description: String,
    pub priority: Priority,
    pub content_hash: String,
    pub created_at: DateTime<Utc>,
}

impl Event {
    pub fn new(
        source: impl Into<String>,
        event_type: impl Into<String>,
        title: impl Into<String>,
        description: impl Into<String>,
        priority: Priority,
        content_hash: impl Into<String>,
    ) -> Self {
        Self {
            source: source.into(),
            event_type: event_type.into(),
            title: title.into(),
            description: description.into(),
            priority,
            content_hash: content_hash.into(),
            created_at: Utc::now(),
        }
    }
}
