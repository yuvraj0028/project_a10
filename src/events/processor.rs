use crate::models::event::Event;
use crate::storage::repositories::{self, NewEvent};
use crate::storage::sqlite::DbPool;
use anyhow::Result;

/// Process an event:
/// 1. validate (basic)
/// 2. dedupe + persist (content_hash unique)
/// 3. enqueue notification (Telegram channel) for new events
///
/// AI analysis is intentionally not wired yet (M4). Rule-based priority is
/// expected to be set by the worker; we keep this conservative.
pub async fn process_event(pool: &DbPool, event: Event) -> Result<()> {
    if event.title.trim().is_empty() {
        anyhow::bail!("invalid event: empty title");
    }

    let new_event = NewEvent::from(&event);
    let Some(event_id) = repositories::insert_event_if_new(pool, &new_event).await? else {
        tracing::debug!(
            source = %event.source,
            event_type = %event.event_type,
            hash = %event.content_hash,
            "duplicate event ignored"
        );
        return Ok(());
    };

    tracing::info!(
        id = event_id,
        source = %event.source,
        event_type = %event.event_type,
        priority = %event.priority.as_str(),
        title = %event.title,
        "event stored"
    );

    // Default channel for MVP; M3 will consume pending notifications.
    repositories::enqueue_notification(pool, event_id, "telegram").await?;
    repositories::mark_event_processed(pool, event_id).await?;
    Ok(())
}
