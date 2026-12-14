#[derive(Debug, Clone, Default)]
pub struct RuntimeMetrics {
    pub events_received: u64,
    pub events_processed: u64,
    pub notifications_sent: u64,
    pub ai_calls: u64,
}
