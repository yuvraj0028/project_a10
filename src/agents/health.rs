use crate::agents::{AgentContext, Worker};
use crate::models::event::{Event, Priority};
use anyhow::Result;
use async_trait::async_trait;

pub struct HealthAgent {
    pub enabled: bool,
    pub interval_seconds: u64,
}

#[async_trait]
impl Worker for HealthAgent {
    fn name(&self) -> &'static str {
        "health"
    }

    fn interval_seconds(&self) -> u64 {
        self.interval_seconds
    }

    fn enabled(&self) -> bool {
        self.enabled
    }

    async fn tick(&self, ctx: &AgentContext) -> Result<Vec<Event>> {
        // TODO(M5): collect memory/battery/temp/connectivity signals and emit
        // events only on unhealthy transitions/threshold breaches.
        tracing::debug!(node = %ctx.node_name, "health tick (placeholder)");
        let _ = Priority::Low;
        Ok(vec![])
    }
}
