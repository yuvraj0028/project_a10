pub mod calendar;
pub mod certs;
pub mod digest;
pub mod github;
pub mod health;
pub mod inbox;
pub mod jobs;
pub mod location;
pub mod noise;
pub mod plant;
pub mod registries;
pub mod reminders;
pub mod rss;
pub mod sentinel;
pub mod sky;
pub mod sms;
pub mod uptime;
pub mod weather;
pub mod webwatch;

use crate::models::event::Event;
use crate::storage::sqlite::DbPool;
use anyhow::Result;
use async_trait::async_trait;

#[derive(Debug, Clone)]
pub struct AgentContext {
    pub node_name: String,
    pub db: DbPool,
    pub http: reqwest::Client,
    /// Local UTC offset (minutes) for daily/weekly scheduling.
    pub local_utc_offset_minutes: i32,
    /// Explicit home coordinates from config (fallback: location worker state).
    pub home_coords: Option<(f64, f64)>,
}

/// A worker is an independent monitoring/automation unit.
/// Implementations should be small, stateless where possible, and persist
/// cursors/checkpoints in storage (not memory) so restarts are safe.
#[async_trait]
pub trait Worker: Send + Sync {
    fn name(&self) -> &'static str;
    fn interval_seconds(&self) -> u64;
    fn enabled(&self) -> bool;

    /// Execute one polling/processing tick. Returns zero or more events.
    async fn tick(&self, ctx: &AgentContext) -> Result<Vec<Event>>;
}
