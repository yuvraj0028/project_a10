use anyhow::{Context, Result};
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use sqlx::SqlitePool;
use std::path::Path;
use std::str::FromStr;

pub type DbPool = SqlitePool;

pub async fn connect(db_path: &Path) -> Result<DbPool> {
    if let Some(parent) = db_path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("failed to create db dir {}", parent.display()))?;
    }

    let db_url = format!("sqlite://{}", db_path.display());
    let opts = SqliteConnectOptions::from_str(&db_url)
        .with_context(|| format!("invalid sqlite path {}", db_path.display()))?
        .create_if_missing(true)
        .journal_mode(sqlx::sqlite::SqliteJournalMode::Wal)
        .synchronous(sqlx::sqlite::SqliteSynchronous::Normal)
        .foreign_keys(true)
        .busy_timeout(std::time::Duration::from_secs(5));

    let pool = SqlitePoolOptions::new()
        .max_connections(5)
        .connect_with(opts)
        .await
        .context("failed to connect to sqlite")?;

    Ok(pool)
}

pub async fn migrate(pool: &DbPool) -> Result<()> {
    sqlx::migrate!("./migrations")
        .run(pool)
        .await
        .context("failed to run sqlite migrations")?;
    Ok(())
}

/// Quick integrity check at startup. Returns Ok(true) when SQLite reports "ok".
/// Failures are logged by the caller, not fatal: the node should still try to run
/// (health agent will surface DB problems), but operators get an early warning.
pub async fn check_integrity(pool: &DbPool) -> Result<bool> {
    use sqlx::Row;
    let row = sqlx::query("PRAGMA integrity_check")
        .fetch_one(pool)
        .await
        .context("integrity_check query failed")?;
    let first_col: String = row.get(0);
    Ok(first_col.eq_ignore_ascii_case("ok"))
}
