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
    pub groq_whisper_model: String,
    pub groq_vision_model: Option<String>,
    pub groq_chat_model: Option<String>,
    pub groq_timeout_seconds: u64,
    pub groq_max_tokens: u32,
    pub groq_min_interval_ms: u64,
    pub groq_max_calls_per_tick: usize,
    pub groq_max_calls_per_day: usize,

    pub github_token: Option<String>,
    pub github_repos: Vec<String>,
    pub github_max_releases_per_poll: usize,
    pub github_watch_issues: bool,
    pub github_watch_prs: bool,
    pub github_watch_ci: bool,

    pub rss_feeds: Vec<String>,
    pub rss_max_items_per_feed: usize,
    pub rss_keywords: Vec<String>,
    pub rss_exclude_keywords: Vec<String>,

    pub job_sources: Vec<String>,
    pub job_keywords: Vec<String>,
    pub job_exclude_keywords: Vec<String>,
    pub job_locations: Vec<String>,
    pub job_max_per_poll: usize,
    pub job_skills: Vec<String>,
    pub job_min_score: u8,

    pub interval_github_seconds: u64,
    pub interval_rss_seconds: u64,
    pub interval_jobs_seconds: u64,
    pub interval_health_seconds: u64,

    // --- Automation backlog (Tier S/A/B) ---
    pub enable_sentinel: bool,
    pub interval_sentinel_seconds: u64,
    pub router_ip: Option<String>,
    pub enable_smoke_listener: bool,

    pub enable_reminders: bool,
    pub interval_reminders_seconds: u64,
    pub enable_digest: bool,
    pub interval_digest_seconds: u64,
    pub digest_hour_local: u32,
    pub enable_weekly: bool,
    pub interval_weekly_seconds: u64,
    pub weekly_weekday_local: u32, // 0=Sunday .. 6=Saturday
    pub local_utc_offset_minutes: i32,
    pub enable_tts_briefing: bool,
    pub home_wifi_ssid: Option<String>,

    pub enable_weather: bool,
    pub interval_weather_seconds: u64,
    pub home_latitude: Option<f64>,
    pub home_longitude: Option<f64>,
    pub weather_rain_prob_threshold: f64,
    pub weather_aqi_threshold: f64,

    pub enable_registries: bool,
    pub interval_registries_seconds: u64,
    pub crates_packages: Vec<String>,
    pub npm_packages: Vec<String>,

    pub enable_calendar: bool,
    pub interval_calendar_seconds: u64,
    pub calendar_ics_url: Option<String>,

    pub enable_uptime: bool,
    pub interval_uptime_seconds: u64,
    pub uptime_targets: Vec<String>, // "name=url" entries

    pub enable_certs: bool,
    pub interval_certs_seconds: u64,
    pub cert_domains: Vec<String>,

    pub enable_webwatch: bool,
    pub interval_webwatch_seconds: u64,
    pub webwatch_urls: Vec<String>,

    pub enable_inbox: bool,
    pub interval_inbox_seconds: u64,
    pub inbox_dir: Option<String>,
    pub inbox_seed_baseline: bool,

    pub enable_sms: bool,
    pub interval_sms_seconds: u64,
    pub sms_limit: usize,
    pub sms_redact_otp: bool,
    pub enable_money_tracker: bool,

    pub enable_location: bool,
    pub interval_location_seconds: u64,
    pub home_radius_meters: f64,

    pub wol_targets: Vec<String>, // "name=AA:BB:..." entries

    pub enable_sky: bool,
    pub interval_sky_seconds: u64,
    pub iss_radius_km: f64,
    pub quake_radius_km: f64,
    pub quake_min_magnitude: f64,

    pub enable_plant: bool,
    pub interval_plant_seconds: u64,
    pub plant_photo_hour_local: u32,
    pub plant_dir: String,

    pub enable_noise: bool,
    pub interval_noise_seconds: u64,
    pub noise_threshold_db: f64,

    pub enable_dashboard: bool,
    pub dashboard_addr: String,
    pub enable_torch_alerts: bool,
    pub enable_vibrate_alerts: bool,
    pub record_dir: String,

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
            groq_whisper_model: get("GROQ_WHISPER_MODEL", "whisper-large-v3-turbo"),
            groq_vision_model: opt("GROQ_VISION_MODEL"),
            groq_chat_model: opt("GROQ_CHAT_MODEL"),
            groq_timeout_seconds: parse("GROQ_TIMEOUT_SECONDS", 20)?,
            groq_max_tokens: parse("GROQ_MAX_TOKENS", 384)?,
            groq_min_interval_ms: parse("GROQ_MIN_INTERVAL_MS", 15000)?,
            groq_max_calls_per_tick: parse("GROQ_MAX_CALLS_PER_TICK", 5usize)?,
            groq_max_calls_per_day: parse("GROQ_MAX_CALLS_PER_DAY", 100usize)?,

            github_token: opt("GITHUB_TOKEN"),
            github_repos: parse_csv("GITHUB_REPOS"),
            github_max_releases_per_poll: parse("GITHUB_MAX_RELEASES_PER_POLL", 5usize)?,
            github_watch_issues: parse("GITHUB_WATCH_ISSUES", false)?,
            github_watch_prs: parse("GITHUB_WATCH_PRS", false)?,
            github_watch_ci: parse("GITHUB_WATCH_CI", false)?,

            rss_feeds: parse_csv("RSS_FEEDS"),
            rss_max_items_per_feed: parse("RSS_MAX_ITEMS_PER_FEED", 20usize)?,
            rss_keywords: parse_csv("RSS_KEYWORDS"),
            rss_exclude_keywords: parse_csv("RSS_EXCLUDE_KEYWORDS"),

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
            job_skills: parse_csv("JOB_SKILLS"),
            job_min_score: parse("JOB_MIN_SCORE", 0u8)?,

            interval_github_seconds: parse("INTERVAL_GITHUB_SECONDS", 1800)?,
            interval_rss_seconds: parse("INTERVAL_RSS_SECONDS", 3600)?,
            interval_jobs_seconds: parse("INTERVAL_JOBS_SECONDS", 3600)?,
            interval_health_seconds: parse("INTERVAL_HEALTH_SECONDS", 300)?,

            enable_sentinel: parse("ENABLE_SENTINEL", false)?,
            interval_sentinel_seconds: parse("INTERVAL_SENTINEL_SECONDS", 60)?,
            router_ip: opt("ROUTER_IP"),
            enable_smoke_listener: parse("ENABLE_SMOKE_LISTENER", false)?,

            enable_reminders: parse("ENABLE_REMINDERS", true)?,
            interval_reminders_seconds: parse("INTERVAL_REMINDERS_SECONDS", 60)?,
            enable_digest: parse("ENABLE_DIGEST", false)?,
            interval_digest_seconds: parse("INTERVAL_DIGEST_SECONDS", 60)?,
            digest_hour_local: parse("DIGEST_HOUR_LOCAL", 8u32)?,
            enable_weekly: parse("ENABLE_WEEKLY_REPORT", false)?,
            interval_weekly_seconds: parse("INTERVAL_WEEKLY_SECONDS", 300)?,
            weekly_weekday_local: parse("WEEKLY_WEEKDAY_LOCAL", 1u32)?,
            local_utc_offset_minutes: parse("LOCAL_UTC_OFFSET_MINUTES", 330i32)?,
            enable_tts_briefing: parse("ENABLE_TTS_BRIEFING", false)?,
            home_wifi_ssid: opt("HOME_WIFI_SSID"),

            enable_weather: parse("ENABLE_WEATHER", false)?,
            interval_weather_seconds: parse("INTERVAL_WEATHER_SECONDS", 21600)?,
            home_latitude: opt_f64("HOME_LATITUDE"),
            home_longitude: opt_f64("HOME_LONGITUDE"),
            weather_rain_prob_threshold: opt_f64("WEATHER_RAIN_PROB_THRESHOLD").unwrap_or(70.0),
            weather_aqi_threshold: opt_f64("WEATHER_AQI_THRESHOLD").unwrap_or(150.0),

            enable_registries: parse("ENABLE_REGISTRIES", false)?,
            interval_registries_seconds: parse("INTERVAL_REGISTRIES_SECONDS", 21600)?,
            crates_packages: parse_csv("CRATES_PACKAGES"),
            npm_packages: parse_csv("NPM_PACKAGES"),

            enable_calendar: parse("ENABLE_CALENDAR", false)?,
            interval_calendar_seconds: parse("INTERVAL_CALENDAR_SECONDS", 1800)?,
            calendar_ics_url: opt("CALENDAR_ICS_URL"),

            enable_uptime: parse("ENABLE_UPTIME", false)?,
            interval_uptime_seconds: parse("INTERVAL_UPTIME_SECONDS", 300)?,
            uptime_targets: parse_csv_semi("UPTIME_TARGETS"),

            enable_certs: parse("ENABLE_CERT_WATCHER", false)?,
            interval_certs_seconds: parse("INTERVAL_CERTS_SECONDS", 86400)?,
            cert_domains: parse_csv("CERT_DOMAINS"),

            enable_webwatch: parse("ENABLE_WEBWATCH", false)?,
            interval_webwatch_seconds: parse("INTERVAL_WEBWATCH_SECONDS", 3600)?,
            webwatch_urls: parse_csv("WEBWATCH_URLS"),

            enable_inbox: parse("ENABLE_INBOX", false)?,
            interval_inbox_seconds: parse("INTERVAL_INBOX_SECONDS", 300)?,
            inbox_dir: opt("INBOX_DIR"),
            inbox_seed_baseline: parse("INBOX_SEED_BASELINE", true)?,

            enable_sms: parse("ENABLE_SMS", false)?,
            interval_sms_seconds: parse("INTERVAL_SMS_SECONDS", 300)?,
            sms_limit: parse("SMS_LIMIT", 20usize)?,
            sms_redact_otp: parse("SMS_REDACT_OTP", true)?,
            enable_money_tracker: parse("ENABLE_MONEY_TRACKER", false)?,

            enable_location: parse("ENABLE_LOCATION", false)?,
            interval_location_seconds: parse("INTERVAL_LOCATION_SECONDS", 900)?,
            home_radius_meters: opt_f64("HOME_RADIUS_METERS").unwrap_or(500.0),

            wol_targets: parse_csv_semi("WOL_TARGETS"),

            enable_sky: parse("ENABLE_SKY", false)?,
            interval_sky_seconds: parse("INTERVAL_SKY_SECONDS", 300)?,
            iss_radius_km: opt_f64("ISS_RADIUS_KM").unwrap_or(1000.0),
            quake_radius_km: opt_f64("QUAKE_RADIUS_KM").unwrap_or(500.0),
            quake_min_magnitude: opt_f64("QUAKE_MIN_MAGNITUDE").unwrap_or(4.5),

            enable_plant: parse("ENABLE_PLANT_TIMELAPSE", false)?,
            interval_plant_seconds: parse("INTERVAL_PLANT_SECONDS", 3600)?,
            plant_photo_hour_local: parse("PLANT_PHOTO_HOUR_LOCAL", 9u32)?,
            plant_dir: get("PLANT_DIR", "data/photos"),

            enable_noise: parse("ENABLE_NOISE_DIARY", false)?,
            interval_noise_seconds: parse("INTERVAL_NOISE_SECONDS", 3600)?,
            // dBFS (negative): ffmpeg mean_volume / RMS levels are <= 0.
            noise_threshold_db: opt_f64("NOISE_THRESHOLD_DB").unwrap_or(-18.0),

            enable_dashboard: parse("ENABLE_DASHBOARD", false)?,
            dashboard_addr: get("DASHBOARD_ADDR", "127.0.0.1:8080"),
            enable_torch_alerts: parse("ENABLE_TORCH_ALERTS", false)?,
            enable_vibrate_alerts: parse("ENABLE_VIBRATE_ALERTS", false)?,
            record_dir: get("RECORD_DIR", "data/recordings"),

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

    /// Home coordinates: explicit config wins.
    pub fn home_coords(&self) -> Option<(f64, f64)> {
        match (self.home_latitude, self.home_longitude) {
            (Some(lat), Some(lon)) => Some((lat, lon)),
            _ => None,
        }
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

fn opt_f64(key: &str) -> Option<f64> {
    opt(key).and_then(|v| v.parse::<f64>().ok())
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

/// Like parse_csv but entries may contain '=' (name=url pairs): split on ';'
/// primarily, falling back to ',' when no ';' is present.
fn parse_csv_semi(key: &str) -> Vec<String> {
    let raw = env::var(key).unwrap_or_default();
    let sep = if raw.contains(';') { ';' } else { ',' };
    raw.split(sep)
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
