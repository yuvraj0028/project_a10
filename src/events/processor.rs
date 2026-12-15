use crate::ai::provider::AIProvider;
use crate::models::event::{Event, Priority};
use crate::storage::repositories::{self, NewEvent};
use crate::storage::sqlite::DbPool;
use anyhow::Result;
use std::sync::Arc;
use tokio::sync::Mutex;

/// AI spending brakes: at most `max_per_tick` calls per worker tick and
/// `max_per_day` calls per day (0 = unlimited for either). Beyond budget,
/// events are stored and notified plainly instead of spending tokens.
pub struct AiBudget {
    pub provider: Arc<dyn AIProvider>,
    pub max_per_tick: usize,
    pub max_per_day: usize,
    used_this_tick: Mutex<usize>,
}

impl AiBudget {
    pub fn new(provider: Arc<dyn AIProvider>, max_per_tick: usize, max_per_day: usize) -> Self {
        Self {
            provider,
            max_per_tick,
            max_per_day,
            used_this_tick: Mutex::new(0),
        }
    }

    pub async fn reset_tick(&self) {
        *self.used_this_tick.lock().await = 0;
    }

    async fn try_consume_tick(&self) -> bool {
        if self.max_per_tick == 0 {
            return true;
        }
        let mut used = self.used_this_tick.lock().await;
        if *used >= self.max_per_tick {
            false
        } else {
            *used += 1;
            true
        }
    }
}

pub type SharedAiBudget = Option<Arc<AiBudget>>;

/// Rule gate: only spend AI calls on events worth analyzing.
pub fn needs_ai(event: &Event, ai_enabled: bool) -> bool {
    if !ai_enabled || event.title.trim().is_empty() {
        return false;
    }
    if event.description.contains("AI Summary:") {
        return false;
    }
    let desc_len = event.description.chars().count();
    match event.source.as_str() {
        // Articles: summarize when there is enough body to be useful.
        "rss" => desc_len >= 80 || event.priority == Priority::High || event.priority == Priority::Critical,
        "github" => event.priority != Priority::Low,
        "jobs" => event.priority != Priority::Low,
        // Self-generated operational notices: never spend AI tokens on them.
        "reminders" | "digest" | "weekly" => false,
        "health" => event.priority == Priority::Critical,
        _ => event.priority == Priority::High || event.priority == Priority::Critical,
    }
}

#[derive(Debug, Clone, Default)]
pub struct ParsedAnalysis {
    pub category: Option<String>,
    pub relevance: Option<Priority>,
    pub summary: String,
}

pub fn parse_ai_output(text: &str) -> ParsedAnalysis {
    let mut out = ParsedAnalysis::default();
    let mut summary_lines: Vec<String> = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        let lower = trimmed.to_lowercase();
        if let Some(v) = lower.strip_prefix("category:") {
            let _ = v;
            out.category = Some(
                trimmed["category:".len()..].trim().to_string(),
            );
            if out.category.as_deref() == Some("") {
                out.category = None;
            }
        } else if let Some(_) = lower.strip_prefix("relevance:") {
            let val = trimmed["relevance:".len()..].trim();
            out.relevance = Priority::from_str_loose(val);
        } else if let Some(_) = lower.strip_prefix("summary:") {
            summary_lines.push(trimmed["summary:".len()..].trim().to_string());
        } else if !trimmed.is_empty() {
            summary_lines.push(trimmed.to_string());
        }
    }
    out.summary = summary_lines.join(" ").trim().to_string();
    if out.summary.is_empty() {
        out.summary = text.trim().to_string();
    }
    out
}

fn truncate_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let mut t: String = s.chars().take(max).collect();
        t.push('…');
        t
    }
}

fn build_ai_input(event: &Event) -> String {
    let mut s = format!(
        "Source: {}\nType: {}\nTitle: {}\n",
        event.source, event.event_type, event.title
    );
    if let Some(url) = &event.url {
        s.push_str(&format!("URL: {url}\n"));
    }
    s.push_str(&format!("Content:\n{}", truncate_chars(&event.description, 1200)));
    s
}

async fn ai_budget_allows(pool: &DbPool, budget: &AiBudget, event_id: i64) -> bool {
    if budget.max_per_day > 0 {
        match repositories::count_ai_calls_today(pool).await {
            Ok(today) if (today as usize) >= budget.max_per_day => {
                tracing::info!(
                    id = event_id,
                    ai_calls_today = today,
                    max_per_day = budget.max_per_day,
                    "ai daily budget exhausted; storing plain event"
                );
                return false;
            }
            Ok(_) => {}
            Err(e) => tracing::warn!(error = %e, "failed to check daily ai budget; continuing"),
        }
    }
    if !budget.try_consume_tick().await {
        tracing::info!(
            id = event_id,
            max_per_tick = budget.max_per_tick,
            "ai per-tick budget exhausted; storing plain event"
        );
        return false;
    }
    true
}

/// Process an event:
/// 1. validate
/// 2. dedupe + persist (content_hash unique) — duplicates never reach AI
/// 3. rule-gated + budget-limited AI analysis (summary/category/relevance), usage recorded
/// 4. enqueue notification (Telegram channel) for new events
pub async fn process_event(pool: &DbPool, event: Event, ai: &SharedAiBudget) -> Result<()> {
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

    // Feedback learning: muted events are stored for the record but never
    // notified (and never spend AI); pinned events are boosted + AI-forced.
    let (muted, pinned) = repositories::feedback_match(pool, &event.source, &event.title, &event.description)
        .await
        .unwrap_or((false, false));
    if muted {
        tracing::info!(id = event_id, source = %event.source, title = %event.title, "event muted by feedback rule; stored without notification");
        let _ = repositories::mark_event_processed(pool, event_id).await;
        return Ok(());
    }

    let mut final_description = event.description.clone();
    let mut final_priority = event.priority.clone();
    if pinned && matches!(final_priority, Priority::Low | Priority::Medium) {
        final_priority = Priority::High;
        let _ = repositories::update_event_enrichment(
            pool,
            event_id,
            &final_description,
            final_priority.as_str(),
        )
        .await;
    }

    if let Some(budget) = ai {
        if (pinned || needs_ai(&event, true)) && ai_budget_allows(pool, budget, event_id).await {
            let input = build_ai_input(&event);
            match budget.provider.analyze_detailed(&input).await {
                Ok(result) => {
                    let parsed = parse_ai_output(&result.text);
                    if !parsed.summary.is_empty() {
                        let mut enriched = format!("AI Summary: {}\n\n", parsed.summary);
                        let mut meta: Vec<String> = Vec::new();
                        if let Some(cat) = &parsed.category {
                            meta.push(format!("Category: {cat}"));
                        }
                        if let Some(rel) = &parsed.relevance {
                            meta.push(format!("Relevance: {}", rel.as_str()));
                        }
                        if !meta.is_empty() {
                            enriched.push_str(&format!("{}\n\n", meta.join(" | ")));
                        }
                        enriched.push_str(&truncate_chars(&event.description, 400));
                        final_description = enriched;
                    }
                    if let Some(rel) = &parsed.relevance {
                        final_priority = rel.clone();
                    }
                    if let Err(e) = repositories::record_ai_usage(
                        pool,
                        &result.provider,
                        &result.model,
                        result.input_tokens,
                        result.output_tokens,
                    )
                    .await
                    {
                        tracing::warn!(error = %e, "failed to record ai usage");
                    }
                    let _ = repositories::update_event_enrichment(
                        pool,
                        event_id,
                        &final_description,
                        final_priority.as_str(),
                    )
                    .await;
                    tracing::info!(
                        id = event_id,
                        model = %result.model,
                        input_tokens = ?result.input_tokens,
                        output_tokens = ?result.output_tokens,
                        priority = %final_priority.as_str(),
                        "ai analysis complete"
                    );
                }
                Err(e) => {
                    // Fallback: deliver the plain (non-AI) notification.
                    tracing::warn!(id = event_id, error = %e, "ai analysis failed, falling back to plain event");
                }
            }
        }
    }

    repositories::enqueue_notification(pool, event_id, "telegram").await?;
    repositories::mark_event_processed(pool, event_id).await?;
    let _ = final_description; // already persisted above when AI ran
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(source: &str, desc: &str, prio: Priority) -> Event {
        Event::new(source, "new_article", "Title", desc, prio, "hash1")
    }

    #[test]
    fn gate_rules() {
        assert!(!needs_ai(&ev("rss", "short", Priority::Low), true));
        assert!(needs_ai(&ev("rss", &"x".repeat(100), Priority::Low), true));
        assert!(needs_ai(&ev("rss", "short", Priority::High), true));
        assert!(!needs_ai(&ev("rss", &"x".repeat(100), Priority::Low), false));
        assert!(!needs_ai(&ev("other", "short", Priority::Low), true));
        assert!(needs_ai(&ev("github", "d", Priority::Medium), true));
        // Operational notices never spend AI, even at High priority.
        assert!(!needs_ai(&ev("reminders", "call bank", Priority::High), true));
        assert!(!needs_ai(&ev("digest", "daily", Priority::High), true));
        assert!(needs_ai(&ev("health", "db down", Priority::Critical), true));
        assert!(!needs_ai(&ev("health", "net down", Priority::High), true));
    }

    #[test]
    fn parses_structured_output() {
        let p = parse_ai_output("Category: Rust\nRelevance: high\nSummary: Rust 1.85 released.");
        assert_eq!(p.category.as_deref(), Some("Rust"));
        assert_eq!(p.relevance, Some(Priority::High));
        assert_eq!(p.summary, "Rust 1.85 released.");
    }

    #[tokio::test]
    async fn budget_limits_per_tick_and_resets() {
        use crate::ai::groq::GroqProvider;
        let provider: Arc<dyn AIProvider> = Arc::new(
            GroqProvider::new("test-key".into(), "m".into(), 5, 64, 0).unwrap(),
        );
        let budget = AiBudget::new(provider, 2, 0);
        assert!(budget.try_consume_tick().await);
        assert!(budget.try_consume_tick().await);
        assert!(!budget.try_consume_tick().await);
        budget.reset_tick().await;
        assert!(budget.try_consume_tick().await);

        // 0 = unlimited per tick
        let provider: Arc<dyn AIProvider> = Arc::new(
            GroqProvider::new("test-key".into(), "m".into(), 5, 64, 0).unwrap(),
        );
        let unlimited = AiBudget::new(provider, 0, 0);
        for _ in 0..10 {
            assert!(unlimited.try_consume_tick().await);
        }
    }

    #[test]
    fn parses_plain_output() {
        let p = parse_ai_output("Just a summary.");
        assert_eq!(p.summary, "Just a summary.");
        assert_eq!(p.relevance, None);
    }
}
