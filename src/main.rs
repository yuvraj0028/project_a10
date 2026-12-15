mod agents;
mod ai;
mod chat;
mod config;
mod dashboard;
mod device;
mod engine;
mod events;
mod models;
mod monitoring;
mod notifications;
mod scheduler;
mod storage;
mod timeutil;

use anyhow::Result;
use config::Config;
use engine::Engine;
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> Result<()> {
    let config = Config::from_env()?;
    init_tracing(&config.log_level);

    tracing::info!(
        node = %config.node_name,
        db = %config.db_path.display(),
        telegram_configured = config.telegram_configured(),
        groq_configured = config.groq_configured(),
        "starting a10-node"
    );

    config::ensure_parent_dir(&config.db_path)?;
    std::fs::create_dir_all("logs").ok();

    let db = storage::sqlite::connect(&config.db_path).await?;
    storage::sqlite::migrate(&db).await?;
    match storage::sqlite::check_integrity(&db).await {
        Ok(true) => tracing::info!("database integrity ok"),
        Ok(false) => {
            tracing::error!("database integrity check FAILED at startup (see health agent /status)")
        }
        Err(e) => tracing::warn!(error = %e, "database integrity check could not run at startup"),
    }
    tracing::info!("database ready");

    let engine = Engine::new(config, db);
    engine.run().await
}

fn init_tracing(log_level: &str) {
    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new(format!("a10_node={log_level},info")));

    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .compact()
        .init();
}
