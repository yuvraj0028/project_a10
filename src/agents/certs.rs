//! TLS certificate expiry watcher (30d / 7d / 1d buckets).
//! Uses `openssl s_client` when present (Termux: `pkg install openssl`).

use crate::agents::{AgentContext, Worker};
use crate::models::event::{Event, Priority};
use crate::storage::repositories;
use anyhow::Result;
use async_trait::async_trait;
use chrono::Utc;
use std::time::Duration;

pub struct CertAgent {
    pub enabled: bool,
    pub interval_seconds: u64,
    pub domains: Vec<String>, // host or host:port
}

/// Alert bucket for a cert with `days_left` remaining.
pub fn cert_bucket(days_left: i64) -> Option<&'static str> {
    if days_left <= 1 {
        Some("1d")
    } else if days_left <= 7 {
        Some("7d")
    } else if days_left <= 30 {
        Some("30d")
    } else {
        None
    }
}

pub fn split_host_port(entry: &str) -> (String, String) {
    let e = entry.trim();
    match e.rsplit_once(':') {
        Some((host, port)) if port.chars().all(|c| c.is_ascii_digit()) && !port.is_empty() => {
            (host.to_string(), port.to_string())
        }
        _ => (e.to_string(), "443".to_string()),
    }
}

async fn fetch_enddate(host: &str, port: &str) -> Option<i64> {
    if !crate::device::command_exists("openssl") {
        return None;
    }
    let connect = format!("{host}:{port}");
    let out = tokio::time::timeout(
        Duration::from_secs(15),
        tokio::process::Command::new("openssl")
            .args(["s_client", "-connect", &connect, "-servername", host])
            .stdin(std::process::Stdio::null())
            .kill_on_drop(true)
            .output(),
    )
    .await
    .ok()?
    .ok()?;
    let combined = format!(
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    crate::device::parse_openssl_enddate(&combined)
}

#[async_trait]
impl Worker for CertAgent {
    fn name(&self) -> &'static str {
        "certs"
    }
    fn interval_seconds(&self) -> u64 {
        self.interval_seconds
    }
    fn enabled(&self) -> bool {
        self.enabled
    }
    async fn tick(&self, ctx: &AgentContext) -> Result<Vec<Event>> {
        if self.domains.is_empty() {
            return Ok(vec![]);
        }
        if !crate::device::command_exists("openssl") {
            tracing::debug!("certs: openssl not found; install pkg openssl to enable expiry checks");
            return Ok(vec![]);
        }
        let now = Utc::now().timestamp();
        let mut events = Vec::new();
        for entry in &self.domains {
            let (host, port) = split_host_port(entry);
            let Some(end) = fetch_enddate(&host, &port).await else {
                tracing::warn!(domain = %host, "certs: could not fetch certificate");
                continue;
            };
            let days_left = (end - now).div_euclid(86400);
            let _ = repositories::set_worker_state(&ctx.db, "certs", &format!("end:{host}"), &end.to_string()).await;
            let Some(bucket) = cert_bucket(days_left) else { continue };
            let key = format!("alerted:{host}");
            let prev = repositories::get_worker_state(&ctx.db, "certs", &key).await.ok().flatten();
            if prev.as_deref() == Some(bucket) {
                continue;
            }
            let _ = repositories::set_worker_state(&ctx.db, "certs", &key, bucket).await;
            let exp = chrono::DateTime::from_timestamp(end, 0)
                .map(|d| d.format("%Y-%m-%d").to_string())
                .unwrap_or_default();
            let title = format!("Certificate for {host} expires in {days_left}d ({exp})");
            events.push(Event::new(
                "certs",
                "cert_expiring",
                title.clone(),
                format!("{title} — renew the TLS certificate for {host}:{port} before it expires."),
                if days_left <= 7 { Priority::High } else { Priority::Medium },
                format!("certs:{host}:{bucket}:{end}"),
            ));
        }
        Ok(events)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buckets_and_hostport() {
        assert_eq!(cert_bucket(45), None);
        assert_eq!(cert_bucket(30), Some("30d"));
        assert_eq!(cert_bucket(8), Some("30d"));
        assert_eq!(cert_bucket(7), Some("7d"));
        assert_eq!(cert_bucket(1), Some("1d"));
        assert_eq!(cert_bucket(0), Some("1d"));
        assert_eq!(split_host_port("example.com"), ("example.com".into(), "443".into()));
        assert_eq!(split_host_port("example.com:8443"), ("example.com".into(), "8443".into()));
    }
}
