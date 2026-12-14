use anyhow::{Context, Result};
use std::env;
use std::path::PathBuf;

#[derive(Debug, Clone, Default)]
pub struct TelegramAuth {
    pub user_ids: Vec<i64>,
    pub usernames: Vec<String>, // normalized, without '@'
}

impl TelegramAuth {
    pub fn is_empty(&self) -> bool {
        self.user_ids.is_empty() && self.usernames.is_empty()
    }

    pub fn allows(&self, user_id: i64, username: Option<&str>) -> bool {
        if self.user_ids.contains(&user_id) {
            return true;
        }
        if let Some(u) = username {
            let norm = normalize_username(u);
            if !norm.is_empty() && self.usernames.iter().any(|a| a == &norm) {
                return true;
            }
        }
        false
    }
}

fn normalize_username(s: &str) -> String {
    s.trim().trim_start_matches('@').to_lowercase()
}

#[derive(Debug, Clone)]
pub struct Config {
    pub node_name: String,
    pub log_level: String,
    pub db_path: PathBuf,
    pub http_timeout_seconds: u64,
    pub retention_days: u64,

    pub telegram_bot_token: Option<String>,
    pub telegram_auth: TelegramAuth,

    pub groq_api_key: Option<String>,
    pub groq_model: String,
    pub groq_timeout_seconds: u64,
    pub groq_max_tokens: u32,
    pub groq_min_interval_ms: u64,
    pub groq_max_calls_per_tick: usize,
    pub groq_max_calls_per_day: usize,

    pub github_token: Option<String>,
    pub github_repos: Vec<String>,
    pub github_max_releases_per_poll: usize,

    pub rss_feeds: Vec<String>,
    pub rss_max_items_per_feed: usize,

    pub job_sources: Vec<String>,
    pub job_keywords: Vec<String>,
    pub job_exclude_keywords: Vec<String>,
    pub job_locations: Vec<String>,
    pub job_max_per_poll: usize,

    pub interval_github_seconds: u64,
    pub interval_rss_seconds: u64,
    pub interval_jobs_seconds: u64,
    pub interval_health_seconds: u64,

    pub enable_github: bool,
    pub enable_rss: bool,
    pub enable_jobs: bool,
    pub enable_health: bool,
    pub enable_ai: bool,
}

impl Config {
    pub fn from_env() -> Result<Self> {
        // Load .env if present; missing file is fine (Termux/system env may be used).
        let _ = dotenvy::dotenv();

        Ok(Self {
            node_name: get("A10_NODE_NAME", "a10"),
            log_level: get("A10_LOG_LEVEL", "info"),
            db_path: PathBuf::from(get("A10_DB_PATH", "data/a10.db")),
            http_timeout_seconds: parse("A10_HTTP_TIMEOUT_SECONDS", 20)?,
            retention_days: parse("A10_RETENTION_DAYS", 90)?,

            telegram_bot_token: opt("TELEGRAM_BOT_TOKEN"),
            telegram_auth: parse_telegram_auth("TELEGRAM_AUTHORIZED_USERS"),

            groq_api_key: opt("GROQ_API_KEY"),
            groq_model: get("GROQ_MODEL", "allam-2-7b"),
            groq_timeout_seconds: parse("GROQ_TIMEOUT_SECONDS", 20)?,
            groq_max_tokens: parse("GROQ_MAX_TOKENS", 384)?,
            groq_min_interval_ms: parse("GROQ_MIN_INTERVAL_MS", 15000)?,
            groq_max_calls_per_tick: parse("GROQ_MAX_CALLS_PER_TICK", 5usize)?,
            groq_max_calls_per_day: parse("GROQ_MAX_CALLS_PER_DAY", 100usize)?,

            github_token: opt("GITHUB_TOKEN"),
            github_repos: parse_csv("GITHUB_REPOS"),
            github_max_releases_per_poll: parse("GITHUB_MAX_RELEASES_PER_POLL", 5usize)?,

            rss_feeds: parse_csv("RSS_FEEDS"),
            rss_max_items_per_feed: parse("RSS_MAX_ITEMS_PER_FEED", 20usize)?,

            job_sources: {
                let v = parse_csv("JOB_SOURCES");
                if v.is_empty() {
                    vec!["remoteok".into(), "arbeitnow".into(), "remotive".into()]
                } else {
                    v.into_iter().map(|s| s.to_lowercase()).collect()
                }
            },
            job_keywords: parse_csv("JOB_KEYWORDS"),
            job_exclude_keywords: parse_csv("JOB_EXCLUDE_KEYWORDS"),
            job_locations: parse_csv("JOB_LOCATIONS"),
            job_max_per_poll: parse("JOB_MAX_PER_POLL", 10usize)?,

            interval_github_seconds: parse("INTERVAL_GITHUB_SECONDS", 1800)?,
            interval_rss_seconds: parse("INTERVAL_RSS_SECONDS", 3600)?,
            interval_jobs_seconds: parse("INTERVAL_JOBS_SECONDS", 3600)?,
            interval_health_seconds: parse("INTERVAL_HEALTH_SECONDS", 300)?,

            enable_github: parse("ENABLE_GITHUB", true)?,
            enable_rss: parse("ENABLE_RSS", true)?,
            enable_jobs: parse("ENABLE_JOBS", false)?,
            enable_health: parse("ENABLE_HEALTH", true)?,
            enable_ai: parse("ENABLE_AI", true)?,
        })
    }

    pub fn telegram_configured(&self) -> bool {
        self.telegram_bot_token.is_some() && !self.telegram_auth.is_empty()
    }

    pub fn groq_configured(&self) -> bool {
        self.groq_api_key.is_some()
    }
}

fn get(key: &str, default: &str) -> String {
    env::var(key).unwrap_or_else(|_| default.to_string())
}

fn opt(key: &str) -> Option<String> {
    env::var(key).ok().and_then(|v| {
        let t = v.trim().to_string();
        if t.is_empty() { None } else { Some(t) }
    })
}

fn parse<T: std::str::FromStr>(key: &str, default: T) -> Result<T>
where
    T::Err: std::fmt::Display,
{
    match env::var(key) {
        Ok(v) if !v.trim().is_empty() => v
            .trim()
            .parse::<T>()
            .map_err(|e| anyhow::anyhow!("invalid {key}={v:?}: {e}")),
        _ => Ok(default),
    }
}

fn parse_csv(key: &str) -> Vec<String> {
    env::var(key)
        .unwrap_or_default()
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

fn parse_telegram_auth(key: &str) -> TelegramAuth {
    let mut auth = TelegramAuth::default();
    for raw in env::var(key).unwrap_or_default().split(',') {
        let t = raw.trim();
        if t.is_empty() {
            continue;
        }
        if let Ok(id) = t.parse::<i64>() {
            auth.user_ids.push(id);
        } else {
            let name = normalize_username(t);
            if !name.is_empty() {
                auth.usernames.push(name);
            }
        }
    }
    auth
}

#[cfg(test)]
mod tests {
    use super::TelegramAuth;

    #[test]
    fn allows_by_id_or_username() {
        let auth = TelegramAuth {
            user_ids: vec![123],
            usernames: vec!["someuser".to_string()],
        };
        assert!(auth.allows(123, None));
        assert!(auth.allows(999, Some("SomeUser")));
        assert!(auth.allows(999, Some("@someuser")));
        assert!(!auth.allows(999, Some("other")));
        assert!(!auth.allows(999, None));
    }
}

pub fn ensure_parent_dir(path: &std::path::Path) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("failed to create directory {}", parent.display()))?;
    }
    Ok(())
}
