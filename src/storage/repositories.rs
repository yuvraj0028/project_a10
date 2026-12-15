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

pub async fn count_ai_calls_today(pool: &DbPool) -> Result<i64> {
    let row = sqlx::query("SELECT COUNT(*) as c FROM ai_usage WHERE created_at >= date('now')")
        .fetch_one(pool)
        .await
        .context("failed to count ai calls today")?;
    Ok(row.get::<i64, _>("c"))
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
            source: row.get("source"),
            event_type: row.get("event_type"),
            title: row.get("title"),
            description: row.get("description"),
            priority: row.get("priority"),
            url: row.get("url"),
        })
        .collect())
}

/// Keyword search over events with ranked results: title matches weigh
/// 3x description matches, an exact-phrase title hit gets a bonus, and
/// recency breaks ties. Candidates are the newest 500 events (optionally
/// source-filtered) — ample for this node's corpus, and scoring happens
/// in-process without any embedding/vector infrastructure.
pub async fn search_events(
    pool: &DbPool,
    query: &str,
    source: Option<&str>,
    limit: i64,
) -> Result<Vec<StoredEvent>> {
    let rows = match source.filter(|s| !s.trim().is_empty()) {
        Some(src) => {
            sqlx::query(
                r#"SELECT source, event_type, title, description, priority, url FROM events
                   WHERE source = ?1 ORDER BY id DESC LIMIT 500"#,
            )
            .bind(src)
            .fetch_all(pool)
            .await
        }
        None => {
            sqlx::query(
                r#"SELECT source, event_type, title, description, priority, url FROM events
                   ORDER BY id DESC LIMIT 500"#,
            )
            .fetch_all(pool)
            .await
        }
    }
    .context("failed to search events")?;
    let candidates: Vec<StoredEvent> = rows
        .iter()
        .map(|row| StoredEvent {
            source: row.get("source"),
            event_type: row.get("event_type"),
            title: row.get("title"),
            description: row.get("description"),
            priority: row.get("priority"),
            url: row.get("url"),
        })
        .collect();
    Ok(rank_events(&candidates, query, limit.max(0) as usize))
}

/// Pure ranking over events already ordered newest-first (stable sort
/// keeps recency as the tiebreaker). Empty query = newest first.
pub fn rank_events(events: &[StoredEvent], query: &str, limit: usize) -> Vec<StoredEvent> {
    let tokens: Vec<String> = query
        .to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|t| t.len() >= 2)
        .map(|s| s.to_string())
        .collect();
    if tokens.is_empty() {
        return events.iter().take(limit).cloned().collect();
    }
    let phrase = query.trim().to_lowercase();
    let mut scored: Vec<(i64, StoredEvent)> = Vec::new();
    for ev in events {
        let title_l = ev.title.to_lowercase();
        let desc_l = ev.description.to_lowercase();
        let mut score: i64 = 0;
        for tok in &tokens {
            score += 3 * title_l.matches(tok).count() as i64;
            score += desc_l.matches(tok).count() as i64;
        }
        if phrase.len() > 2 && title_l.contains(&phrase) {
            score += 5;
        }
        if score > 0 {
            scored.push((score, ev.clone()));
        }
    }
    scored.sort_by(|a, b| b.0.cmp(&a.0));
    scored.into_iter().take(limit).map(|(_, ev)| ev).collect()
}

pub async fn count_pending_notifications(pool: &DbPool) -> Result<i64> {
    let row = sqlx::query("SELECT COUNT(*) as c FROM notifications WHERE status='pending'")
        .fetch_one(pool)
        .await
        .context("failed to count pending notifications")?;
    Ok(row.get::<i64, _>("c"))
}

#[derive(Debug, Clone, Default)]
pub struct PruneStats {
    pub events_deleted: u64,
    pub notifications_deleted: u64,
    pub logs_deleted: u64,
}

/// Retention pruning (run at startup): deletes events/notifications/logs older
/// than `retention_days`. Notifications attached to deleted events cascade.
/// Pending notifications are never pruned. ai_usage is kept (cost accounting).
pub async fn prune_old_data(pool: &DbPool, retention_days: u64) -> Result<PruneStats> {
    let modifier = format!("-{} days", retention_days.max(1));

    let notif_res = sqlx::query(
        "DELETE FROM notifications WHERE status='sent' AND created_at < datetime('now', ?1)",
    )
    .bind(&modifier)
    .execute(pool)
    .await
    .context("prune sent notifications failed")?;

    let events_res = sqlx::query("DELETE FROM events WHERE created_at < datetime('now', ?1)")
        .bind(&modifier)
        .execute(pool)
        .await
        .context("prune events failed")?;

    let logs_res =
        sqlx::query("DELETE FROM execution_logs WHERE created_at < datetime('now', ?1)")
            .bind(&modifier)
            .execute(pool)
            .await
            .context("prune execution logs failed")?;

    // Cheap maintenance; avoids a full VACUUM on the constrained device.
    let _ = sqlx::query("PRAGMA optimize").execute(pool).await;

    Ok(PruneStats {
        events_deleted: events_res.rows_affected(),
        notifications_deleted: notif_res.rows_affected(),
        logs_deleted: logs_res.rows_affected(),
    })
}

// ---------------------------------------------------------------------------
// Automation backlog storage: reminders, feedback rules, LAN, sensors,
// SMS money ledger, inbox seen-files, reporting queries.
// ---------------------------------------------------------------------------

#[allow(dead_code)]
#[derive(Debug, Clone)]
pub struct Reminder {
    pub id: i64,
    pub text: String,
    pub due_at: String, // %Y-%m-%dT%H:%M:%SZ (UTC)
    pub status: String,
}

fn row_to_reminder(row: &sqlx::sqlite::SqliteRow) -> Reminder {
    Reminder {
        id: row.get("id"),
        text: row.get("text"),
        due_at: row.get("due_at"),
        status: row.get("status"),
    }
}

pub async fn create_reminder(pool: &DbPool, text: &str, due_at_rfc3339: &str) -> Result<i64> {
    let res = sqlx::query(
        "INSERT INTO reminders (text, due_at) VALUES (?1, ?2)",
    )
    .bind(text)
    .bind(due_at_rfc3339)
    .execute(pool)
    .await
    .context("failed to create reminder")?;
    Ok(res.last_insert_rowid())
}

pub async fn list_reminders(pool: &DbPool, status: &str, limit: i64) -> Result<Vec<Reminder>> {
    let rows = sqlx::query(
        "SELECT id, text, due_at, status FROM reminders WHERE status=?1 ORDER BY due_at ASC LIMIT ?2",
    )
    .bind(status)
    .bind(limit)
    .fetch_all(pool)
    .await
    .context("failed to list reminders")?;
    Ok(rows.iter().map(row_to_reminder).collect())
}

pub async fn due_reminders(pool: &DbPool, now_rfc3339: &str, limit: i64) -> Result<Vec<Reminder>> {
    let rows = sqlx::query(
        "SELECT id, text, due_at, status FROM reminders WHERE status='pending' AND due_at <= ?1 ORDER BY due_at ASC LIMIT ?2",
    )
    .bind(now_rfc3339)
    .bind(limit)
    .fetch_all(pool)
    .await
    .context("failed to list due reminders")?;
    Ok(rows.iter().map(row_to_reminder).collect())
}

pub async fn set_reminder_status(pool: &DbPool, id: i64, status: &str) -> Result<bool> {
    let res = sqlx::query("UPDATE reminders SET status=?2 WHERE id=?1")
        .bind(id)
        .bind(status)
        .execute(pool)
        .await
        .context("failed to update reminder")?;
    Ok(res.rows_affected() > 0)
}

#[derive(Debug, Clone)]
pub struct FeedbackRule {
    pub kind: String,       // mute|pin
    pub match_type: String, // keyword|source
    pub pattern: String,
}

pub async fn add_feedback_rule(pool: &DbPool, kind: &str, match_type: &str, pattern: &str) -> Result<bool> {
    let normalized = pattern.trim().to_lowercase();
    if normalized.is_empty() {
        return Ok(false);
    }
    let res = sqlx::query(
        "INSERT INTO feedback_rules (kind, match_type, pattern) VALUES (?1, ?2, ?3) ON CONFLICT(kind, match_type, pattern) DO NOTHING",
    )
    .bind(kind)
    .bind(match_type)
    .bind(&normalized)
    .execute(pool)
    .await
    .context("failed to add feedback rule")?;
    Ok(res.rows_affected() > 0)
}

pub async fn remove_feedback_rule(pool: &DbPool, kind: &str, match_type: &str, pattern: &str) -> Result<bool> {
    let normalized = pattern.trim().to_lowercase();
    let res = sqlx::query(
        "DELETE FROM feedback_rules WHERE kind=?1 AND match_type=?2 AND pattern=?3",
    )
    .bind(kind)
    .bind(match_type)
    .bind(&normalized)
    .execute(pool)
    .await
    .context("failed to remove feedback rule")?;
    Ok(res.rows_affected() > 0)
}

pub async fn list_feedback_rules(pool: &DbPool, kind: Option<&str>) -> Result<Vec<FeedbackRule>> {
    let rows = match kind {
        Some(k) => {
            sqlx::query(
                "SELECT kind, match_type, pattern FROM feedback_rules WHERE kind=?1 ORDER BY match_type, pattern",
            )
            .bind(k)
            .fetch_all(pool)
            .await
        }
        None => {
            sqlx::query(
                "SELECT kind, match_type, pattern FROM feedback_rules ORDER BY kind, match_type, pattern",
            )
            .fetch_all(pool)
            .await
        }
    }
    .context("failed to list feedback rules")?;
    Ok(rows
        .iter()
        .map(|r| FeedbackRule {
            kind: r.get("kind"),
            match_type: r.get("match_type"),
            pattern: r.get("pattern"),
        })
        .collect())
}

/// (muted, pinned) for an event-like triple. Rules are few; loading all is fine.
pub async fn feedback_match(
    pool: &DbPool,
    source: &str,
    title: &str,
    description: &str,
) -> Result<(bool, bool)> {
    let rules = list_feedback_rules(pool, None).await.unwrap_or_default();
    Ok(eval_feedback_rules(&rules, source, title, description))
}

pub fn eval_feedback_rules(rules: &[FeedbackRule], source: &str, title: &str, description: &str) -> (bool, bool) {
    let haystack = format!("{title} {description}").to_lowercase();
    let mut muted = false;
    let mut pinned = false;
    for rule in rules {
        let hit = match rule.match_type.as_str() {
            "source" => source.eq_ignore_ascii_case(&rule.pattern),
            _ => haystack.contains(&rule.pattern),
        };
        if hit && rule.kind == "mute" {
            muted = true;
        }
        if hit && rule.kind == "pin" {
            pinned = true;
        }
    }
    (muted, pinned)
}

#[allow(dead_code)]
#[derive(Debug, Clone)]
pub struct LanDevice {
    pub mac: String,
    pub ip: String,
    pub first_seen: String,
    pub last_seen: String,
}

/// Upserts a LAN device; returns true when this MAC was never seen before.
pub async fn upsert_lan_device(pool: &DbPool, ip: &str, mac: &str) -> Result<bool> {
    let mac = mac.trim().to_lowercase();
    let existing: Option<String> =
        sqlx::query("SELECT mac FROM lan_devices WHERE mac=?1")
            .bind(&mac)
            .fetch_optional(pool)
            .await
            .ok()
            .flatten()
            .map(|r| r.get::<String, _>("mac"));
    sqlx::query(
        r#"INSERT INTO lan_devices (mac, ip, first_seen, last_seen)
           VALUES (?1, ?2, strftime('%Y-%m-%dT%H:%M:%fZ','now'), strftime('%Y-%m-%dT%H:%M:%fZ','now'))
           ON CONFLICT(mac) DO UPDATE SET ip=excluded.ip, last_seen=strftime('%Y-%m-%dT%H:%M:%fZ','now')"#,
    )
    .bind(&mac)
    .bind(ip)
    .execute(pool)
    .await
    .context("failed to upsert lan device")?;
    Ok(existing.is_none())
}

pub async fn list_lan_devices(pool: &DbPool, limit: i64) -> Result<Vec<LanDevice>> {
    let rows = sqlx::query(
        "SELECT mac, ip, first_seen, last_seen FROM lan_devices ORDER BY last_seen DESC LIMIT ?1",
    )
    .bind(limit)
    .fetch_all(pool)
    .await
    .context("failed to list lan devices")?;
    Ok(rows
        .iter()
        .map(|r| LanDevice {
            mac: r.get("mac"),
            ip: r.get("ip"),
            first_seen: r.get("first_seen"),
            last_seen: r.get("last_seen"),
        })
        .collect())
}

pub async fn count_lan_devices_new_since(pool: &DbPool, days: i64) -> Result<i64> {
    let modifier = format!("-{} days", days.max(1));
    let row = sqlx::query(
        "SELECT COUNT(*) as c FROM lan_devices WHERE first_seen >= datetime('now', ?1)",
    )
    .bind(&modifier)
    .fetch_one(pool)
    .await
    .context("failed to count new lan devices")?;
    Ok(row.get::<i64, _>("c"))
}

pub async fn insert_sensor_sample(pool: &DbPool, kind: &str, value: Option<f64>, meta: Option<&str>) -> Result<()> {
    sqlx::query("INSERT INTO sensor_samples (kind, value, meta) VALUES (?1, ?2, ?3)")
        .bind(kind)
        .bind(value)
        .bind(meta)
        .execute(pool)
        .await
        .context("failed to insert sensor sample")?;
    Ok(())
}

#[allow(dead_code)]
#[derive(Debug, Clone)]
pub struct SensorStats {
    pub kind: String,
    pub count: i64,
    pub avg: Option<f64>,
    pub min: Option<f64>,
    pub max: Option<f64>,
}

pub async fn sensor_stats_since(pool: &DbPool, days: i64) -> Result<Vec<SensorStats>> {
    let modifier = format!("-{} days", days.max(1));
    let rows = sqlx::query(
        r#"SELECT kind, COUNT(*) as c, CAST(AVG(value) AS REAL) as avg_v, CAST(MIN(value) AS REAL) as min_v, CAST(MAX(value) AS REAL) as max_v
           FROM sensor_samples WHERE created_at >= datetime('now', ?1) GROUP BY kind ORDER BY kind"#,
    )
    .bind(&modifier)
    .fetch_all(pool)
    .await
    .context("failed to read sensor stats")?;
    Ok(rows
        .iter()
        .map(|r| SensorStats {
            kind: r.get("kind"),
            count: r.get("c"),
            avg: r.get("avg_v"),
            min: r.get("min_v"),
            max: r.get("max_v"),
        })
        .collect())
}

pub async fn insert_transaction_if_new(
    pool: &DbPool,
    sms_hash: &str,
    amount: f64,
    direction: &str,
    merchant: Option<&str>,
    balance: Option<f64>,
    sender: Option<&str>,
    raw: &str,
) -> Result<bool> {
    let res = sqlx::query(
        r#"INSERT INTO transactions (sms_hash, amount, direction, merchant, balance, sender, raw)
           VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7) ON CONFLICT(sms_hash) DO NOTHING"#,
    )
    .bind(sms_hash)
    .bind(amount)
    .bind(direction)
    .bind(merchant)
    .bind(balance)
    .bind(sender)
    .bind(raw)
    .execute(pool)
    .await
    .context("failed to insert transaction")?;
    Ok(res.rows_affected() > 0)
}

/// (debit_total, credit_total, count) over the last `days`.
pub async fn transaction_totals_since(pool: &DbPool, days: i64) -> Result<(f64, f64, i64)> {
    let modifier = format!("-{} days", days.max(1));
    // CAST AS REAL: COALESCE(...,0) yields INTEGER 0 for empty ranges, and
    // sqlx refuses to decode INTEGER as f64 (that mismatch panicked a worker).
    let row = sqlx::query(
        r#"SELECT
             CAST(COALESCE(SUM(CASE WHEN direction='debit' THEN amount ELSE 0 END), 0) AS REAL) as deb,
             CAST(COALESCE(SUM(CASE WHEN direction='credit' THEN amount ELSE 0 END), 0) AS REAL) as cred,
             COUNT(*) as c
           FROM transactions WHERE created_at >= datetime('now', ?1)"#,
    )
    .bind(&modifier)
    .fetch_one(pool)
    .await
    .context("failed to read transaction totals")?;
    Ok((row.get("deb"), row.get("cred"), row.get("c")))
}

#[derive(Debug, Clone)]
pub struct RecurringMerchant {
    pub merchant: String,
    pub count: i64,
    pub total_debit: f64,
}

pub async fn recurring_merchants(pool: &DbPool, days: i64, limit: i64) -> Result<Vec<RecurringMerchant>> {
    let modifier = format!("-{} days", days.max(1));
    let rows = sqlx::query(
        r#"SELECT merchant, COUNT(*) as c, CAST(COALESCE(SUM(amount),0) AS REAL) as total
           FROM transactions
           WHERE direction='debit' AND merchant IS NOT NULL AND merchant != ''
             AND created_at >= datetime('now', ?1)
           GROUP BY merchant HAVING COUNT(*) >= 2 ORDER BY total DESC LIMIT ?2"#,
    )
    .bind(&modifier)
    .bind(limit)
    .fetch_all(pool)
    .await
    .context("failed to read recurring merchants")?;
    Ok(rows
        .iter()
        .map(|r| RecurringMerchant {
            merchant: r.get("merchant"),
            count: r.get("c"),
            total_debit: r.get("total"),
        })
        .collect())
}

#[allow(dead_code)]
#[derive(Debug, Clone)]
pub struct StoredTransaction {
    pub amount: f64,
    pub direction: String,
    pub merchant: Option<String>,
    pub balance: Option<f64>,
    pub sender: Option<String>,
}

pub async fn recent_transactions(pool: &DbPool, limit: i64) -> Result<Vec<StoredTransaction>> {
    let rows = sqlx::query(
        "SELECT amount, direction, merchant, balance, sender FROM transactions ORDER BY id DESC LIMIT ?1",
    )
    .bind(limit)
    .fetch_all(pool)
    .await
    .context("failed to list transactions")?;
    Ok(rows
        .iter()
        .map(|r| StoredTransaction {
            amount: r.get("amount"),
            direction: r.get("direction"),
            merchant: r.get("merchant"),
            balance: r.get("balance"),
            sender: r.get("sender"),
        })
        .collect())
}

pub async fn has_seen_inbox_hash(pool: &DbPool, content_hash: &str) -> Result<bool> {
    let row = sqlx::query("SELECT content_hash FROM inbox_files WHERE content_hash=?1")
        .bind(content_hash)
        .fetch_optional(pool)
        .await
        .context("failed to check inbox hash")?;
    Ok(row.is_some())
}

pub async fn mark_inbox_seen(pool: &DbPool, content_hash: &str, path: &str) -> Result<()> {
    sqlx::query(
        "INSERT INTO inbox_files (content_hash, path) VALUES (?1, ?2) ON CONFLICT(content_hash) DO NOTHING",
    )
    .bind(content_hash)
    .bind(path)
    .execute(pool)
    .await
    .context("failed to mark inbox file seen")?;
    Ok(())
}

pub async fn event_counts_since(pool: &DbPool, days: i64) -> Result<Vec<(String, i64)>> {
    let modifier = format!("-{} days", days.max(1));
    let rows = sqlx::query(
        "SELECT source, COUNT(*) as c FROM events WHERE created_at >= datetime('now', ?1) GROUP BY source ORDER BY c DESC",
    )
    .bind(&modifier)
    .fetch_all(pool)
    .await
    .context("failed to count events by source")?;
    Ok(rows.iter().map(|r| (r.get::<String, _>("source"), r.get::<i64, _>("c"))).collect())
}

pub async fn events_since(pool: &DbPool, days: i64, limit: i64) -> Result<Vec<StoredEvent>> {
    let modifier = format!("-{} days", days.max(1));
    let rows = sqlx::query(
        r#"SELECT source, event_type, title, description, priority, url FROM events
           WHERE created_at >= datetime('now', ?1) ORDER BY id DESC LIMIT ?2"#,
    )
    .bind(&modifier)
    .bind(limit)
    .fetch_all(pool)
    .await
    .context("failed to list events since")?;
    Ok(rows
        .iter()
        .map(|row| StoredEvent {
            source: row.get("source"),
            event_type: row.get("event_type"),
            title: row.get("title"),
            description: row.get("description"),
            priority: row.get("priority"),
            url: row.get("url"),
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::event::{Event, Priority};
    use crate::storage::sqlite;
    use std::path::PathBuf;

    #[tokio::test]
    async fn transaction_totals_empty_and_populated() {
        // Regression: empty range made COALESCE(...,0) an INTEGER, which
        // sqlx refused to decode as f64 and panicked (killing a worker).
        let path: PathBuf = std::env::temp_dir().join(format!("a10-tx-test-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let pool = sqlite::connect(&path).await.unwrap();
        sqlite::migrate(&pool).await.unwrap();

        let (deb, cred, cnt) = transaction_totals_since(&pool, 7).await.unwrap();
        assert_eq!((deb, cred, cnt), (0.0, 0.0, 0));
        assert!(recurring_merchants(&pool, 30, 5).await.unwrap().is_empty());
        assert!(sensor_stats_since(&pool, 7).await.unwrap().is_empty());

        assert!(insert_transaction_if_new(&pool, "h1", 1234.50, "debit", Some("AMAZON"), Some(5678.90), Some("BANK"), "raw1").await.unwrap());
        assert!(insert_transaction_if_new(&pool, "h2", 25000.0, "credit", Some("EMPLOYER"), None, Some("BANK"), "raw2").await.unwrap());
        assert!(insert_transaction_if_new(&pool, "h3", 100.0, "debit", Some("AMAZON"), None, Some("BANK"), "raw3").await.unwrap());
        // Duplicate hash does not double-count.
        assert!(!insert_transaction_if_new(&pool, "h1", 1234.50, "debit", Some("AMAZON"), None, Some("BANK"), "raw1").await.unwrap());

        let (deb, cred, cnt) = transaction_totals_since(&pool, 7).await.unwrap();
        assert_eq!(cnt, 3);
        assert!((deb - 1334.50).abs() < 0.01);
        assert_eq!(cred, 25000.0);

        let recurring = recurring_merchants(&pool, 30, 5).await.unwrap();
        assert_eq!(recurring.len(), 1);
        assert_eq!(recurring[0].merchant, "AMAZON");
        assert_eq!(recurring[0].count, 2);

        drop(pool);
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(format!("{}-wal", path.display()));
        let _ = std::fs::remove_file(format!("{}-shm", path.display()));
    }

    #[tokio::test]
    async fn search_events_by_keyword_and_source() {
        let path: PathBuf = std::env::temp_dir().join(format!("a10-search-test-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let pool = sqlite::connect(&path).await.unwrap();
        sqlite::migrate(&pool).await.unwrap();
        for (src, title, desc, hash) in [
            ("rss", "Rust 1.85 released", "compiler news", "s1"),
            ("github", "o/r released v2", "rust inside", "s2"),
            ("rss", "Go generics", "golang news", "s3"),
        ] {
            let ev = Event::new(src, "t", title, desc, Priority::Low, hash);
            insert_event_if_new(&pool, &NewEvent::from(&ev)).await.unwrap();
        }
        let hits = search_events(&pool, "rust", None, 10).await.unwrap();
        assert_eq!(hits.len(), 2);
        let rss_only = search_events(&pool, "rust", Some("rss"), 10).await.unwrap();
        assert_eq!(rss_only.len(), 1);
        assert_eq!(rss_only[0].title, "Rust 1.85 released");
        assert_eq!(search_events(&pool, "", None, 10).await.unwrap().len(), 3);
        drop(pool);
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(format!("{}-wal", path.display()));
        let _ = std::fs::remove_file(format!("{}-shm", path.display()));
    }

    #[test]
    fn rank_events_prefers_title_matches() {
        let mk = |title: &str, desc: &str| StoredEvent {
            source: "rss".into(),
            event_type: "t".into(),
            title: title.into(),
            description: desc.into(),
            priority: "low".into(),
            url: None,
        };
        // Newest-first input: desc-only match is newer, title match must win.
        let events = vec![
            mk("Weekly digest", "rust mentioned once here"),
            mk("Rust 1.85 released", "compiler news"),
            mk("Unrelated", "nothing relevant"),
        ];
        let ranked = rank_events(&events, "rust", 10);
        assert_eq!(ranked.len(), 2);
        assert_eq!(ranked[0].title, "Rust 1.85 released");
        assert_eq!(rank_events(&events, "", 2).len(), 2);
        assert!(rank_events(&events, "zzzznomatch", 10).is_empty());
    }

    #[tokio::test]
    async fn prune_deletes_only_old_rows() {
        let path: PathBuf = std::env::temp_dir().join(format!(
            "a10-prune-test-{}.db",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);
        let pool = sqlite::connect(&path).await.unwrap();
        sqlite::migrate(&pool).await.unwrap();

        // Fresh event + old event.
        let fresh = Event::new("rss", "new_article", "Fresh", "d", Priority::Low, "hash-fresh");
        let fresh_id = insert_event_if_new(&pool, &NewEvent::from(&fresh))
            .await
            .unwrap()
            .unwrap();
        enqueue_notification(&pool, fresh_id, "telegram").await.unwrap();

        let old = Event::new("rss", "new_article", "Old", "d", Priority::Low, "hash-old");
        let old_id = insert_event_if_new(&pool, &NewEvent::from(&old))
            .await
            .unwrap()
            .unwrap();
        enqueue_notification(&pool, old_id, "telegram").await.unwrap();
        sqlx::query("UPDATE events SET created_at='2020-01-01T00:00:00.000Z' WHERE id=?1")
            .bind(old_id)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("UPDATE notifications SET created_at='2020-01-01T00:00:00.000Z' WHERE event_id=?1")
            .bind(old_id)
            .execute(&pool)
            .await
            .unwrap();
        // Pending old notification must survive via event cascade? No: event is
        // deleted, so its notification cascades. Fresh pending must survive.
        record_execution_log(&pool, "rss", "ok", 1, 0, None).await.unwrap();
        sqlx::query("UPDATE execution_logs SET created_at='2020-01-01T00:00:00.000Z'")
            .execute(&pool)
            .await
            .unwrap();

        let stats = prune_old_data(&pool, 90).await.unwrap();
        assert_eq!(stats.events_deleted, 1);
        assert_eq!(stats.logs_deleted, 1);

        let remaining: i64 = sqlx::query("SELECT COUNT(*) as c FROM events")
            .fetch_one(&pool)
            .await
            .unwrap()
            .get("c");
        assert_eq!(remaining, 1);
        let pending = count_pending_notifications(&pool).await.unwrap();
        assert_eq!(pending, 1, "fresh pending notification must survive");

        drop(pool);
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(format!("{}-wal", path.display()));
        let _ = std::fs::remove_file(format!("{}-shm", path.display()));
    }
}
