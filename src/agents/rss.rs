use crate::agents::{AgentContext, Worker};
use crate::models::event::Event;
use anyhow::Result;
use async_trait::async_trait;

pub struct RssAgent {
    pub enabled: bool,
    pub interval_seconds: u64,
    pub feeds: Vec<String>,
}

#[async_trait]
impl Worker for RssAgent {
    fn name(&self) -> &'static str {
        "rss"
    }

    fn interval_seconds(&self) -> u64 {
        self.interval_seconds
    }

    fn enabled(&self) -> bool {
        self.enabled
    }

    async fn tick(&self, _ctx: &AgentContext) -> Result<Vec<Event>> {
        // TODO(M4): fetch feeds, detect new items, emit deduped events.
        let _ = &self.feeds;
        Ok(vec![])
    }
}
