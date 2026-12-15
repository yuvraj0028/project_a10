use crate::agents::{AgentContext, Worker};
use crate::events::processor::{process_event, AiBudget};
use crate::models::agent::{AgentInfo, AgentStatus};
use crate::storage::repositories;
use crate::storage::sqlite::DbPool;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Mutex;
use tokio::time::{self, MissedTickBehavior};

pub type SharedAgentState = Arc<Mutex<HashMap<String, AgentInfo>>>;

pub fn spawn_worker(
    worker: Arc<dyn Worker>,
    ctx: AgentContext,
    state: SharedAgentState,
    db: DbPool,
    ai: Option<Arc<AiBudget>>,
    mut shutdown: tokio::sync::watch::Receiver<bool>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let name = worker.name().to_string();
        let mut interval = time::interval(Duration::from_secs(worker.interval_seconds().max(5)));
        interval.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let mut consecutive_errors: u32 = 0;

        loop {
            // Wait for next scheduled tick (first tick fires immediately) or shutdown.
            tokio::select! {
                _ = interval.tick() => {}
                changed = shutdown.changed() => {
                    if changed.is_err() || *shutdown.borrow() {
                        tracing::info!(worker = %name, "worker stopping (shutdown)");
                        break;
                    }
                    continue;
                }
            }

            if *shutdown.borrow() {
                tracing::info!(worker = %name, "worker stopping (shutdown)");
                break;
            }

            // Overlap/enable guard.
            {
                let mut map = state.lock().await;
                let entry = map.entry(name.clone()).or_insert_with(|| {
                    AgentInfo::new(name.clone(), worker.enabled(), worker.interval_seconds())
                });
                if !worker.enabled() || !entry.enabled {
                    entry.last_status = AgentStatus::Paused;
                    let _ = repositories::upsert_agent_state(&db, entry).await;
                    continue;
                }
                if entry.last_status == AgentStatus::Running {
                    tracing::warn!(worker = %name, "skipping tick: previous run still in progress");
                    continue;
                }
                entry.last_status = AgentStatus::Running;
                entry.last_error = None;
                let _ = repositories::upsert_agent_state(&db, entry).await;
            }

            let started = std::time::Instant::now();
            // Isolate panics: a tick that panics (e.g. a sqlx decode mismatch)
            // must not kill this worker's loop permanently. Run it as a task
            // and convert a JoinError into the normal error/backoff path.
            let (worker_c, ctx_c) = (worker.clone(), ctx.clone());
            let result = match tokio::spawn(async move { worker_c.tick(&ctx_c).await }).await {
                Ok(r) => r,
                Err(e) => Err(anyhow::anyhow!("worker tick panicked: {e}")),
            };
            let elapsed_ms = started.elapsed().as_millis() as i64;

            let mut map = state.lock().await;
            let entry = map.entry(name.clone()).or_insert_with(|| {
                AgentInfo::new(name.clone(), worker.enabled(), worker.interval_seconds())
            });
            entry.last_execution = Some(chrono::Utc::now());

            match result {
                Ok(events) => {
                    let count = events.len() as i64;
                    entry.last_status = AgentStatus::Idle;
                    let info_snapshot = entry.clone();
                    drop(map);

                    let _ = repositories::upsert_agent_state(&db, &info_snapshot).await;
                    let _ =
                        repositories::record_execution_log(&db, &name, "ok", elapsed_ms, count, None)
                            .await;

                    consecutive_errors = 0;
                    tracing::info!(worker = %name, events = count, elapsed_ms = elapsed_ms, "tick complete");
                    if let Some(budget) = &ai {
                        budget.reset_tick().await;
                    }
                    for event in events {
                        // Same isolation for the event pipeline.
                        let (db_c, ai_c) = (db.clone(), ai.clone());
                        let processed = tokio::spawn(async move { process_event(&db_c, event, &ai_c).await }).await;
                        match processed {
                            Ok(Ok(())) => {}
                            Ok(Err(e)) => {
                                tracing::error!(worker = %name, error = %e, "event processing failed");
                            }
                            Err(e) => {
                                tracing::error!(worker = %name, error = %e, "event processing panicked");
                            }
                        }
                    }
                }
                Err(e) => {
                    let msg = e.to_string();
                    entry.last_status = AgentStatus::Error;
                    entry.last_error = Some(msg.clone());
                    let info_snapshot = entry.clone();
                    drop(map);

                    let _ = repositories::upsert_agent_state(&db, &info_snapshot).await;
                    let _ = repositories::record_execution_log(
                        &db,
                        &name,
                        "error",
                        elapsed_ms,
                        0,
                        Some(&msg),
                    )
                    .await;
                    tracing::error!(worker = %name, error = %msg, elapsed_ms = elapsed_ms, "tick failed");
                    consecutive_errors += 1;
                    let shift = (consecutive_errors - 1).min(4);
                    let backoff_secs = (15u64 << shift).min(300);
                    tracing::warn!(worker = %name, backoff_seconds = backoff_secs, consecutive_errors = consecutive_errors, "backing off before next tick");
                    tokio::select! {
                        _ = tokio::time::sleep(Duration::from_secs(backoff_secs)) => {}
                        changed = shutdown.changed() => {
                            if changed.is_err() || *shutdown.borrow() {
                                break;
                            }
                        }
                    }
                }
            }
        }
    })
}
