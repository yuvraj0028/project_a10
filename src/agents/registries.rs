//! crates.io + npm release watcher (same pattern as GitHub releases).

use crate::agents::{AgentContext, Worker};
use crate::models::event::{Event, Priority};
use crate::storage::repositories;
use anyhow::{Context, Result};
use async_trait::async_trait;

pub struct RegistriesAgent {
    pub enabled: bool,
    pub interval_seconds: u64,
    pub crates: Vec<String>,
    pub npm: Vec<String>,
}

pub fn parse_crates_latest(v: &serde_json::Value) -> Option<String> {
    v.get("crate")
        .and_then(|c| c.get("max_version"))
        .and_then(|x| x.as_str())
        .map(|s| s.to_string())
        .or_else(|| {
            v.get("versions")
                .and_then(|a| a.as_array())
                .and_then(|a| a.first())
                .and_then(|x| x.get("num"))
                .and_then(|x| x.as_str())
                .map(|s| s.to_string())
        })
}

pub fn parse_npm_latest(v: &serde_json::Value) -> Option<String> {
    v.get("dist-tags")
        .and_then(|d| d.get("latest"))
        .and_then(|x| x.as_str())
        .map(|s| s.to_string())
}

/// npm registry names need @ and / percent-encoded in the URL path.
pub fn encode_npm_name(name: &str) -> String {
    name.replace('@', "%40").replace('/', "%2F").replace(' ', "%20")
}

async fn check_version(
    ctx: &AgentContext,
    state_prefix: &str,
    name: &str,
    latest: Option<String>,
    url: Option<String>,
    ecosystem: &str,
) -> Option<Event> {
    let latest = latest?;
    let key = format!("{state_prefix}:{name}");
    let prev = repositories::get_worker_state(&ctx.db, "registries", &key)
        .await
        .ok()
        .flatten();
    let _ = repositories::set_worker_state(&ctx.db, "registries", &key, &latest).await;
    match prev {
        None => None, // seed silently on first sight
        Some(old) if old == latest => None,
        Some(old) => Some(Event::with_url(
            "registries",
            "new_version",
            format!("{name} {old} → {latest} on {ecosystem}"),
            format!("New {ecosystem} version {latest} published for {name} (was {old})."),
            Priority::Medium,
            format!("registries:{ecosystem}:{name}:{latest}"),
            url,
        )),
    }
}

#[async_trait]
impl Worker for RegistriesAgent {
    fn name(&self) -> &'static str {
        "registries"
    }
    fn interval_seconds(&self) -> u64 {
        self.interval_seconds
    }
    fn enabled(&self) -> bool {
        self.enabled
    }
    async fn tick(&self, ctx: &AgentContext) -> Result<Vec<Event>> {
        let mut events = Vec::new();
        let mut any_ok = false;
        let mut last_err: Option<anyhow::Error> = None;

        for name in &self.crates {
            let url = format!("https://crates.io/api/v1/crates/{}", name.trim());
            match ctx.http.get(&url).send().await {
                Ok(resp) if resp.status().is_success() => {
                    any_ok = true;
                    if let Ok(v) = resp.json::<serde_json::Value>().await {
                        let latest = parse_crates_latest(&v);
                        if let Some(ev) = check_version(
                            ctx,
                            "crate",
                            name,
                            latest,
                            Some(format!("https://crates.io/crates/{name}")),
                            "crates.io",
                        )
                        .await
                        {
                            events.push(ev);
                        }
                    }
                }
                Ok(resp) => last_err = Some(anyhow::anyhow!("crates.io {name} status={}", resp.status())),
                Err(e) => last_err = Some(e).map(|e| e).or_else(|| None).map(|_| anyhow::anyhow!("crates.io {name} fetch failed")),
            }
        }

        for name in &self.npm {
            let url = format!("https://registry.npmjs.org/{}", encode_npm_name(name.trim()));
            match ctx.http.get(&url).send().await {
                Ok(resp) if resp.status().is_success() => {
                    any_ok = true;
                    if let Ok(v) = resp.json::<serde_json::Value>().await {
                        let latest = parse_npm_latest(&v);
                        let page = format!("https://www.npmjs.com/package/{name}");
                        if let Some(ev) = check_version(ctx, "npm", name, latest, Some(page), "npm").await {
                            events.push(ev);
                        }
                    }
                }
                Ok(resp) => last_err = Some(anyhow::anyhow!("npm {name} status={}", resp.status())),
                Err(_) => {
                    if last_err.is_none() {
                        last_err = Some(anyhow::anyhow!("npm {name} fetch failed"));
                    }
                }
            }
        }

        if !any_ok && (self.crates.is_empty() && self.npm.is_empty()) {
            return Ok(vec![]);
        }
        if !any_ok {
            if let Some(e) = last_err {
                return Err(e).context("all registry checks failed");
            }
            return Ok(vec![]);
        }
        Ok(events)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_latest_versions() {
        assert_eq!(
            parse_crates_latest(&json!({"crate": {"max_version": "1.2.3"}})).as_deref(),
            Some("1.2.3")
        );
        assert_eq!(
            parse_crates_latest(&json!({"versions": [{"num": "0.9.0"}]})).as_deref(),
            Some("0.9.0")
        );
        assert_eq!(parse_npm_latest(&json!({"dist-tags": {"latest": "4.5.6"}})).as_deref(), Some("4.5.6"));
        assert_eq!(encode_npm_name("@scope/pkg"), "%40scope%2Fpkg");
        assert_eq!(parse_crates_latest(&json!({})), None);
    }
}
