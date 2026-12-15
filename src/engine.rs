use crate::agents::digest::{DigestAgent, WeeklyAgent};
use crate::agents::github::GitHubAgent;
use crate::agents::health::HealthAgent;
use crate::agents::jobs::JobsAgent;
use crate::agents::reminders::{parse_remind_args, ReminderWorker};
use crate::agents::rss::RssAgent;
use crate::agents::sentinel::SentinelAgent;
use crate::agents::{AgentContext, Worker};
use crate::ai::groq::GroqProvider;
use crate::ai::provider::AIProvider;
use crate::config::Config;
use crate::models::agent::AgentInfo;
use crate::notifications::telegram::{largest_photo, TelegramNotifier};
use crate::scheduler::{self, SharedAgentState};
use crate::storage::repositories;
use crate::storage::sqlite::DbPool;
use crate::timeutil;
use anyhow::Result;
use chrono::Utc;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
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

/// An in-progress microphone recording (/record start .. stop).
pub struct ActiveRecording {
    path: std::path::PathBuf,
    child: tokio::process::Child,
    started: std::time::Instant,
}

pub type SharedRecording = Arc<Mutex<Option<ActiveRecording>>>;

/// A running pseudo-live camera feed (`/live start`): one Telegram message
/// whose photo is replaced every few seconds by `run_live_feed`.
pub struct LiveState {
    pub started: std::time::Instant,
    pub frames: Arc<AtomicU64>,
    pub abort_tx: watch::Sender<bool>,
}

pub type SharedLive = Arc<Mutex<Option<LiveState>>>;

#[derive(Clone)]
pub struct CommandCtx {
    pub tg: Option<Arc<TelegramNotifier>>,
    pub ai: Option<Arc<dyn AIProvider>>,
    pub recorder: SharedRecording,
    pub live: SharedLive,
    pub record_dir: String,
    pub plant_dir: String,
    pub wol_targets: Vec<String>,
    pub local_offset_minutes: i32,
    pub inbox_dir: Option<String>,
    pub home_coords: Option<(f64, f64)>,
    pub ai_max_calls_per_day: usize,
    pub chat_history: Arc<Mutex<HashMap<i64, Vec<crate::ai::provider::ChatMessage>>>>,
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
                keywords: self.config.rss_keywords.clone(),
                exclude_keywords: self.config.rss_exclude_keywords.clone(),
            }),
            Arc::new(GitHubAgent {
                enabled: self.config.enable_github,
                interval_seconds: self.config.interval_github_seconds,
                repos: self.config.github_repos.clone(),
                token: self.config.github_token.clone(),
                max_releases_per_poll: self.config.github_max_releases_per_poll,
                watch_issues: self.config.github_watch_issues,
                watch_prs: self.config.github_watch_prs,
                watch_ci: self.config.github_watch_ci,
            }),
            Arc::new(JobsAgent {
                enabled: self.config.enable_jobs,
                interval_seconds: self.config.interval_jobs_seconds,
                sources: self.config.job_sources.clone(),
                filter: crate::agents::jobs::JobFilter {
                    keywords: self.config.job_keywords.clone(),
                    exclude_keywords: self.config.job_exclude_keywords.clone(),
                    locations: self.config.job_locations.clone(),
                    skills: self.config.job_skills.clone(),
                    min_score: self.config.job_min_score,
                },
                max_per_poll: self.config.job_max_per_poll,
            }),
            Arc::new(SentinelAgent {
                enabled: self.config.enable_sentinel,
                interval_seconds: self.config.interval_sentinel_seconds,
                router_ip: self.config.router_ip.clone(),
                smoke_enabled: self.config.enable_smoke_listener,
            }),
            Arc::new(ReminderWorker {
                enabled: self.config.enable_reminders,
                interval_seconds: self.config.interval_reminders_seconds,
            }),
            Arc::new(DigestAgent {
                enabled: self.config.enable_digest,
                interval_seconds: self.config.interval_digest_seconds,
                hour_local: self.config.digest_hour_local,
                offset_minutes: self.config.local_utc_offset_minutes,
                tts_enabled: self.config.enable_tts_briefing,
                home_wifi_ssid: self.config.home_wifi_ssid.clone(),
            }),
            Arc::new(WeeklyAgent {
                enabled: self.config.enable_weekly,
                interval_seconds: self.config.interval_weekly_seconds,
                weekday_local: self.config.weekly_weekday_local,
                offset_minutes: self.config.local_utc_offset_minutes,
            }),
            Arc::new(crate::agents::weather::WeatherAgent {
                enabled: self.config.enable_weather,
                interval_seconds: self.config.interval_weather_seconds,
                rain_threshold: self.config.weather_rain_prob_threshold,
                aqi_threshold: self.config.weather_aqi_threshold,
            }),
            Arc::new(crate::agents::registries::RegistriesAgent {
                enabled: self.config.enable_registries,
                interval_seconds: self.config.interval_registries_seconds,
                crates: self.config.crates_packages.clone(),
                npm: self.config.npm_packages.clone(),
            }),
            Arc::new(crate::agents::calendar::CalendarAgent {
                enabled: self.config.enable_calendar,
                interval_seconds: self.config.interval_calendar_seconds,
                ics_url: self.config.calendar_ics_url.clone(),
            }),
            Arc::new(crate::agents::uptime::UptimeAgent {
                enabled: self.config.enable_uptime,
                interval_seconds: self.config.interval_uptime_seconds,
                targets: self.config.uptime_targets.clone(),
            }),
            Arc::new(crate::agents::certs::CertAgent {
                enabled: self.config.enable_certs,
                interval_seconds: self.config.interval_certs_seconds,
                domains: self.config.cert_domains.clone(),
            }),
            Arc::new(crate::agents::webwatch::WebWatchAgent {
                enabled: self.config.enable_webwatch,
                interval_seconds: self.config.interval_webwatch_seconds,
                urls: self.config.webwatch_urls.clone(),
            }),
            Arc::new(crate::agents::inbox::InboxAgent {
                enabled: self.config.enable_inbox,
                interval_seconds: self.config.interval_inbox_seconds,
                dir: self.config.inbox_dir.clone(),
                seed_baseline: self.config.inbox_seed_baseline,
            }),
            Arc::new(crate::agents::sms::SmsAgent {
                enabled: self.config.enable_sms,
                interval_seconds: self.config.interval_sms_seconds,
                limit: self.config.sms_limit,
                redact_otp: self.config.sms_redact_otp,
                money_enabled: self.config.enable_money_tracker,
            }),
            Arc::new(crate::agents::location::LocationAgent {
                enabled: self.config.enable_location,
                interval_seconds: self.config.interval_location_seconds,
                home_radius_meters: self.config.home_radius_meters,
            }),
            Arc::new(crate::agents::sky::SkyAgent {
                enabled: self.config.enable_sky,
                interval_seconds: self.config.interval_sky_seconds,
                iss_radius_km: self.config.iss_radius_km,
                quake_radius_km: self.config.quake_radius_km,
                quake_min_magnitude: self.config.quake_min_magnitude,
            }),
            Arc::new(crate::agents::plant::PlantAgent {
                enabled: self.config.enable_plant,
                interval_seconds: self.config.interval_plant_seconds,
                photo_hour_local: self.config.plant_photo_hour_local,
                offset_minutes: self.config.local_utc_offset_minutes,
                dir: self.config.plant_dir.clone(),
            }),
            Arc::new(crate::agents::noise::NoiseAgent {
                enabled: self.config.enable_noise,
                interval_seconds: self.config.interval_noise_seconds,
                threshold_db: self.config.noise_threshold_db,
            }),
        ]
    }

    pub async fn run(self) -> Result<()> {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(self.config.http_timeout_seconds.max(5)))
            .user_agent("a10-node/0.1")
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());

        // Optional AI provider (rule-gated + budget-limited in the event processor).
        let mut ai_provider_shared: Option<Arc<dyn AIProvider>> = None;
        let ai: Option<Arc<crate::events::processor::AiBudget>> =
            match (&self.config.groq_api_key, self.config.enable_ai) {
                (Some(key), true) => match GroqProvider::new(
                    key.clone(),
                    self.config.groq_model.clone(),
                    self.config.groq_timeout_seconds,
                    self.config.groq_max_tokens,
                    self.config.groq_min_interval_ms,
                ) {
                    Ok(p) => {
                        tracing::info!(
                            model = %self.config.groq_model,
                            max_calls_per_tick = self.config.groq_max_calls_per_tick,
                            max_calls_per_day = self.config.groq_max_calls_per_day,
                            "groq ai provider enabled"
                        );
                        let provider: Arc<dyn AIProvider> = Arc::new(
                            p.with_whisper_model(self.config.groq_whisper_model.clone())
                                .with_vision_model(self.config.groq_vision_model.clone())
                                .with_chat_model(self.config.groq_chat_model.clone()),
                        );
                        ai_provider_shared = Some(provider.clone());
                        Some(Arc::new(crate::events::processor::AiBudget::new(
                            provider,
                            self.config.groq_max_calls_per_tick,
                            self.config.groq_max_calls_per_day,
                        )))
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
            local_utc_offset_minutes: self.config.local_utc_offset_minutes,
            home_coords: self.config.home_coords(),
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

        // Ambient dashboard (optional, localhost by default).
        if self.config.enable_dashboard {
            match crate::dashboard::spawn_dashboard(
                self.config.dashboard_addr.clone(),
                self.db.clone(),
                self.shutdown_rx.clone(),
            ) {
                Ok(_) => tracing::info!(addr = %self.config.dashboard_addr, "dashboard started"),
                Err(e) => tracing::warn!(error = %e, "dashboard failed to start"),
            }
        }

        // Telegram services (optional): command polling + notification dispatcher.
        let telegram = match &self.config.telegram_bot_token {
            Some(token) if !self.config.telegram_auth.is_empty() => {
                match TelegramNotifier::new(token.clone(), self.config.telegram_auth.clone()) {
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
            let targets: Arc<Mutex<Vec<i64>>> = Arc::new(Mutex::new(self.config.telegram_auth.user_ids.clone()));
            if targets.lock().await.is_empty() && !self.config.telegram_auth.usernames.is_empty() {
                tracing::info!("telegram authorized by username only; send /start to the bot to enable push notifications this session");
            }

            let cmd_ctx = CommandCtx {
                tg: Some(tg.clone()),
                ai: ai_provider_shared.clone(),
                recorder: Arc::new(Mutex::new(None)),
                live: Arc::new(Mutex::new(None)),
                record_dir: self.config.record_dir.clone(),
                plant_dir: self.config.plant_dir.clone(),
                wol_targets: self.config.wol_targets.clone(),
                local_offset_minutes: self.config.local_utc_offset_minutes,
                inbox_dir: self.config.inbox_dir.clone(),
                home_coords: self.config.home_coords(),
                ai_max_calls_per_day: self.config.groq_max_calls_per_day,
                chat_history: Arc::new(Mutex::new(HashMap::new())),
            };

            handles.push(tokio::spawn(run_telegram_command_loop(
                tg.clone(),
                self.db.clone(),
                self.state.clone(),
                targets.clone(),
                self.shutdown_rx.clone(),
                self.config.node_name.clone(),
                cmd_ctx,
            )));
            handles.push(tokio::spawn(run_notification_dispatcher(
                tg,
                self.db.clone(),
                targets,
                self.shutdown_rx.clone(),
                self.config.enable_torch_alerts,
                self.config.enable_vibrate_alerts,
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
    torch_alerts: bool,
    vibrate_alerts: bool,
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
            tracing::debug!("pending notifications exist but no telegram delivery target is registered yet");
            continue;
        }

        for (notif_id, event) in pending {
            // Plant timelapse events carry a local file: path -> send as photo.
            let plant_file = event
                .url
                .as_deref()
                .and_then(|u| u.strip_prefix("file:"))
                .map(|s| s.to_string());
            let mut ok = true;
            let mut last_err: Option<String> = None;

            if let Some(path) = &plant_file {
                if let Ok(bytes) = tokio::fs::read(path).await {
                    for chat_id in &chat_ids {
                        if let Err(e) = tg.send_photo(*chat_id, &bytes, "timelapse.jpg", Some(&event.title)).await {
                            ok = false;
                            last_err = Some(e.to_string());
                        }
                    }
                } else {
                    ok = false;
                }
            }
            if !ok && plant_file.is_some() {
                // Fall back to a text message so the alert is never lost.
                ok = true;
                last_err = None;
                let text = crate::notifications::format::format_event_notification(&event);
                for chat_id in &chat_ids {
                    if let Err(e) = tg.send_message(*chat_id, &text).await {
                        ok = false;
                        last_err = Some(e.to_string());
                    }
                }
            } else if plant_file.is_none() {
                let text = crate::notifications::format::format_event_notification(&event);
                for chat_id in &chat_ids {
                    if let Err(e) = tg.send_message(*chat_id, &text).await {
                        ok = false;
                        last_err = Some(e.to_string());
                        tracing::error!(chat_id = *chat_id, notif_id = notif_id, error = %e, "telegram notification failed");
                    }
                }
                // Physical signals for urgent alerts (best-effort).
                if event.priority == "critical" || event.priority == "high" {
                    if torch_alerts && event.priority == "critical" {
                        crate::device::torch_alert_pattern().await;
                    }
                    if vibrate_alerts {
                        let ms = if event.priority == "critical" { 900 } else { 350 };
                        tokio::spawn(crate::device::vibrate_ms(ms));
                    }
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
    cmd_ctx: CommandCtx,
) {
    // Resume from the persisted offset so a restart doesn't redeliver the
    // last batch of updates (duplicate replies).
    let mut offset: Option<i64> = repositories::get_worker_state(&db, "telegram", "offset")
        .await
        .ok()
        .flatten()
        .and_then(|v| v.parse().ok());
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
            let from = msg.from.as_ref();
            let from_id = from.map(|u| u.id).unwrap_or(msg.chat.id);
            let from_username = from.and_then(|u| u.username.as_deref());
            let chat_id = msg.chat.id;

            if !tg.is_authorized(from_id, from_username) {
                tracing::warn!(from_id = from_id, chat_id = chat_id, "ignored unauthorized telegram command");
                let _ = tg.send_message(chat_id, "⛔ Unauthorized.").await;
                continue;
            }

            {
                let mut t = targets.lock().await;
                if !t.contains(&chat_id) {
                    t.push(chat_id);
                    tracing::info!(chat_id = chat_id, "registered telegram delivery target");
                }
            }

            // Isolate panics in command handling: one bad DB decode must not
            // kill the whole command loop (that previously killed the bot).
            let (text_c, voice_c, photos_c, doc_c) =
                (msg.text.clone(), msg.voice.clone(), msg.photo.clone(), msg.document.clone());
            let (tg_c, db_c, state_c, node_c, ctx_c) =
                (tg.clone(), db.clone(), state.clone(), node_name.clone(), cmd_ctx.clone());
            let reply: Option<String> = match tokio::spawn(async move {
                if let Some(text) = &text_c {
                    Some(handle_command_ctx(text, &node_c, &db_c, &state_c, &ctx_c, chat_id).await)
                } else if let Some(voice) = &voice_c {
                    Some(handle_voice(&tg_c, voice, &node_c, &db_c, &state_c, &ctx_c, chat_id).await)
                } else if let Some(photos) = &photos_c {
                    if !photos.is_empty() {
                        Some(handle_photo(&tg_c, photos, &node_c, &db_c, &ctx_c).await)
                    } else {
                        None
                    }
                } else if let Some(doc) = &doc_c {
                    Some(handle_document(&tg_c, doc, &db_c, &ctx_c).await)
                } else {
                    None
                }
            })
            .await
            {
                Ok(r) => r,
                Err(e) => {
                    tracing::error!(error = %e, "telegram command handling panicked (isolated)");
                    Some("⚠️ Internal error while handling that — the node is still running. It's logged; try again or /status.".to_string())
                }
            };

            if let Some(reply) = reply {
                if let Err(e) = tg.send_message(chat_id, &reply).await {
                    tracing::error!(error = %e, chat_id = chat_id, "failed to send telegram command reply");
                }
            }
        }
        if let Some(o) = offset {
            let _ = repositories::set_worker_state(&db, "telegram", "offset", &o.to_string()).await;
        }
    }
    tracing::info!("telegram command loop stopped");
}

/// Map natural voice transcripts to command strings.
pub fn voice_to_command(transcript: &str) -> String {
    let lower = transcript.trim().to_lowercase();
    let strip_word = |word: &str| -> Option<String> {
        lower
            .split_once(word)
            .map(|(_, rest)| rest.trim().trim_start_matches(|c| c == ':' || c == ' ').trim().to_string())
    };
    // Order matters: more specific phrases first.
    if lower.contains("reminders") && (lower.contains("list") || lower.contains("show") || lower.contains("upcoming")) {
        return "/reminders".into();
    }
    if lower.contains("remind") {
        return format!("/remind {transcript}");
    }
    for (word, cmd) in [
        ("pause", "/pause"),
        ("resume", "/resume"),
        ("mute", "/mute"),
        ("unmute", "/unmute"),
        ("pin", "/pin"),
        ("unpin", "/unpin"),
        ("wake", "/wake"),
    ] {
        if let Some(rest) = strip_word(word) {
            if !rest.is_empty() {
                let arg = if cmd == "/pause" || cmd == "/resume" || cmd == "/wake" {
                    rest.split_whitespace().next().unwrap_or("").to_string()
                } else {
                    rest
                };
                return format!("{cmd} {arg}");
            }
        }
    }
    if lower.contains("weekly") {
        return "/weekly".into();
    }
    if lower.contains("status") {
        return "/status".into();
    }
    if lower.contains("digest") {
        return "/digest".into();
    }
    if lower.contains("cost") || lower.contains("usage") {
        return "/cost".into();
    }
    if lower.contains("agent") {
        return "/agents".into();
    }
    if lower.contains("spend") || lower.contains("money") {
        return "/spend".into();
    }
    if lower.contains("help") {
        return "/help".into();
    }
    transcript.trim().to_string()
}

/// Transcribe-ready voice bytes: convert the downloaded note to WAV via a
/// temp file (same pipeline as /record) when ffmpeg is available; otherwise
/// upload the original (Telegram voice .ogg/opus is accepted natively).
/// Temp files are always cleaned up.
/// Daily AI budget gate for interactive paths (voice/photo/document/
/// record/chat), which bypass the event processor's AiBudget.
/// Returns Some(calls_today) when the cap is reached (0 = unlimited).
pub(crate) async fn ai_budget_exceeded(db: &DbPool, ctx: &CommandCtx) -> Option<i64> {
    if ctx.ai_max_calls_per_day == 0 {
        return None;
    }
    match repositories::count_ai_calls_today(db).await {
        Ok(today) if today as usize >= ctx.ai_max_calls_per_day => Some(today),
        _ => None,
    }
}

async fn prepare_voice_bytes(bytes: &[u8], file_name: &str, ctx: &CommandCtx) -> (Vec<u8>, String) {
    if !crate::device::command_exists("ffmpeg") {
        return (bytes.to_vec(), file_name.to_string());
    }
    let ext = std::path::Path::new(file_name)
        .extension()
        .map(|e| e.to_string_lossy().to_string())
        .unwrap_or_else(|| "ogg".to_string());
    let ts = Utc::now().timestamp();
    let tmp_path = std::path::PathBuf::from(&ctx.record_dir).join(format!("voice-{ts}.{ext}"));
    let wav_path = tmp_path.with_extension("wav");
    let converted = async {
        tokio::fs::create_dir_all(&ctx.record_dir).await.ok();
        tokio::fs::write(&tmp_path, bytes).await.ok()?;
        crate::device::convert_to_wav(&tmp_path, &wav_path).await.ok()?;
        tokio::fs::read(&wav_path).await.ok().filter(|w| !w.is_empty())
    }
    .await;
    let _ = tokio::fs::remove_file(&tmp_path).await;
    let _ = tokio::fs::remove_file(&wav_path).await;
    match converted {
        Some(wav) => (wav, "voice.wav".to_string()),
        None => (bytes.to_vec(), file_name.to_string()),
    }
}

async fn handle_voice(
    tg: &TelegramNotifier,
    voice: &crate::notifications::telegram::TgVoice,
    node_name: &str,
    db: &DbPool,
    state: &SharedAgentState,
    ctx: &CommandCtx,
    chat_id: i64,
) -> String {
    let Some(ai) = &ctx.ai else {
        return "🎙️ Voice note received, but AI is not configured (set GROQ_API_KEY to enable transcription).".into();
    };
    if let Some(today) = ai_budget_exceeded(db, ctx).await {
        return format!("🎙️ Voice note received, but the daily AI budget is exhausted ({today} calls today, resets tomorrow). Text commands like /status still work.");
    }
    let (bytes, path) = match tg.download_file(&voice.file_id).await {
        Ok(v) => v,
        Err(e) => return format!("🎙️ I couldn't download that voice note: {e}"),
    };
    let ext = std::path::Path::new(&path)
        .extension()
        .map(|e| e.to_string_lossy().to_string())
        .unwrap_or_else(|| "ogg".into());
    let file_name = format!("voice.{ext}");
    let (upload_bytes, upload_name) = prepare_voice_bytes(&bytes, &file_name, ctx).await;
    let transcript = match tokio::time::timeout(Duration::from_secs(90), ai.transcribe(&upload_bytes, &upload_name)).await {
        Ok(Ok(t)) => t,
        Ok(Err(e)) => {
            tracing::warn!(error = %e, "groq transcription failed for voice note");
            return format!("🎙️ Transcription failed: {e}");
        }
        Err(_) => {
            tracing::warn!("groq transcription timed out for voice note");
            return "🎙️ Transcription timed out.".into();
        }
    };
    let cmd = voice_to_command(&transcript);
    if cmd == transcript.trim() && !cmd.starts_with('/') {
        let answer = crate::chat::handle_chat_question(&transcript, chat_id, node_name, db, state, ctx).await;
        return format!("🎙️ Heard: \"{transcript}\"\n\n{answer}");
    }
    let inner = handle_command_ctx(&cmd, node_name, db, state, ctx, chat_id).await;
    format!("🎙️ Heard: \"{transcript}\"\n\n{inner}")
}

async fn handle_photo(
    tg: &TelegramNotifier,
    photos: &[crate::notifications::telegram::TgPhotoSize],
    _node_name: &str,
    db: &DbPool,
    ctx: &CommandCtx,
) -> String {
    let Some(ai) = &ctx.ai else {
        return "📸 Photo received, but AI is not configured (set GROQ_API_KEY + GROQ_VISION_MODEL).".into();
    };
    if let Some(today) = ai_budget_exceeded(db, ctx).await {
        return format!("📸 Photo received, but the daily AI budget is exhausted ({today} calls today, resets tomorrow).");
    }
    let Some(photo) = largest_photo(photos) else {
        return "📸 I couldn't read that photo.".into();
    };
    let (bytes, _path) = match tg.download_file(&photo.file_id).await {
        Ok(v) => v,
        Err(e) => return format!("📸 I couldn't download that photo: {e}"),
    };
    let prompt = "Extract all readable text from this image (whiteboard, notes, homework, error screenshot). \
Then list any tasks/action items, each on its own line starting with '- '. Reply in plain text, no preamble.";
    let result = match tokio::time::timeout(Duration::from_secs(90), ai.analyze_image(&bytes, "image/jpeg", prompt)).await {
        Ok(Ok(r)) => r,
        Ok(Err(e)) => {
            return format!(
                "📸 Vision analysis failed: {e}\n\nHint: the default vision model may not be available on this Groq key — set GROQ_VISION_MODEL to a vision-capable model (e.g. qwen/qwen3.8-27b)."
            )
        }
        Err(_) => return "📸 Vision analysis timed out.".into(),
    };
    let _ = repositories::record_ai_usage(db, &result.provider, &result.model, result.input_tokens, result.output_tokens).await;
    let extracted = result.text.trim().to_string();
    // Turn "- task" lines into reminders due tomorrow 09:00 local.
    let tomorrow = crate::timeutil::local_now(ctx.local_offset_minutes).date_naive() + chrono::Duration::days(1);
    let due_local = tomorrow
        .and_time(chrono::NaiveTime::from_hms_opt(9, 0, 0).unwrap())
        .and_local_timezone(timeutil::local_offset(ctx.local_offset_minutes));
    let mut created = 0usize;
    if let chrono::LocalResult::Single(due_dt) = due_local {
        let due_str = timeutil::fmt_utc_ts(&due_dt.with_timezone(&Utc));
        for line in extracted.lines() {
            let t = line.trim().trim_start_matches(['-', '*', '•']).trim().trim_start_matches("[ ]").trim();
            if !t.is_empty() && t.len() < 200 && created < 20 && is_task_line(line) {
                if repositories::create_reminder(db, t, &due_str).await.is_ok() {
                    created += 1;
                }
            }
        }
    }
    let capped: String = extracted.chars().take(1000).collect();
    let mut out = format!("📸 Extracted text:\n\n{capped}");
    if created > 0 {
        out.push_str(&format!("\n\n📌 Created {created} reminder(s) for tomorrow 09:00. See /reminders."));
    }
    out
}

fn is_task_line(line: &str) -> bool {
    let t = line.trim_start();
    t.starts_with("- ") || t.starts_with("* ") || t.starts_with('•') || t.starts_with("[ ]") || t.starts_with("- [ ]")
}

pub(crate) fn is_pdf_document(name: &str, mime: Option<&str>) -> bool {
    name.to_lowercase().ends_with(".pdf")
        || mime.map(|m| m.eq_ignore_ascii_case("application/pdf")).unwrap_or(false)
}

/// Extract text from in-memory PDF bytes via pdftotext (poppler) using a
/// temp file, cleaned up afterwards. None when poppler is missing or the
/// PDF yields no text.
async fn pdf_extract_from_bytes(bytes: &[u8], ctx: &CommandCtx) -> Option<String> {
    if !crate::device::command_exists("pdftotext") {
        return None;
    }
    let _ = tokio::fs::create_dir_all(&ctx.record_dir).await;
    let tmp_path = std::path::PathBuf::from(&ctx.record_dir)
        .join(format!("doc-{}.pdf", Utc::now().timestamp()));
    tokio::fs::write(&tmp_path, bytes).await.ok()?;
    let text = crate::device::run_cmd("pdftotext", &[tmp_path.to_string_lossy().as_ref(), "-"], 30).await;
    let _ = tokio::fs::remove_file(&tmp_path).await;
    text.filter(|t| !t.trim().is_empty())
}

async fn handle_document(
    tg: &TelegramNotifier,
    doc: &crate::notifications::telegram::TgDocument,
    db: &DbPool,
    ctx: &CommandCtx,
) -> String {
    let name = doc.file_name.clone().unwrap_or_else(|| "document".into());
    let (bytes, _path) = match tg.download_file(&doc.file_id).await {
        Ok(v) => v,
        Err(e) => return format!("📄 I couldn't download {name}: {e}"),
    };
    let is_text = doc
        .mime_type
        .as_deref()
        .map(|m| m.starts_with("text/"))
        .unwrap_or(false)
        || ["txt", "md", "log", "csv", "json"]
            .iter()
            .any(|ext| name.to_lowercase().ends_with(&format!(".{ext}")));
    let text = if is_pdf_document(&name, doc.mime_type.as_deref()) {
        match pdf_extract_from_bytes(&bytes, ctx).await {
            Some(t) => t,
            None => {
                return format!(
                    "📄 Received {name} ({} KB), but I couldn't extract its text — is poppler installed (pkg install poppler)?",
                    bytes.len() / 1024
                );
            }
        }
    } else if is_text {
        String::from_utf8_lossy(&bytes).to_string()
    } else {
        return format!(
            "📄 Received {name} ({} KB). I can summarize text files (.txt/.md/.log) and PDFs (via poppler) directly, and photos via vision.",
            bytes.len() / 1024
        );
    };
    let capped: String = text.chars().take(6000).collect();
    let ai_allowed = ctx.ai.is_some() && ai_budget_exceeded(db, ctx).await.is_none();
    if let (Some(ai), true) = (&ctx.ai, ai_allowed) {
        match ai.analyze(&format!("Summarize this document in 3-5 sentences, plain text:\n{capped}")).await {
            Ok(summary) => {
                let _ = repositories::record_ai_usage(db, "groq", "unknown", None, None).await;
                return format!("📄 {name} — summary:\n\n{}", summary.trim());
            }
            Err(e) => return format!("📄 {name} ({} KB) — AI summary failed ({e}). Preview:\n\n{}", bytes.len() / 1024, capped.chars().take(500).collect::<String>()),
        }
    }
    format!("📄 {name} ({} KB) — preview:\n\n{}", bytes.len() / 1024, capped.chars().take(600).collect::<String>())
}

pub(crate) fn parse_rule_arg(rest: &str) -> Option<(String, String)> {
    let rest = rest.trim();
    if rest.is_empty() {
        return None;
    }
    if let Some(source) = rest.strip_prefix("source:") {
        let s = source.trim().to_lowercase();
        if s.is_empty() { None } else { Some(("source".into(), s)) }
    } else {
        Some(("keyword".into(), rest.to_lowercase()))
    }
}

async fn handle_command_ctx(text: &str, node_name: &str, db: &DbPool, state: &SharedAgentState, ctx: &CommandCtx, chat_id: i64) -> String {
    let parts: Vec<&str> = text.trim().split_whitespace().collect();
    let raw_cmd = parts.first().copied().unwrap_or("").to_lowercase();
    let cmd = raw_cmd.split('@').next().unwrap_or("").trim();
    // Everything after the command token (for /remind, /mute, ...).
    let rest = text
        .trim()
        .split_once(char::is_whitespace)
        .map(|(_, r)| r.trim().to_string())
        .unwrap_or_default();

    match cmd {
        "/start" | "/help" => crate::notifications::format::HELP_TEXT.to_string(),
        "/cost" => match repositories::ai_usage_stats(db).await {
            Ok(s) => crate::notifications::format::format_cost(&s),
            Err(e) => format!("⚠️ Failed to read AI usage: {e}"),
        },
        "/digest" => match repositories::recent_events(db, 10).await {
            Ok(events) => crate::notifications::format::format_digest(&events),
            Err(e) => format!("⚠️ Failed to read events: {e}"),
        },
        "/weekly" => crate::agents::digest::build_weekly_report(db).await,
        "/status" => {
            let pending = repositories::count_pending_notifications(db).await.unwrap_or(-1);
            let health = match repositories::get_worker_state(db, "health", "snapshot").await {
                Ok(Some(json)) => {
                    serde_json::from_str::<crate::monitoring::health::HealthSnapshot>(&json).ok()
                }
                _ => None,
            };
            let map = state.lock().await;
            let workers: Vec<(String, AgentInfo)> =
                map.iter().map(|(n, i)| (n.clone(), i.clone())).collect();
            crate::notifications::format::format_status(node_name, pending, health.as_ref(), &workers)
        }
        "/agents" => {
            let map = state.lock().await;
            let workers: Vec<(String, AgentInfo)> =
                map.iter().map(|(n, i)| (n.clone(), i.clone())).collect();
            crate::notifications::format::format_agents(&workers)
        }
        "/remind" => {
            match parse_remind_args(&rest, Utc::now(), ctx.local_offset_minutes) {
                Ok((reminder_text, due)) => {
                    match repositories::create_reminder(db, &reminder_text, &timeutil::fmt_utc_ts(&due)).await {
                        Ok(id) => {
                            let local_due = due.with_timezone(&timeutil::local_offset(ctx.local_offset_minutes));
                            format!(
                                "⏰ Reminder #{id}: \"{reminder_text}\" — {}",
                                local_due.format("%a %m-%d %H:%M")
                            )
                        }
                        Err(e) => format!("⚠️ Failed to save reminder: {e}"),
                    }
                }
                Err(e) => format!("⚠️ {e}"),
            }
        }
        "/reminders" => match repositories::list_reminders(db, "pending", 20).await {
            Ok(list) => crate::notifications::format::format_reminders(&list),
            Err(e) => format!("⚠️ Failed to read reminders: {e}"),
        },
        "/cancelreminder" => {
            let Some(id_str) = parts.get(1) else {
                return "⚠️ Usage: /cancelreminder <id> (see /reminders)".to_string();
            };
            match id_str.parse::<i64>() {
                Ok(id) => match repositories::set_reminder_status(db, id, "cancelled").await {
                    Ok(true) => format!("🗑️ Reminder #{id} cancelled."),
                    Ok(false) => format!("❓ No reminder #{id} found."),
                    Err(e) => format!("⚠️ Failed to cancel: {e}"),
                },
                Err(_) => "⚠️ Reminder id must be a number (see /reminders).".to_string(),
            }
        }
        "/mute" | "/unmute" | "/pin" | "/unpin" => {
            let kind = if cmd.contains("mute") { "mute" } else { "pin" };
            let Some((match_type, pattern)) = parse_rule_arg(&rest) else {
                return format!("⚠️ Usage: {cmd} <keyword> or {cmd} source:<name>\nExample: {cmd} crypto  ·  {cmd} source:rss");
            };
            if cmd.starts_with("/un") {
                match repositories::remove_feedback_rule(db, kind, &match_type, &pattern).await {
                    Ok(true) => format!("🔊 Removed {kind} rule: {match_type}:{pattern}"),
                    Ok(false) => format!("ℹ️ No such {kind} rule: {match_type}:{pattern}"),
                    Err(e) => format!("⚠️ Failed: {e}"),
                }
            } else {
                match repositories::add_feedback_rule(db, kind, &match_type, &pattern).await {
                    Ok(true) => {
                        if kind == "mute" {
                            format!("🔇 Muted {match_type}:{pattern} — matching alerts will be stored silently.")
                        } else {
                            format!("📌 Pinned {match_type}:{pattern} — matching alerts get High priority + AI.")
                        }
                    }
                    Ok(false) => format!("ℹ️ That {kind} rule already exists: {match_type}:{pattern}"),
                    Err(e) => format!("⚠️ Failed: {e}"),
                }
            }
        }
        "/mutes" => match repositories::list_feedback_rules(db, Some("mute")).await {
            Ok(rules) => crate::notifications::format::format_rules(&rules, "mute"),
            Err(e) => format!("⚠️ Failed: {e}"),
        },
        "/pins" => match repositories::list_feedback_rules(db, Some("pin")).await {
            Ok(rules) => crate::notifications::format::format_rules(&rules, "pin"),
            Err(e) => format!("⚠️ Failed: {e}"),
        },
        "/wake" => {
            let targets = crate::device::parse_named_mac_targets(&ctx.wol_targets);
            if targets.is_empty() {
                return "⚠️ No Wake-on-LAN targets configured. Set WOL_TARGETS=name=AA:BB:CC:DD:EE:FF in .env".to_string();
            }
            let wanted = parts.get(1).map(|s| s.to_lowercase());
            let chosen = targets
                .iter()
                .find(|(name, _)| wanted.as_deref() == Some(&name.to_lowercase()))
                .or_else(|| if wanted.is_none() && targets.len() == 1 { targets.first() } else { None });
            match chosen {
                Some((name, mac)) => match crate::device::wake_on_lan(mac).await {
                    Ok(()) => format!("🚀 Wake packet sent to {name} ({mac})."),
                    Err(e) => format!("⚠️ Wake failed for {name}: {e}"),
                },
                None => {
                    let names: Vec<&str> = targets.iter().map(|(n, _)| n.as_str()).collect();
                    format!("⚠️ Usage: /wake <name>\nTargets: {}", names.join(", "))
                }
            }
        }
        "/lan" => match repositories::list_lan_devices(db, 30).await {
            Ok(devices) => crate::notifications::format::format_lan(&devices),
            Err(e) => format!("⚠️ Failed: {e}"),
        },
        "/power" => {
            let stats = repositories::sensor_stats_since(db, 7).await.unwrap_or_default();
            let new_lan = repositories::count_lan_devices_new_since(db, 7).await.unwrap_or(0);
            crate::notifications::format::format_power(&stats, new_lan)
        }
        "/spend" => {
            let t7 = repositories::transaction_totals_since(db, 7).await.unwrap_or((0.0, 0.0, 0));
            let t30 = repositories::transaction_totals_since(db, 30).await.unwrap_or((0.0, 0.0, 0));
            let recurring = repositories::recurring_merchants(db, 30, 8).await.unwrap_or_default();
            let mut out = crate::notifications::format::format_spend(t7, t30, &recurring);
            if let Ok(recent) = repositories::recent_transactions(db, 3).await {
                if !recent.is_empty() {
                    out.push_str("\n\nLatest:");
                    for tx in &recent {
                        let who = tx.merchant.clone().unwrap_or_else(|| tx.sender.clone().unwrap_or_default());
                        out.push_str(&format!("\n• {} {} {}", if tx.direction == "debit" { "−" } else { "+" }, crate::agents::sms::format_amount(tx.amount), who));
                    }
                }
            }
            out
        }
        "/chat" | "/ask" => {
            if rest.is_empty() {
                "💬 Ask me anything in plain English — e.g. \"what's new today?\", \"search my files for invoice\", \"remind me tomorrow 9am to call the bank\". You can also just type without a slash.".to_string()
            } else {
                crate::chat::handle_chat_question(&rest, chat_id, node_name, db, state, ctx).await
            }
        }
        "/snapshot" => {
            let ts = Utc::now().format("%Y%m%d-%H%M%S").to_string();
            let path = std::path::PathBuf::from(&ctx.plant_dir).join(format!("snapshot-{ts}.jpg"));
            match crate::device::capture_photo(&path).await {
                Ok(()) => {
                    // Send the picture itself (like /live), falling back to
                    // the saved-path text if Telegram/file read fails.
                    let saved_text = format!("📸 Snapshot saved: {}", path.display());
                    match (&ctx.tg, tokio::fs::read(&path).await) {
                        (Some(tg), Ok(bytes)) => {
                            match tg
                                .send_photo(chat_id, &bytes, &format!("snapshot-{ts}.jpg"), Some("📸 Snapshot"))
                                .await
                            {
                                Ok(_) => saved_text,
                                Err(e) => {
                                    tracing::warn!(error = %e, "snapshot photo send failed");
                                    format!("{saved_text} (photo send failed: {e})")
                                }
                            }
                        }
                        _ => saved_text,
                    }
                }
                Err(e) => {
                    tracing::warn!(error = %e, "snapshot capture failed");
                    format!("⚠️ Snapshot failed: {e}")
                }
            }
        }
        "/live" => {
            let action = parts.get(1).map(|s| s.to_lowercase()).unwrap_or_default();
            let Some(tg) = ctx.tg.clone() else {
                return "⚠️ Live feed unavailable (Telegram not configured).".to_string();
            };
            match action.as_str() {
                "start" => {
                    let interval_secs: u64 = parts
                        .get(2)
                        .and_then(|s| s.parse().ok())
                        .unwrap_or(5)
                        .clamp(3, 30);
                    {
                        let slot = ctx.live.lock().await;
                        if let Some(live) = slot.as_ref() {
                            return format!(
                                "🔴 Live feed already running ({} frames in {}s). Send /live stop to end it.",
                                live.frames.load(Ordering::Relaxed),
                                live.started.elapsed().as_secs()
                            );
                        }
                    }
                    let _ = tokio::fs::create_dir_all(&ctx.record_dir).await;
                    let frame_path =
                        std::path::PathBuf::from(&ctx.record_dir).join("live-frame.jpg");
                    if let Err(e) = crate::device::capture_photo(&frame_path).await {
                        tracing::warn!(error = %e, "live first-frame capture failed");
                        return format!("⚠️ Live start failed: {e}");
                    }
                    let bytes = match tokio::fs::read(&frame_path).await {
                        Ok(b) => b,
                        Err(e) => return format!("⚠️ Couldn't read captured frame: {e}"),
                    };
                    let message_id = match tg
                        .send_photo(
                            chat_id,
                            &bytes,
                            "live.jpg",
                            Some("🔴 Live camera feed — the photo updates every few seconds. Send /live stop to end."),
                        )
                        .await
                    {
                        Ok(id) => id,
                        Err(e) => return format!("⚠️ Failed to send first live frame: {e}"),
                    };
                    let (abort_tx, abort_rx) = watch::channel(false);
                    let frames = Arc::new(AtomicU64::new(1));
                    {
                        let mut slot = ctx.live.lock().await;
                        *slot = Some(LiveState {
                            started: std::time::Instant::now(),
                            frames: frames.clone(),
                            abort_tx,
                        });
                    }
                    tokio::spawn(run_live_feed(
                        tg,
                        chat_id,
                        message_id,
                        interval_secs,
                        abort_rx,
                        frame_path,
                        frames,
                    ));
                    format!(
                        "🔴 Live started (every {interval_secs}s). /live stop to end."
                    )
                }
                "stop" => {
                    let taken = {
                        let mut slot = ctx.live.lock().await;
                        slot.take()
                    };
                    match taken {
                        Some(live) => {
                            let _ = live.abort_tx.send(true);
                            format!(
                                "⏹️ Live feed stopped after {}s ({} frames sent).",
                                live.started.elapsed().as_secs(),
                                live.frames.load(Ordering::Relaxed)
                            )
                        }
                        None => "ℹ️ No live feed is running. Start one with /live start".to_string(),
                    }
                }
                _ => {
                    let slot = ctx.live.lock().await;
                    match slot.as_ref() {
                        Some(live) => format!(
                            "🔴 Live feed running: {} frames in {}s. Send /live stop to end it.",
                            live.frames.load(Ordering::Relaxed),
                            live.started.elapsed().as_secs()
                        ),
                        None => "📹 Live camera feed\n\n/live start [interval_secs 3-30] — stream camera frames into this chat\n/live stop — end the feed\n\nNeeds Termux:API camera permission + unlocked screen. Browser alternative: open the dashboard /stream page (ENABLE_DASHBOARD=true).".to_string(),
                    }
                }
            }
        }
        "/record" => {
            let action = parts.get(1).copied().unwrap_or("").to_lowercase();
            match action.as_str() {
                "start" => start_recording(ctx).await,
                "stop" => stop_recording(ctx, db).await,
                _ => "⚠️ Usage: /record start · /record stop".to_string(),
            }
        }
        "/pause" => {
            let Some(name) = parts.get(1) else {
                return "⚠️ Usage: /pause <worker>\nExample: /pause github".to_string();
            };
            set_worker_enabled(state, db, name, false).await
        }
        "/resume" => {
            let Some(name) = parts.get(1) else {
                return "⚠️ Usage: /resume <worker>\nExample: /resume github".to_string();
            };
            set_worker_enabled(state, db, name, true).await
        }
        _ => {
            if cmd.starts_with('/') {
                "❓ Unknown command. Send /help to see what's available — or just ask me in plain English.".to_string()
            } else {
                crate::chat::handle_chat_question(text.trim(), chat_id, node_name, db, state, ctx).await
            }
        }
    }
}

/// Background live-feed loop: capture → editMessageMedia, until aborted or
/// the camera/Telegram fails 10 times in a row.
async fn run_live_feed(
    tg: Arc<TelegramNotifier>,
    chat_id: i64,
    message_id: i64,
    interval_secs: u64,
    mut abort: watch::Receiver<bool>,
    frame_path: std::path::PathBuf,
    frames: Arc<AtomicU64>,
) {
    let mut failures = 0u32;
    loop {
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_secs(interval_secs)) => {}
            changed = abort.changed() => {
                if changed.is_err() || *abort.borrow() { break; }
                continue;
            }
        }
        if *abort.borrow() {
            break;
        }
        if let Err(e) = crate::device::capture_photo(&frame_path).await {
            failures += 1;
            tracing::warn!(error = %e, failures, "live frame capture failed");
            if failures >= 10 {
                let _ = tg.send_message(chat_id, "⏹️ Live feed stopped: camera unavailable for a while — is the phone screen locked?").await;
                break;
            }
            continue;
        }
        let bytes = match tokio::fs::read(&frame_path).await {
            Ok(b) => b,
            Err(_) => {
                failures += 1;
                continue;
            }
        };
        match tg.edit_message_media_photo(chat_id, message_id, &bytes, "live.jpg").await {
            Ok(()) => {
                failures = 0;
                frames.fetch_add(1, Ordering::Relaxed);
            }
            Err(e) => {
                failures += 1;
                tracing::warn!(error = %e, failures, "live frame edit failed");
                if failures >= 10 {
                    let _ = tg.send_message(chat_id, "⏹️ Live feed stopped: Telegram kept rejecting frame updates.").await;
                    break;
                }
            }
        }
    }
    let _ = tokio::fs::remove_file(&frame_path).await;
    tracing::info!(chat_id, message_id, "live feed ended");
}

async fn start_recording(ctx: &CommandCtx) -> String {
    {
        let mut slot = ctx.recorder.lock().await;
        if let Some(active) = slot.as_ref() {
            let secs = active.started.elapsed().as_secs();
            return format!("🎙️ Already recording ({secs}s). Send /record stop to finish.");
        }
        if !crate::device::command_exists("termux-microphone-record") {
            return "⚠️ Microphone recording unavailable — install Termux:API (pkg install termux-api + the Termux:API app) and grant mic permission.".to_string();
        }
        let _ = tokio::fs::create_dir_all(&ctx.record_dir).await;
        let ts = Utc::now().timestamp();
        let path = std::path::PathBuf::from(&ctx.record_dir).join(format!("recording-{ts}.m4a"));
        match tokio::process::Command::new("termux-microphone-record")
            .arg("-f")
            .arg(&path)
            .spawn()
        {
            Ok(child) => {
                *slot = Some(ActiveRecording {
                    path,
                    child,
                    started: std::time::Instant::now(),
                });
            }
            Err(e) => return format!("⚠️ Failed to start recording: {e}"),
        }
    }
    "🎙️ Recording started. Send /record stop when done — I'll transcribe + summarize it.".to_string()
}

/// Converts a recording to 16kHz mono WAV bytes for Whisper (raw
/// .m4a/AMR uploads are rejected by Groq). The WAV temp file is deleted
/// right after reading into memory. Errors carry ffmpeg's own message so
/// failures are diagnosable from Telegram/logs instead of a generic
/// file-type rejection from the Whisper endpoint.
async fn prepare_transcription_bytes(path: &std::path::Path) -> Result<(Vec<u8>, String), String> {
    if !crate::device::command_exists("ffmpeg") {
        return Err("ffmpeg not found in PATH — run: pkg install -y ffmpeg".to_string());
    }
    let wav_path = path.with_extension("wav");
    // The moov index only appears when the recorder finalizes on stop, which
    // can lag the CLI exit by seconds. Retry conversion for ~10s instead of
    // failing (or worse, uploading the raw container) on the first attempt.
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    let mut last_err: String;
    loop {
        match crate::device::convert_to_wav(path, &wav_path).await {
            Ok(()) => {
                match tokio::fs::read(&wav_path).await {
                    Ok(wav) if !wav.is_empty() => {
                        let _ = tokio::fs::remove_file(&wav_path).await;
                        return Ok((wav, "recording.wav".to_string()));
                    }
                    Ok(_) => last_err = "ffmpeg produced an empty wav".to_string(),
                    Err(e) => last_err = format!("could not read converted wav: {e}"),
                }
            }
            Err(e) => last_err = e.to_string(),
        }
        let _ = tokio::fs::remove_file(&wav_path).await;
        if std::time::Instant::now() >= deadline {
            break;
        }
        tracing::debug!(error = %last_err, "recording not finalized yet; retrying conversion");
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    Err(format!("ffmpeg conversion failed after ~10s of retries while the recording finalized: {last_err}"))
}

/// Stop termux-microphone-record properly: the spawned child is a bash
/// wrapper around a libexec client, so signals to its PID alone don't reach
/// the recorder in the Termux:API app. The wrapper's own `-q` command tells
/// the app to stop AND finalize the container (write the moov index).
/// Only if that fails do we escalate SIGINT -> SIGTERM -> SIGKILL.
async fn stop_recording_process(child: &mut tokio::process::Child) {
    let quit = tokio::time::timeout(
        Duration::from_secs(10),
        tokio::process::Command::new("termux-microphone-record").arg("-q").output(),
    )
    .await;
    if let Err(e) = &quit {
        tracing::warn!(error = %e, "termux-microphone-record -q failed/timed out; falling back to signals");
    }
    if matches!(tokio::time::timeout(Duration::from_secs(10), child.wait()).await, Ok(Ok(_))) {
        return;
    }
    tracing::warn!("recorder still running after -q; escalating to signals");
    if let Some(pid) = child.id() {
        for signal in ["-INT", "-TERM"] {
            let _ = tokio::time::timeout(
                Duration::from_secs(3),
                tokio::process::Command::new("kill")
                    .arg(signal)
                    .arg(pid.to_string())
                    .output(),
            )
            .await;
            if matches!(tokio::time::timeout(Duration::from_secs(3), child.wait()).await, Ok(Ok(_))) {
                return;
            }
            tracing::warn!(signal, "recorder did not exit; escalating stop signal");
        }
    }
    let _ = child.kill().await;
    let _ = child.wait().await;
}

async fn stop_recording(ctx: &CommandCtx, db: &DbPool) -> String {
    let active = {
        let mut slot = ctx.recorder.lock().await;
        slot.take()
    };
    let Some(mut active) = active else {
        return "ℹ️ Not recording. Send /record start first.".to_string();
    };
    let secs = active.started.elapsed().as_secs();
    stop_recording_process(&mut active.child).await;
    // The API app may keep finalizing the file after the CLI exits — wait
    // for the size to stabilize before reading/converting.
    crate::device::wait_file_stable(&active.path, 15).await;

    let bytes = match tokio::fs::read(&active.path).await {
        Ok(b) if !b.is_empty() => b,
        _ => return format!("⚠️ Recording file is empty/missing at {}. Did the mic permission get denied?", active.path.display()),
    };
    let Some(ai) = &ctx.ai else {
        return format!(
            "🎙️ Recording stopped ({secs}s) and saved to {} ({} KB). Configure GROQ_API_KEY to get automatic transcription.",
            active.path.display(),
            bytes.len() / 1024
        );
    };
    if let Some(today) = ai_budget_exceeded(db, ctx).await {
        return format!(
            "🎙️ Recording stopped ({secs}s) and saved to {} ({} KB). Daily AI budget exhausted ({today} calls) — transcription skipped; the audio file is kept.",
            active.path.display(),
            bytes.len() / 1024
        );
    }
    // Whisper rejects raw .m4a/AMR uploads ("invalid file type"); transcode
    // to WAV via ffmpeg and surface ffmpeg's own error on failure.
    let (upload_bytes, upload_name) = match prepare_transcription_bytes(&active.path).await {
        Ok(v) => v,
        Err(conv_err) => {
            let brand = crate::device::container_brand(&bytes).unwrap_or_else(|| "unknown".to_string());
            tracing::warn!(error = %conv_err, brand = %brand, "recording conversion failed");
            return format!(
                "⚠️ Couldn't convert the recording for transcription ({conv_err}; container brand: {brand}).\nAudio kept at {} ({} KB).",
                active.path.display(),
                bytes.len() / 1024
            );
        }
    };
    let transcript = match tokio::time::timeout(Duration::from_secs(120), ai.transcribe(&upload_bytes, &upload_name)).await {
        Ok(Ok(t)) => t,
        Ok(Err(e)) => {
            tracing::warn!(error = %e, "groq transcription failed for recording");
            return format!("⚠️ Transcription failed: {e}\nAudio kept at {} ({} KB).", active.path.display(), bytes.len() / 1024);
        }
        Err(_) => {
            tracing::warn!("groq transcription timed out for recording");
            return format!("⚠️ Transcription timed out. Audio kept at {}.", active.path.display());
        }
    };
    let _ = tokio::fs::remove_file(&active.path).await; // privacy: delete after transcription
    let capped_transcript: String = transcript.chars().take(6000).collect();
    let summary = if ai_budget_exceeded(db, ctx).await.is_some() {
        "(summary skipped — daily AI budget reached)".to_string()
    } else {
        match ai.analyze_detailed(&format!("Summarize these meeting/class notes. Give a 3-5 sentence summary, then 'Action items:' with one '- ...' line per item. Plain text:\n{capped_transcript}")).await {
            Ok(r) => {
                let _ = repositories::record_ai_usage(db, &r.provider, &r.model, r.input_tokens, r.output_tokens).await;
                crate::events::processor::parse_ai_output(&r.text).summary
            }
            Err(e) => format!("(summary failed: {e})"),
        }
    };
    let summary_capped: String = summary.chars().take(500).collect();
    let transcript_preview: String = transcript.chars().take(500).collect();
    format!(
        "🎤 Recording ({secs}s) — audio deleted\n\n{summary_capped}\n\n📝 {transcript_preview}…"
    )
}

pub(crate) async fn set_worker_enabled(state: &SharedAgentState, db: &DbPool, name: &str, enabled: bool) -> String {
    let mut map = state.lock().await;
    let Some(info) = map.get_mut(name) else {
        return format!("❓ Unknown worker: {name}. Send /agents to list workers.");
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
        format!("▶️ Worker '{name}' resumed.")
    } else {
        format!("⏸️ Worker '{name}' paused.")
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn voice_mapping() {
        assert_eq!(voice_to_command("pause jobs"), "/pause jobs");
        assert_eq!(voice_to_command("Please resume RSS"), "/resume rss");
        assert!(voice_to_command("remind me tomorrow 9am to submit the form").starts_with("/remind"));
        assert_eq!(voice_to_command("what is the status"), "/status");
        assert_eq!(voice_to_command("show me the weekly report"), "/weekly");
        assert_eq!(voice_to_command("how much AI cost"), "/cost");
        assert_eq!(voice_to_command("wake pc"), "/wake pc");
        assert_eq!(voice_to_command("list my reminders"), "/reminders");
        assert_eq!(voice_to_command("some random sentence"), "some random sentence");
    }

    #[test]
    fn pdf_document_detection() {
        assert!(is_pdf_document("Report.PDF", None));
        assert!(is_pdf_document("report", Some("application/pdf")));
        assert!(!is_pdf_document("notes.txt", Some("text/plain")));
        assert!(!is_pdf_document("archive.zip", None));
    }

    #[test]
    fn rule_arg_parsing() {
        assert_eq!(parse_rule_arg("source:RSS"), Some(("source".into(), "rss".into())));
        assert_eq!(parse_rule_arg("Crypto News"), Some(("keyword".into(), "crypto news".into())));
        assert_eq!(parse_rule_arg("  "), None);
        assert!(is_task_line("- submit form"));
        assert!(!is_task_line("just a paragraph"));
    }
}
