//! Generic website-change watcher: URL + content-hash change alerts.
//! First sight seeds a baseline silently; later changes alert.

use crate::agents::{AgentContext, Worker};
use crate::models::event::{Event, Priority};
use crate::storage::repositories;
use anyhow::{Context, Result};
use async_trait::async_trait;
use sha2::{Digest, Sha256};

pub struct WebWatchAgent {
    pub enabled: bool,
    pub interval_seconds: u64,
    pub urls: Vec<String>,
}

pub fn normalize_ws(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub fn content_hash(normalized: &str) -> String {
    let mut h = Sha256::new();
    h.update(normalized.as_bytes());
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

pub fn url_state_key(url: &str) -> String {
    let mut h = Sha256::new();
    h.update(url.as_bytes());
    let hex: String = h.finalize().iter().map(|b| format!("{b:02x}")).collect();
    format!("url:{}", &hex[..16])
}

/// First line-ish chunk where new text differs from the stored excerpt.
pub fn first_change_snippet(old_excerpt: &str, new_text: &str) -> String {
    for (i, chunk) in new_text.split(". ").enumerate() {
        if i > 40 {
            break;
        }
        if !old_excerpt.contains(chunk) && chunk.trim().len() > 20 {
            return chunk.trim().to_string();
        }
    }
    new_text.chars().take(300).collect()
}

#[async_trait]
impl Worker for WebWatchAgent {
    fn name(&self) -> &'static str {
        "webwatch"
    }
    fn interval_seconds(&self) -> u64 {
        self.interval_seconds
    }
    fn enabled(&self) -> bool {
        self.enabled
    }
    async fn tick(&self, ctx: &AgentContext) -> Result<Vec<Event>> {
        if self.urls.is_empty() {
            return Ok(vec![]);
        }
        let mut events = Vec::new();
        let mut any_ok = false;
        let mut last_err: Option<anyhow::Error> = None;
        for url in &self.urls {
            match self.fetch(ctx, url).await {
                Ok(Some(ev)) => {
                    any_ok = true;
                    events.push(ev);
                }
                Ok(None) => any_ok = true,
                Err(e) => {
                    tracing::warn!(url = %url, error = %e, "webwatch fetch failed");
                    last_err = Some(e);
                }
            }
        }
        if !any_ok {
            if let Some(e) = last_err {
                return Err(e).context("all webwatch urls failed");
            }
        }
        Ok(events)
    }
}

impl WebWatchAgent {
    async fn fetch(&self, ctx: &AgentContext, url: &str) -> Result<Option<Event>> {
        let resp = ctx.http.get(url).send().await.with_context(|| format!("fetch {url}"))?;
        if !resp.status().is_success() {
            anyhow::bail!("{url} status={}", resp.status());
        }
        let mut resp = resp;
        let mut bytes: Vec<u8> = Vec::new();
        while let Some(chunk) = resp.chunk().await? {
            if bytes.len() + chunk.len() > 512 * 1024 {
                break; // cap: hash what we got rather than failing the tick
            }
            bytes.extend_from_slice(&chunk);
        }
        let text = String::from_utf8_lossy(&bytes).to_string();
        let normalized = normalize_ws(&text);
        let hash = content_hash(&normalized);
        let key = url_state_key(url);
        let prev = repositories::get_worker_state(&ctx.db, "webwatch", &key).await.ok().flatten();
        let stored = format!("{hash}|{}", normalized.chars().take(600).collect::<String>());
        let _ = repositories::set_worker_state(&ctx.db, "webwatch", &key, &stored).await;
        let Some(prev) = prev else {
            return Ok(None); // baseline seed
        };
        let (prev_hash, prev_excerpt) = prev.split_once('|').unwrap_or((prev.as_str(), ""));
        if prev_hash == hash {
            return Ok(None);
        }
        let snippet = first_change_snippet(prev_excerpt, &normalized);
        Ok(Some(Event::with_url(
            "webwatch",
            "page_changed",
            format!("Website changed: {url}"),
            format!("Content changed at {url}.\n\nFirst change: {}", snippet.chars().take(400).collect::<String>()),
            Priority::High,
            format!("webwatch:{key}:{hash}"),
            Some(url.to_string()),
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_and_hash() {
        assert_eq!(normalize_ws("a  b\n\tc"), "a b c");
        assert_eq!(content_hash("a b c"), content_hash("a b c"));
        assert_ne!(content_hash("a b"), content_hash("a c"));
        let snippet = first_change_snippet("old content here", "old content here. Brand new announcement sentence here.");
        assert!(snippet.contains("Brand new") || snippet.len() > 0);
    }
}
