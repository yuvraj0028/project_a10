use crate::agents::{AgentContext, Worker};
use crate::models::event::Event;
use anyhow::Result;
use async_trait::async_trait;

pub struct JobsAgent {
    pub enabled: bool,
    pub interval_seconds: u64,
}

#[async_trait]
impl Worker for JobsAgent {
    fn name(&self) -> &'static str {
        "jobs"
    }

    fn interval_seconds(&self) -> u64 {
        self.interval_seconds
    }

    fn enabled(&self) -> bool {
        self.enabled
    }

    async fn tick(&self, _ctx: &AgentContext) -> Result<Vec<Event>> {
        // TODO(M7): monitor permitted job feeds/APIs only.
        Ok(vec![])
    }
}
