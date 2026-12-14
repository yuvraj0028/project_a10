use crate::agents::{AgentContext, Worker};
use crate::models::event::Event;
use anyhow::Result;
use async_trait::async_trait;

pub struct GitHubAgent {
    pub enabled: bool,
    pub interval_seconds: u64,
    pub repos: Vec<String>,
}

#[async_trait]
impl Worker for GitHubAgent {
    fn name(&self) -> &'static str {
        "github"
    }

    fn interval_seconds(&self) -> u64 {
        self.interval_seconds
    }

    fn enabled(&self) -> bool {
        self.enabled
    }

    async fn tick(&self, _ctx: &AgentContext) -> Result<Vec<Event>> {
        // TODO(M5): fetch releases/issues/PRs via GitHub API using last-seen cursor.
        let _ = &self.repos;
        Ok(vec![])
    }
}
