use crate::models::agent::{AgentInfo, AgentStatus};
use crate::models::event::Event;
use crate::storage::sqlite::DbPool;
use anyhow::{Context, Result};
use sqlx::Row;

#[derive(Debug, Clone)]
pub struct NewEvent {
    pub source: String,
    pub event_type: String,
    pub title: String,
    pub description: String,
    pub priority: String,
    pub content_hash: String,
    pub url: Option<String>,
}

impl From<&Event> for NewEvent {
    fn from(e: &Event) -> Self {
        Self {
            source: e.source.clone(),
            event_type: e.event_type.clone(),
            title: e.title.clone(),
            description: e.description.clone(),
            priority: e.priority.as_str().to_string(),
            content_hash: e.content_hash.clone(),
            url: e.url.clone(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct StoredEvent {
    pub id: i64,
    pub source: String,
    pub event_type: String,
    pub title: String,
    pub description: String,
    pub priority: String,
    pub url: Option<String>,
}

/// Inserts event if new (by content_hash). Returns event id when inserted, None when duplicate.
pub async fn insert_event_if_new(pool: &DbPool, event: &NewEvent) -> Result<Option<i64>> {
    let res = sqlx::query(
        r#"
        INSERT INTO events (source, event_type, title, description, priority, content_hash, url)
        VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
        ON CONFLICT(content_hash) DO NOTHING
        "#,
    )
    .bind(&event.source)
    .bind(&event.event_type)
    .bind(&event.title)
    .bind(&event.description)
    .bind(&event.priority)
    .bind(&event.content_hash)
    .bind(&event.url)
    .execute(pool)
    .await
    .context("failed to insert event")?;

    if res.rows_affected() == 0 {
        return Ok(None);
    }
    Ok(Some(res.last_insert_rowid()))
}

pub async fn mark_event_processed(pool: &DbPool, event_id: i64) -> Result<()> {
    sqlx::query("UPDATE events SET processed_at = COALESCE(processed_at, strftime('%Y-%m-%dT%H:%M:%fZ','now')) WHERE id = ?1")
        .bind(event_id)
        .execute(pool)
        .await
        .context("failed to mark event processed")?;
    Ok(())
}

pub async fn enqueue_notification(pool: &DbPool, event_id: i64, channel: &str) -> Result<()> {
    sqlx::query(
        r#"
        INSERT INTO notifications (event_id, channel, status)
        VALUES (?1, ?2, 'pending')
        ON CONFLICT(event_id, channel) DO NOTHING
        "#,
    )
    .bind(event_id)
    .bind(channel)
    .execute(pool)
    .await
    .context("failed to enqueue notification")?;
    Ok(())
}

pub async fn list_pending_notifications(pool: &DbPool, limit: i64) -> Result<Vec<(i64, StoredEvent)>> {
    let rows = sqlx::query(
        r#"
        SELECT n.id as notif_id,
               e.id as event_id, e.source, e.event_type, e.title, e.description, e.priority, e.url
        FROM notifications n
        JOIN events e ON e.id = n.event_id
        WHERE n.status = 'pending'
        ORDER BY n.created_at ASC
        LIMIT ?1
        "#,
    )
    .bind(limit)
    .fetch_all(pool)
    .await
    .context("failed to list pending notifications")?;

    let mut out = Vec::new();
    for row in rows {
        let notif_id: i64 = row.get("notif_id");
        let event = StoredEvent {
            id: row.get("event_id"),
            source: row.get("source"),
            event_type: row.get("event_type"),
            title: row.get("title"),
            description: row.get("description"),
            priority: row.get("priority"),
            url: row.get("url"),
        };
        out.push((notif_id, event));
    }
    Ok(out)
}

pub async fn mark_notification_sent(pool: &DbPool, notif_id: i64) -> Result<()> {
    sqlx::query(
        "UPDATE notifications SET status='sent', sent_at=strftime('%Y-%m-%dT%H:%M:%fZ','now'), last_error=NULL WHERE id=?1",
    )
    .bind(notif_id)
    .execute(pool)
    .await
    .context("failed to mark notification sent")?;
    Ok(())
}

pub async fn mark_notification_failed(pool: &DbPool, notif_id: i64, error: &str) -> Result<()> {
    sqlx::query(
        "UPDATE notifications SET status='pending', attempt_count=attempt_count+1, last_error=?2 WHERE id=?1",
    )
    .bind(notif_id)
    .bind(error)
    .execute(pool)
    .await
    .context("failed to mark notification failed")?;
    Ok(())
}

pub async fn record_execution_log(
    pool: &DbPool,
    agent_name: &str,
    status: &str,
    duration_ms: i64,
    events_count: i64,
    error_message: Option<&str>,
) -> Result<()> {
    sqlx::query(
        r#"
        INSERT INTO execution_logs (agent_name, status, duration_ms, events_count, error_message)
        VALUES (?1, ?2, ?3, ?4, ?5)
        "#,
    )
    .bind(agent_name)
    .bind(status)
    .bind(duration_ms)
    .bind(events_count)
    .bind(error_message)
    .execute(pool)
    .await
    .context("failed to record execution log")?;
    Ok(())
}

pub async fn upsert_agent_state(pool: &DbPool, info: &AgentInfo) -> Result<()> {
    let status = match info.last_status {
        AgentStatus::Idle => "idle",
        AgentStatus::Running => "running",
        AgentStatus::Paused => "paused",
        AgentStatus::Error => "error",
    };
    let last_execution = info.last_execution.map(|dt| dt.to_rfc3339());
    sqlx::query(
        r#"
        INSERT INTO agents (name, enabled, interval_seconds, last_execution, last_status, last_error, updated_at)
        VALUES (?1, ?2, ?3, ?4, ?5, ?6, strftime('%Y-%m-%dT%H:%M:%fZ','now'))
        ON CONFLICT(name) DO UPDATE SET
            enabled=excluded.enabled,
            interval_seconds=excluded.interval_seconds,
            last_execution=excluded.last_execution,
            last_status=excluded.last_status,
            last_error=excluded.last_error,
            updated_at=strftime('%Y-%m-%dT%H:%M:%fZ','now')
        "#,
    )
    .bind(&info.name)
    .bind(info.enabled)
    .bind(info.interval_seconds as i64)
    .bind(last_execution)
    .bind(status)
    .bind(&info.last_error)
    .execute(pool)
    .await
    .context("failed to upsert agent state")?;
    Ok(())
}

pub async fn reset_stale_running_agents(pool: &DbPool) -> Result<u64> {
    let res = sqlx::query(
        "UPDATE agents SET last_status='error', last_error='interrupted by restart', updated_at=strftime('%Y-%m-%dT%H:%M:%fZ','now') WHERE last_status='running'",
    )
    .execute(pool)
    .await
    .context("failed to reset stale running agents")?;
    Ok(res.rows_affected())
}

pub async fn get_worker_state(pool: &DbPool, worker_name: &str, key: &str) -> Result<Option<String>> {
    let row = sqlx::query("SELECT value FROM worker_state WHERE worker_name=?1 AND key=?2")
        .bind(worker_name)
        .bind(key)
        .fetch_optional(pool)
        .await
        .context("failed to read worker_state")?;
    Ok(row.map(|r| r.get::<String, _>("value")))
}

pub async fn set_worker_state(pool: &DbPool, worker_name: &str, key: &str, value: &str) -> Result<()> {
    sqlx::query(
        r#"
        INSERT INTO worker_state(worker_name, key, value, updated_at)
        VALUES (?1, ?2, ?3, strftime('%Y-%m-%dT%H:%M:%fZ','now'))
        ON CONFLICT(worker_name, key) DO UPDATE SET
            value=excluded.value,
            updated_at=strftime('%Y-%m-%dT%H:%M:%fZ','now')
        "#,
    )
    .bind(worker_name)
    .bind(key)
    .bind(value)
    .execute(pool)
    .await
    .context("failed to write worker_state")?;
    Ok(())
}

pub async fn update_event_enrichment(
    pool: &DbPool,
    event_id: i64,
    description: &str,
    priority: &str,
) -> Result<()> {
    sqlx::query("UPDATE events SET description=?2, priority=?3 WHERE id=?1")
        .bind(event_id)
        .bind(description)
        .bind(priority)
        .execute(pool)
        .await
        .context("failed to update event enrichment")?;
    Ok(())
}

pub async fn record_ai_usage(
    pool: &DbPool,
    provider: &str,
    model: &str,
    input_tokens: Option<i64>,
    output_tokens: Option<i64>,
) -> Result<()> {
    sqlx::query(
        "INSERT INTO ai_usage (provider, model, input_tokens, output_tokens, estimated_cost) VALUES (?1, ?2, ?3, ?4, NULL)",
    )
    .bind(provider)
    .bind(model)
    .bind(input_tokens)
    .bind(output_tokens)
    .execute(pool)
    .await
    .context("failed to record ai usage")?;
    Ok(())
}

#[derive(Debug, Clone, Default)]
pub struct AiUsageStats {
    pub calls: i64,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub last_model: String,
}

pub async fn ai_usage_stats(pool: &DbPool) -> Result<AiUsageStats> {
    let row = sqlx::query(
        "SELECT COUNT(*) as c, COALESCE(SUM(input_tokens),0) as inp, COALESCE(SUM(output_tokens),0) as outp FROM ai_usage",
    )
    .fetch_one(pool)
    .await
    .context("failed to read ai usage stats")?;
    let calls: i64 = row.get("c");
    let last_model = if calls > 0 {
        sqlx::query("SELECT model FROM ai_usage ORDER BY id DESC LIMIT 1")
            .fetch_optional(pool)
            .await
            .ok()
            .flatten()
            .map(|r| r.get::<String, _>("model"))
            .unwrap_or_default()
    } else {
        String::new()
    };
    Ok(AiUsageStats {
        calls,
        input_tokens: row.get("inp"),
        output_tokens: row.get("outp"),
        last_model,
    })
}

pub async fn recent_events(pool: &DbPool, limit: i64) -> Result<Vec<StoredEvent>> {
    let rows = sqlx::query(
        "SELECT id, source, event_type, title, description, priority, url FROM events ORDER BY id DESC LIMIT ?1",
    )
    .bind(limit)
    .fetch_all(pool)
    .await
    .context("failed to list recent events")?;
    Ok(rows
        .into_iter()
        .map(|row| StoredEvent {
            id: row.get("id"),
            source: row.get("source"),
            event_type: row.get("event_type"),
            title: row.get("title"),
            description: row.get("description"),
            priority: row.get("priority"),
            url: row.get("url"),
        })
        .collect())
}

pub async fn count_pending_notifications(pool: &DbPool) -> Result<i64> {
    let row = sqlx::query("SELECT COUNT(*) as c FROM notifications WHERE status='pending'")
        .fetch_one(pool)
        .await
        .context("failed to count pending notifications")?;
    Ok(row.get::<i64, _>("c"))
}
