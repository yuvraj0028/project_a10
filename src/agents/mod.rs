pub mod github;
pub mod health;
pub mod jobs;
pub mod rss;

use crate::models::event::Event;
use crate::storage::sqlite::DbPool;
use anyhow::Result;
use async_trait::async_trait;

#[derive(Debug, Clone)]
pub struct AgentContext {
    pub node_name: String,
    pub db: DbPool,
    pub http: reqwest::Client,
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
