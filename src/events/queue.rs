use crate::models::event::Event;
use tokio::sync::mpsc;

/// Small bounded queue to avoid unbounded memory growth on constrained devices.
pub type EventSender = mpsc::Sender<Event>;
pub type EventReceiver = mpsc::Receiver<Event>;

pub fn event_queue(capacity: usize) -> (EventSender, EventReceiver) {
    mpsc::channel(capacity)
}
