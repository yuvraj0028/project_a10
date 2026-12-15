use crate::agents::{AgentContext, Worker};
use crate::models::event::{Event, Priority};
use crate::storage::repositories;
use anyhow::{Context, Result};
use async_trait::async_trait;
use sha2::{Digest, Sha256};
use std::collections::HashSet;

pub struct RssAgent {
    pub enabled: bool,
    pub interval_seconds: u64,
    pub feeds: Vec<String>,
    pub max_items_per_feed: usize,
    pub keywords: Vec<String>,
    pub exclude_keywords: Vec<String>,
}

/// Include/exclude keyword gate over title+description (case-insensitive).
/// Empty include list accepts everything not excluded. This is what makes
/// preset feeds (arXiv/HN/Reddit) usable without drowning in noise.
pub fn rss_matches(title: &str, description: &str, include: &[String], exclude: &[String]) -> bool {
    let haystack = format!("{title} {description}").to_lowercase();
    for ex in exclude {
        let ex = ex.trim().to_lowercase();
        if !ex.is_empty() && haystack.contains(&ex) {
            return false;
        }
    }
    if include.is_empty() {
        return true;
    }
    include
        .iter()
        .any(|k| {
            let k = k.trim().to_lowercase();
            !k.is_empty() && haystack.contains(&k)
        })
}

#[async_trait]
impl Worker for RssAgent {
    fn name(&self) -> &'static str {
        "rss"
    }

    fn interval_seconds(&self) -> u64 {
        self.interval_seconds
    }

    fn enabled(&self) -> bool {
        self.enabled
    }

    async fn tick(&self, ctx: &AgentContext) -> Result<Vec<Event>> {
        if self.feeds.is_empty() {
            tracing::debug!("rss: no feeds configured");
            return Ok(vec![]);
        }

        let mut all_events: Vec<Event> = Vec::new();
        let mut any_ok = false;
        let mut last_err: Option<anyhow::Error> = None;

        for feed_url in &self.feeds {
            match self.fetch_feed(ctx, feed_url).await {
                Ok(events) => {
                    any_ok = true;
                    all_events.extend(events);
                }
                Err(e) => {
                    tracing::error!(feed = %feed_url, error = %e, "rss feed fetch failed");
                    last_err = Some(e);
                }
            }
        }

        if !any_ok {
            if let Some(e) = last_err {
                return Err(e).context("all rss feeds failed");
            }
            return Ok(vec![]);
        }
        Ok(all_events)
    }
}

impl RssAgent {
    async fn fetch_feed(&self, ctx: &AgentContext, feed_url: &str) -> Result<Vec<Event>> {
        let resp = ctx
            .http
            .get(feed_url)
            .send()
            .await
            .with_context(|| format!("failed to fetch feed {feed_url}"))?;
        let status = resp.status();
        if !status.is_success() {
            anyhow::bail!("feed {feed_url} returned status {status}");
        }
        // Cap body size: a hostile/huge feed must not OOM a 2 GB device.
        const MAX_FEED_BYTES: usize = 2 * 1024 * 1024;
        let mut resp = resp;
        let mut bytes: Vec<u8> = Vec::new();
        while let Some(chunk) = resp.chunk().await.context("failed to read feed body")? {
            if bytes.len() + chunk.len() > MAX_FEED_BYTES {
                anyhow::bail!("feed {feed_url} exceeded {MAX_FEED_BYTES} byte cap; skipping");
            }
            bytes.extend_from_slice(&chunk);
        }

        let feed = feed_rs::parser::parse(&bytes[..])
            .with_context(|| format!("failed to parse feed {feed_url}"))?;

        let max = self.max_items_per_feed.clamp(1, 100);
        let mut events: Vec<Event> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();

        for entry in feed.entries.iter().take(max) {
            let title = entry
                .title
                .as_ref()
                .map(|t| t.content.trim().to_string())
                .filter(|t| !t.is_empty())
                .unwrap_or_else(|| "Untitled".to_string());

            let link = entry
                .links
                .iter()
                .find(|l| l.rel.as_deref() == Some("alternate"))
                .or_else(|| entry.links.first())
                .map(|l| l.href.clone())
                .filter(|u| !u.trim().is_empty());

            let raw_desc = entry
                .summary
                .as_ref()
                .map(|s| s.content.clone())
                .filter(|s| !s.trim().is_empty())
                .or_else(|| {
                    entry
                        .content
                        .as_ref()
                        .and_then(|c| c.body.clone())
                        .filter(|s| !s.trim().is_empty())
                })
                .unwrap_or_default();

            let description = truncate_chars(&strip_html(&raw_desc), 600);
            if !rss_matches(&title, &description, &self.keywords, &self.exclude_keywords) {
                continue;
            }
            let item_id = if !entry.id.trim().is_empty() {
                entry.id.trim().to_string()
            } else if let Some(l) = &link {
                l.clone()
            } else {
                title.clone()
            };
            let hash = content_hash(feed_url, &item_id, link.as_deref().unwrap_or(""), &title);
            if !seen.insert(hash.clone()) {
                continue;
            }

            let priority = priority_for(&title);
            events.push(Event::with_url(
                "rss",
                "new_article",
                title,
                description,
                priority,
                hash,
                link,
            ));
        }

        // Persist newest-seen cursor for diagnostics/observability. Correctness
        // (dedupe) is enforced by events.content_hash in the processor, so a
        // crash here can never lose items.
        if let Some(first) = feed.entries.first() {
            let key = format!("feed:{feed_url}:newest_id");
            if let Err(e) = repositories::set_worker_state(&ctx.db, "rss", &key, &first.id).await {
                tracing::warn!(error = %e, feed = %feed_url, "failed to persist rss cursor");
            }
        }

        // Feed order is usually newest-first; emit oldest-first for notifications.
        events.reverse();
        tracing::info!(feed = %feed_url, items = events.len(), "rss feed processed");
        Ok(events)
    }
}

fn priority_for(title: &str) -> Priority {
    let t = title.to_lowercase();
    const HOT: &[&str] = &[
        "security", "vulnerability", "cve", "critical", "exploit", "outage",
    ];
    if HOT.iter().any(|k| t.contains(k)) {
        Priority::Medium
    } else {
        Priority::Low
    }
}

pub fn content_hash(feed_url: &str, item_id: &str, link: &str, title: &str) -> String {
    let mut h = Sha256::new();
    h.update(b"rss\n");
    h.update(feed_url.as_bytes());
    h.update(b"\n");
    h.update(item_id.as_bytes());
    h.update(b"\n");
    h.update(link.as_bytes());
    h.update(b"\n");
    h.update(title.as_bytes());
    hex(&h.finalize())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn truncate_chars(s: &str, max: usize) -> String {
    let collapsed: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() <= max {
        collapsed
    } else {
        let mut t: String = collapsed.chars().take(max).collect();
        t.push('…');
        t
    }
}

/// Strip HTML tags and decode common entities. Good enough for feed summaries.
pub fn strip_html(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '<' {
            // skip until '>'
            for nc in chars.by_ref() {
                if nc == '>' {
                    break;
                }
            }
            out.push(' ');
        } else if c == '&' {
            let mut ent = String::new();
            let mut terminated = false;
            for nc in chars.by_ref() {
                if nc == ';' {
                    terminated = true;
                    break;
                }
                ent.push(nc);
                if ent.len() > 12 {
                    break;
                }
            }
            if terminated {
                out.push_str(&decode_entity(&ent));
            } else {
                out.push('&');
                out.push_str(&ent);
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn decode_entity(ent: &str) -> String {
    match ent {
        "amp" => "&".into(),
        "lt" => "<".into(),
        "gt" => ">".into(),
        "quot" => "\"".into(),
        "apos" => "'".into(),
        "nbsp" => " ".into(),
        _ => {
            if let Some(num) = ent.strip_prefix("#x").or_else(|| ent.strip_prefix("#X")) {
                if let Ok(n) = u32::from_str_radix(num, 16) {
                    if let Some(ch) = char::from_u32(n) {
                        return ch.to_string();
                    }
                }
            } else if let Some(num) = ent.strip_prefix('#') {
                if let Ok(n) = num.parse::<u32>() {
                    if let Some(ch) = char::from_u32(n) {
                        return ch.to_string();
                    }
                }
            }
            format!("&{ent};")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_html_and_decodes() {
        assert_eq!(strip_html("<p>Hello &amp; <b>world</b></p>"), " Hello &  world  ");
        assert_eq!(decode_entity("lt"), "<");
        assert_eq!(decode_entity("#39"), "'");
    }

    #[test]
    fn hash_is_stable() {
        let a = content_hash("https://x/feed", "id1", "https://x/1", "T");
        let b = content_hash("https://x/feed", "id1", "https://x/1", "T");
        assert_eq!(a, b);
        assert_eq!(a.len(), 64);
    }

    #[test]
    fn parses_sample_rss() {
        let xml = r#"<?xml version="1.0"?><rss version="2.0"><channel><title>Test</title>
        <item><title>First Post</title><link>https://example.com/1</link><guid>g1</guid>
        <description>&lt;p&gt;Hello &lt;b&gt;world&lt;/b&gt;&lt;/p&gt;</description></item>
        <item><title>Security Alert</title><link>https://example.com/2</link><guid>g2</guid>
        <description>desc two</description></item>
        </channel></rss>"#;
        let feed = feed_rs::parser::parse(xml.as_bytes()).unwrap();
        assert_eq!(feed.entries.len(), 2);
        assert_eq!(feed.entries[0].title.as_ref().unwrap().content, "First Post");
        assert_eq!(priority_for("Security Alert"), Priority::Medium);
        assert_eq!(priority_for("First Post"), Priority::Low);
    }

    #[test]
    fn keyword_gate() {
        let inc = vec!["rust".to_string()];
        let exc = vec!["sponsored".to_string()];
        assert!(rss_matches("Rust news", "d", &inc, &exc));
        assert!(!rss_matches("Go news", "d", &inc, &exc));
        assert!(!rss_matches("Rust sponsored post", "d", &inc, &exc));
        assert!(rss_matches("Anything", "d", &[], &[]));
    }
}
