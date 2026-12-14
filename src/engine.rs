use crate::agents::github::GitHubAgent;
use crate::agents::health::HealthAgent;
use crate::agents::jobs::JobsAgent;
use crate::agents::rss::RssAgent;
use crate::agents::{AgentContext, Worker};
use crate::ai::groq::GroqProvider;
use crate::ai::provider::AIProvider;
use crate::config::Config;
use crate::models::agent::AgentInfo;
use crate::notifications::telegram::TelegramNotifier;
use crate::scheduler::{self, SharedAgentState};
use crate::storage::repositories;
use crate::storage::sqlite::DbPool;
use anyhow::Result;
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::{watch, Mutex};
use tokio::time::Duration;

pub struct Engine {
    config: Config,
    db: DbPool,
    state: SharedAgentState,
    shutdown_tx: watch::Sender<bool>,
    shutdown_rx: watch::Receiver<bool>,
}

impl Engine {
    pub fn new(config: Config, db: DbPool) -> Self {
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        Self {
            config,
            db,
            state: Arc::new(Mutex::new(HashMap::new())),
            shutdown_tx,
            shutdown_rx,
        }
    }

    pub fn state(&self) -> SharedAgentState {
        self.state.clone()
    }

    pub fn db(&self) -> DbPool {
        self.db.clone()
    }

    pub fn shutdown_handle(&self) -> watch::Sender<bool> {
        self.shutdown_tx.clone()
    }

    fn build_workers(&self) -> Vec<Arc<dyn Worker>> {
        vec![
            Arc::new(HealthAgent {
                enabled: self.config.enable_health,
                interval_seconds: self.config.interval_health_seconds,
            }),
            Arc::new(RssAgent {
                enabled: self.config.enable_rss,
                interval_seconds: self.config.interval_rss_seconds,
                feeds: self.config.rss_feeds.clone(),
                max_items_per_feed: self.config.rss_max_items_per_feed,
            }),
            Arc::new(GitHubAgent {
                enabled: self.config.enable_github,
                interval_seconds: self.config.interval_github_seconds,
                repos: self.config.github_repos.clone(),
                token: self.config.github_token.clone(),
                max_releases_per_poll: self.config.github_max_releases_per_poll,
            }),
            Arc::new(JobsAgent {
                enabled: self.config.enable_jobs,
                interval_seconds: self.config.interval_jobs_seconds,
                sources: self.config.job_sources.clone(),
                filter: crate::agents::jobs::JobFilter {
                    keywords: self.config.job_keywords.clone(),
                    exclude_keywords: self.config.job_exclude_keywords.clone(),
                    locations: self.config.job_locations.clone(),
                },
                max_per_poll: self.config.job_max_per_poll,
            }),
        ]
    }

    pub async fn run(self) -> Result<()> {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(self.config.http_timeout_seconds.max(5)))
            .user_agent("a10-node/0.1")
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());

        // Optional AI provider (rule-gated in the event processor).
        let ai: Option<Arc<dyn AIProvider>> =
            match (&self.config.groq_api_key, self.config.enable_ai) {
                (Some(key), true) => match GroqProvider::new(
                    key.clone(),
                    self.config.groq_model.clone(),
                    self.config.groq_timeout_seconds,
                    self.config.groq_max_tokens,
                ) {
                    Ok(p) => {
                        tracing::info!(model = %self.config.groq_model, "groq ai provider enabled");
                        Some(Arc::new(p))
                    }
                    Err(e) => {
                        tracing::error!(error = %e, "failed to initialize groq provider; continuing without ai");
                        None
                    }
                },
                (Some(_), false) => {
                    tracing::info!("ai disabled by config (ENABLE_AI=false)");
                    None
                }
                _ => {
                    tracing::info!("groq not configured; ai disabled");
                    None
                }
            };

        let ctx = AgentContext {
            node_name: self.config.node_name.clone(),
            db: self.db.clone(),
            http,
        };

        // Recovery: clear stale "running" flags left by abrupt kills.
        let reset = repositories::reset_stale_running_agents(&self.db).await.unwrap_or(0);
        if reset > 0 {
            tracing::warn!(count = reset, "reset stale running agent states from previous run");
        }

        // Retention: prune aged rows so the DB stays small on-device.
        match repositories::prune_old_data(&self.db, self.config.retention_days).await {
            Ok(stats) => {
                if stats.events_deleted > 0 || stats.logs_deleted > 0 || stats.notifications_deleted > 0 {
                    tracing::info!(
                        events = stats.events_deleted,
                        notifications = stats.notifications_deleted,
                        logs = stats.logs_deleted,
                        retention_days = self.config.retention_days,
                        "retention prune complete"
                    );
                }
            }
            Err(e) => tracing::warn!(error = %e, "retention prune failed at startup"),
        }

        // Recovery visibility: pending notifications are replayed by the dispatcher.
        match repositories::count_pending_notifications(&self.db).await {
            Ok(n) if n > 0 => {
                tracing::info!(pending = n, "pending notifications from previous run will be delivered")
            }
            Ok(_) => {}
            Err(e) => tracing::warn!(error = %e, "failed to count pending notifications at startup"),
        }

        // Seed in-memory + DB state so status reflects configured workers on boot.
        {
            let mut map = self.state.lock().await;
            for w in self.build_workers() {
                let info = AgentInfo::new(w.name(), w.enabled(), w.interval_seconds());
                let _ = repositories::upsert_agent_state(&self.db, &info).await;
                map.insert(w.name().to_string(), info);
            }
        }

        let mut handles = Vec::new();
        for worker in self.build_workers() {
            if !worker.enabled() {
                tracing::info!(worker = worker.name(), "worker disabled by config");
                continue;
            }
            tracing::info!(
                worker = worker.name(),
                interval_seconds = worker.interval_seconds(),
                "starting worker"
            );
            handles.push(scheduler::spawn_worker(
                worker,
                ctx.clone(),
                self.state.clone(),
                self.db.clone(),
                ai.clone(),
                self.shutdown_rx.clone(),
            ));
        }

        // Telegram services (optional): command polling + notification dispatcher.
        let telegram = match &self.config.telegram_bot_token {
            Some(token) if !self.config.telegram_auth.is_empty() => {
                let auth = crate::notifications::telegram::TelegramAuth {
                    user_ids: self.config.telegram_auth.user_ids.clone(),
                    usernames: self.config.telegram_auth.usernames.clone(),
                };
                match TelegramNotifier::new(token.clone(), auth) {
                    Ok(tg) => Some(Arc::new(tg)),
                    Err(e) => {
                        tracing::error!(error = %e, "failed to initialize telegram notifier");
                        None
                    }
                }
            }
            _ => {
                tracing::info!("telegram not configured; command/notification services disabled");
                None
            }
        };

        if let Some(tg) = telegram.clone() {
            // Delivery targets: start with configured numeric IDs. Username-authorized users
            // are added at runtime when they message the bot (so push works after /start).
            let targets: Arc<Mutex<Vec<i64>>> = Arc::new(Mutex::new(self.config.telegram_auth.user_ids.clone()));
            if targets.lock().await.is_empty() && !self.config.telegram_auth.usernames.is_empty() {
                tracing::info!("telegram authorized by username only; send /start to the bot to enable push notifications this session");
            }

            handles.push(tokio::spawn(run_telegram_command_loop(
                tg.clone(),
                self.db.clone(),
                self.state.clone(),
                targets.clone(),
                self.shutdown_rx.clone(),
                self.config.node_name.clone(),
            )));
            handles.push(tokio::spawn(run_notification_dispatcher(
                tg,
                self.db.clone(),
                targets,
                self.shutdown_rx.clone(),
            )));
        }

        wait_for_shutdown_signal().await;
        tracing::info!("shutdown signal received, stopping workers");
        let _ = self.shutdown_tx.send(true);

        for handle in handles {
            let _ = handle.await;
        }

        tracing::info!("engine stopped cleanly");
        Ok(())
    }
}

async fn run_notification_dispatcher(
    tg: Arc<TelegramNotifier>,
    db: DbPool,
    targets: Arc<Mutex<Vec<i64>>>,
    mut shutdown: watch::Receiver<bool>,
) {
    let mut interval = tokio::time::interval(Duration::from_secs(15));
    loop {
        tokio::select! {
            _ = interval.tick() => {}
            _ = shutdown.changed() => {
                if *shutdown.borrow() { break; }
                continue;
            }
        }
        if *shutdown.borrow() {
            break;
        }

        let pending = match repositories::list_pending_notifications(&db, 20).await {
            Ok(p) => p,
            Err(e) => {
                tracing::error!(error = %e, "failed to load pending notifications");
                continue;
            }
        };
        if pending.is_empty() {
            continue;
        }

        let chat_ids = targets.lock().await.clone();
        if chat_ids.is_empty() {
            // No known delivery target yet (username-only config before first /start).
            // Leave notifications pending for retry.
            tracing::debug!("pending notifications exist but no telegram delivery target is registered yet");
            continue;
        }

        for (notif_id, event) in pending {
            let mut text = format!(
                "[A10][{}][{}]\n{}\n\n{}\n\nsource: {} / id: {}",
                event.priority.to_uppercase(),
                event.event_type,
                event.title,
                truncate_for_telegram(&event.description, 2000),
                event.source,
                event.id
            );
            if let Some(url) = &event.url {
                if !url.trim().is_empty() {
                    text.push_str(&format!("\n{url}"));
                }
            }

            let mut ok = true;
            let mut last_err: Option<String> = None;
            for chat_id in &chat_ids {
                if let Err(e) = tg.send_message(*chat_id, &text).await {
                    ok = false;
                    last_err = Some(e.to_string());
                    tracing::error!(chat_id = *chat_id, notif_id = notif_id, error = %e, "telegram notification failed");
                }
            }

            if ok {
                let _ = repositories::mark_notification_sent(&db, notif_id).await;
            } else if let Some(err) = last_err {
                let _ = repositories::mark_notification_failed(&db, notif_id, &err).await;
            }
        }
    }
    tracing::info!("notification dispatcher stopped");
}

async fn run_telegram_command_loop(
    tg: Arc<TelegramNotifier>,
    db: DbPool,
    state: SharedAgentState,
    targets: Arc<Mutex<Vec<i64>>>,
    mut shutdown: watch::Receiver<bool>,
    node_name: String,
) {
    let mut offset: Option<i64> = None;
    loop {
        if *shutdown.borrow() {
            break;
        }

        let updates = tokio::select! {
            res = tg.get_updates(offset, 20) => res,
            _ = shutdown.changed() => {
                if *shutdown.borrow() { break; }
                continue;
            }
        };

        let updates = match updates {
            Ok(u) => u,
            Err(e) => {
                tracing::error!(error = %e, "telegram getUpdates failed");
                tokio::time::sleep(Duration::from_secs(5)).await;
                continue;
            }
        };

        for upd in updates {
            offset = Some(upd.update_id + 1);
            let Some(msg) = upd.message else { continue; };
            let Some(text) = msg.text.clone() else { continue; };
            let from = msg.from.as_ref();
            let from_id = from.map(|u| u.id).unwrap_or(msg.chat.id);
            let from_username = from.and_then(|u| u.username.as_deref());
            let chat_id = msg.chat.id;

            if !tg.is_authorized(from_id, from_username) {
                tracing::warn!(from_id = from_id, chat_id = chat_id, "ignored unauthorized telegram command");
                let _ = tg.send_message(chat_id, "Unauthorized.").await;
                continue;
            }

            // Register authorized chat as a delivery target (enables push after /start for username-only config).
            {
                let mut t = targets.lock().await;
                if !t.contains(&chat_id) {
                    t.push(chat_id);
                    tracing::info!(chat_id = chat_id, "registered telegram delivery target");
                }
            }

            let reply = handle_command(&text, &node_name, &db, &state).await;
            if let Err(e) = tg.send_message(chat_id, &reply).await {
                tracing::error!(error = %e, chat_id = chat_id, "failed to send telegram command reply");
            }
        }
    }
    tracing::info!("telegram command loop stopped");
}

async fn handle_command(text: &str, node_name: &str, db: &DbPool, state: &SharedAgentState) -> String {
    let parts: Vec<&str> = text.trim().split_whitespace().collect();
    let raw_cmd = parts.first().copied().unwrap_or("").to_lowercase();
    // Telegram may send /cmd@botname
    let cmd = raw_cmd.split('@').next().unwrap_or("").trim();
    match cmd {
        "/start" | "/help" => {
            "A10 Node commands:\n/status - node and worker status\n/agents - list workers\n/digest - latest events\n/cost - ai usage\n/pause <name> - pause worker\n/resume <name> - resume worker\n/help - this message".to_string()
        }
        "/cost" => match repositories::ai_usage_stats(db).await {
            Ok(s) => format!(
                "AI usage\nCalls: {}\nInput tokens: {}\nOutput tokens: {}\nLast model: {}",
                s.calls,
                s.input_tokens,
                s.output_tokens,
                if s.last_model.is_empty() { "n/a" } else { &s.last_model }
            ),
            Err(e) => format!("Failed to read ai usage: {e}"),
        },
        "/digest" => match repositories::recent_events(db, 10).await {
            Ok(events) if !events.is_empty() => {
                let mut lines = vec!["Latest events:".to_string()];
                for ev in events {
                    lines.push(format!(
                        "- [{}][{}] {}",
                        ev.priority.to_uppercase(),
                        ev.source,
                        ev.title
                    ));
                }
                lines.join("\n")
            }
            Ok(_) => "No events recorded yet.".to_string(),
            Err(e) => format!("Failed to read events: {e}"),
        },
        "/status" => {
            let pending = repositories::count_pending_notifications(db).await.unwrap_or(-1);
            let health_line = match repositories::get_worker_state(db, "health", "snapshot").await {
                Ok(Some(json)) => serde_json::from_str::<crate::monitoring::health::HealthSnapshot>(&json)
                    .map(|s| s.to_status_line())
                    .unwrap_or_else(|_| "Health: n/a".to_string()),
                _ => "Health: n/a (no snapshot yet)".to_string(),
            };
            let map = state.lock().await;
            let mut lines = vec![
                format!("Node: {}", node_name),
                format!("Workers: {}", map.len()),
                format!("Pending notifications: {}", pending),
                health_line,
            ];
            let mut workers: Vec<String> = map
                .iter()
                .map(|(name, info)| {
                    format!(
                        "- {}: {} (every {}s)",
                        name,
                        info.last_status.as_str(),
                        info.interval_seconds
                    )
                })
                .collect();
            workers.sort();
            lines.extend(workers);
            lines.join("\n")
        }
        "/agents" => {
            let map = state.lock().await;
            if map.is_empty() {
                return "No workers registered.".to_string();
            }
            let mut lines: Vec<String> = map
                .iter()
                .map(|(name, info)| {
                    let last = info
                        .last_execution
                        .map(|t| t.to_rfc3339())
                        .unwrap_or_else(|| "never".to_string());
                    let err = info.last_error.clone().unwrap_or_default();
                    format!(
                        "- {} | enabled={} | status={} | interval={}s | last={}{}",
                        name,
                        info.enabled,
                        info.last_status.as_str(),
                        info.interval_seconds,
                        last,
                        if err.is_empty() {
                            "".to_string()
                        } else {
                            format!(" | err={}", err)
                        }
                    )
                })
                .collect();
            lines.sort();
            lines.join("\n")
        }
        "/pause" => {
            let Some(name) = parts.get(1) else {
                return "Usage: /pause <worker>".to_string();
            };
            set_worker_enabled(state, db, name, false).await
        }
        "/resume" => {
            let Some(name) = parts.get(1) else {
                return "Usage: /resume <worker>".to_string();
            };
            set_worker_enabled(state, db, name, true).await
        }
        _ => "Unknown command. Use /help.".to_string(),
    }
}

fn truncate_for_telegram(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let mut t: String = s.chars().take(max).collect();
        t.push('…');
        t
    }
}

async fn set_worker_enabled(state: &SharedAgentState, db: &DbPool, name: &str, enabled: bool) -> String {
    let mut map = state.lock().await;
    let Some(info) = map.get_mut(name) else {
        return format!("Unknown worker: {}", name);
    };
    info.enabled = enabled;
    info.last_status = if enabled {
        crate::models::agent::AgentStatus::Idle
    } else {
        crate::models::agent::AgentStatus::Paused
    };
    let snapshot = info.clone();
    drop(map);
    let _ = repositories::upsert_agent_state(db, &snapshot).await;
    if enabled {
        format!("Worker '{}' resumed.", name)
    } else {
        format!("Worker '{}' paused.", name)
    }
}

async fn wait_for_shutdown_signal() {
    let ctrl_c = async {
        tokio::signal::ctrl_c()
            .await
            .expect("failed to install Ctrl+C handler");
    };

    #[cfg(unix)]
    let terminate = async {
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("failed to install SIGTERM handler")
            .recv()
            .await;
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
}
