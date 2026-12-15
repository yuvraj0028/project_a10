use crate::agents::{AgentContext, Worker};
use crate::models::event::{Event, Priority};
use crate::storage::repositories;
use anyhow::{Context, Result};
use async_trait::async_trait;
use sha2::{Digest, Sha256};

pub struct GitHubAgent {
    pub enabled: bool,
    pub interval_seconds: u64,
    pub repos: Vec<String>,
    pub token: Option<String>,
    pub max_releases_per_poll: usize,
    pub watch_issues: bool,
    pub watch_prs: bool,
    pub watch_ci: bool,
}

#[async_trait]
impl Worker for GitHubAgent {
    fn name(&self) -> &'static str {
        "github"
    }

    fn interval_seconds(&self) -> u64 {
        self.interval_seconds
    }

    fn enabled(&self) -> bool {
        self.enabled
    }

    async fn tick(&self, ctx: &AgentContext) -> Result<Vec<Event>> {
        if self.repos.is_empty() {
            tracing::debug!("github: no repos configured");
            return Ok(vec![]);
        }

        let mut all: Vec<Event> = Vec::new();
        let mut any_ok = false;
        let mut last_err: Option<anyhow::Error> = None;

        for repo in &self.repos {
            match self.fetch_releases(ctx, repo).await {
                Ok(events) => {
                    any_ok = true;
                    all.extend(events);
                }
                Err(e) => {
                    tracing::error!(repo = %repo, error = %e, "github releases fetch failed");
                    last_err = Some(e);
                }
            }
            if self.watch_issues {
                match self.fetch_issues(ctx, repo).await {
                    Ok(events) => all.extend(events),
                    Err(e) => tracing::warn!(repo = %repo, error = %e, "github issues fetch failed"),
                }
            }
            if self.watch_prs {
                match self.fetch_prs(ctx, repo).await {
                    Ok(events) => all.extend(events),
                    Err(e) => tracing::warn!(repo = %repo, error = %e, "github prs fetch failed"),
                }
            }
            if self.watch_ci {
                match self.fetch_ci(ctx, repo).await {
                    Ok(Some(ev)) => all.push(ev),
                    Ok(None) => {}
                    Err(e) => tracing::warn!(repo = %repo, error = %e, "github ci fetch failed"),
                }
            }
        }

        if !any_ok {
            if let Some(e) = last_err {
                return Err(e).context("all github repos failed");
            }
            return Ok(vec![]);
        }
        Ok(all)
    }
}

impl GitHubAgent {
    async fn fetch_releases(&self, ctx: &AgentContext, repo: &str) -> Result<Vec<Event>> {
        let url = format!(
            "https://api.github.com/repos/{repo}/releases?per_page={}",
            self.max_releases_per_poll.clamp(1, 30)
        );

        let mut req = ctx
            .http
            .get(&url)
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", "2022-11-28");
        if let Some(token) = &self.token {
            req = req.bearer_auth(token);
        }

        let resp = req
            .send()
            .await
            .with_context(|| format!("failed to fetch releases for {repo}"))?;

        let status = resp.status();
        let remaining = resp
            .headers()
            .get("x-ratelimit-remaining")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("-")
            .to_string();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            let snippet: String = body.chars().take(200).collect();
            anyhow::bail!("github api status={status} remaining={remaining} body={snippet}");
        }

        let value: serde_json::Value = resp
            .json()
            .await
            .with_context(|| format!("invalid github json for {repo}"))?;

        let events = parse_releases(repo, &value, self.max_releases_per_poll.clamp(1, 30));

        if !events.is_empty() {
            if let Some(first) = value.as_array().and_then(|a| a.first()) {
                if let Some(tag) = first.get("tag_name").and_then(|t| t.as_str()) {
                    let key = format!("repo:{repo}:newest_tag");
                    if let Err(e) =
                        repositories::set_worker_state(&ctx.db, "github", &key, tag).await
                    {
                        tracing::warn!(error = %e, repo = %repo, "failed to persist github cursor");
                    }
                }
            }
        }

        tracing::info!(
            repo = %repo,
            releases = events.len(),
            rate_limit_remaining = %remaining,
            "github releases processed"
        );
        Ok(events)
    }

    async fn fetch_json(&self, ctx: &AgentContext, url: &str) -> Result<serde_json::Value> {
        let mut req = ctx
            .http
            .get(url)
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", "2022-11-28");
        if let Some(token) = &self.token {
            req = req.bearer_auth(token);
        }
        let resp = req.send().await.with_context(|| format!("github fetch {url}"))?;
        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            let snippet: String = body.chars().take(200).collect();
            anyhow::bail!("github api status={status} body={snippet}");
        }
        resp.json().await.context("invalid github json")
    }

    async fn fetch_issues(&self, ctx: &AgentContext, repo: &str) -> Result<Vec<Event>> {
        let max = self.max_releases_per_poll.clamp(1, 30);
        let url = format!(
            "https://api.github.com/repos/{repo}/issues?state=open&sort=created&direction=desc&per_page={max}"
        );
        let value = self.fetch_json(ctx, &url).await?;
        Ok(parse_issues(repo, &value, max))
    }

    async fn fetch_prs(&self, ctx: &AgentContext, repo: &str) -> Result<Vec<Event>> {
        let max = self.max_releases_per_poll.clamp(1, 30);
        let url = format!(
            "https://api.github.com/repos/{repo}/pulls?state=open&sort=created&direction=desc&per_page={max}"
        );
        let value = self.fetch_json(ctx, &url).await?;
        Ok(parse_prs(repo, &value, max))
    }

    async fn fetch_ci(&self, ctx: &AgentContext, repo: &str) -> Result<Option<Event>> {
        // Default branch from repo info, then its latest check-runs.
        let info_url = format!("https://api.github.com/repos/{repo}");
        let info = self.fetch_json(ctx, &info_url).await?;
        let branch = info
            .get("default_branch")
            .and_then(|b| b.as_str())
            .unwrap_or("main")
            .to_string();
        let encoded = branch.replace('/', "%2F");
        let url = format!("https://api.github.com/repos/{repo}/commits/{encoded}/check-runs?per_page=20");
        let value = self.fetch_json(ctx, &url).await?;
        Ok(parse_check_runs(repo, &branch, &value))
    }
}

/// Pure parser: state=open issues (pull requests filtered out — the issues
/// endpoint mixes them in).
pub fn parse_issues(repo: &str, value: &serde_json::Value, max: usize) -> Vec<Event> {
    let Some(arr) = value.as_array() else { return vec![] };
    let mut events = Vec::new();
    for item in arr.iter().take(max) {
        if item.get("pull_request").is_some() {
            continue;
        }
        let Some(number) = item.get("number").and_then(|n| n.as_i64()) else { continue };
        let title = item
            .get("title")
            .and_then(|t| t.as_str())
            .filter(|t| !t.trim().is_empty())
            .unwrap_or("Untitled issue");
        let url = item.get("html_url").and_then(|u| u.as_str()).map(|s| s.to_string());
        let author = item
            .get("user")
            .and_then(|u| u.get("login"))
            .and_then(|l| l.as_str())
            .unwrap_or("unknown");
        let labels: Vec<String> = item
            .get("labels")
            .and_then(|l| l.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|x| x.get("name").and_then(|n| n.as_str()).map(|s| s.to_string()))
                    .collect()
            })
            .unwrap_or_default();
        let body = item.get("body").and_then(|b| b.as_str()).unwrap_or("").trim();
        let priority = if labels.iter().any(|l| ["bug", "security", "critical"].contains(&l.to_lowercase().as_str())) {
            Priority::Medium
        } else {
            Priority::Low
        };
        events.push(Event::with_url(
            "github",
            "new_issue",
            format!("{repo}#{number}: {title}"),
            format!(
                "by {author}{}\n\n{}",
                if labels.is_empty() { String::new() } else { format!(" · labels: {}", labels.join(", ")) },
                truncate_chars(body, 500)
            ),
            priority,
            content_hash(repo, &format!("issue-{number}"), url.as_deref().unwrap_or("")),
            url,
        ));
    }
    events.reverse();
    events
}

/// Pure parser: open pull requests.
pub fn parse_prs(repo: &str, value: &serde_json::Value, max: usize) -> Vec<Event> {
    let Some(arr) = value.as_array() else { return vec![] };
    let mut events = Vec::new();
    for item in arr.iter().take(max) {
        let Some(number) = item.get("number").and_then(|n| n.as_i64()) else { continue };
        let title = item
            .get("title")
            .and_then(|t| t.as_str())
            .filter(|t| !t.trim().is_empty())
            .unwrap_or("Untitled PR");
        let url = item.get("html_url").and_then(|u| u.as_str()).map(|s| s.to_string());
        let author = item
            .get("user")
            .and_then(|u| u.get("login"))
            .and_then(|l| l.as_str())
            .unwrap_or("unknown");
        let body = item.get("body").and_then(|b| b.as_str()).unwrap_or("").trim();
        events.push(Event::with_url(
            "github",
            "new_pr",
            format!("{repo}#{number}: {title}"),
            format!("PR by {author}\n\n{}", truncate_chars(body, 500)),
            Priority::Low,
            content_hash(repo, &format!("pr-{number}"), url.as_deref().unwrap_or("")),
            url,
        ));
    }
    events.reverse();
    events
}

/// Pure parser: latest failing check-run on a branch (if any). Dedupe via
/// content_hash (repo+sha+check) makes repeat ticks silent.
pub fn parse_check_runs(repo: &str, branch: &str, value: &serde_json::Value) -> Option<Event> {
    let runs = value.get("check_runs").and_then(|r| r.as_array())?;
    let mut worst: Option<&serde_json::Value> = None;
    for run in runs {
        if run.get("conclusion").and_then(|c| c.as_str()) == Some("failure") {
            let started = run.get("started_at").and_then(|s| s.as_str()).unwrap_or("");
            let current_started = worst
                .and_then(|w| w.get("started_at"))
                .and_then(|s| s.as_str())
                .unwrap_or("");
            if worst.is_none() || started > current_started {
                worst = Some(run);
            }
        }
    }
    let run = worst?;
    let name = run.get("name").and_then(|n| n.as_str()).unwrap_or("CI check");
    let sha = run.get("head_sha").and_then(|s| s.as_str()).unwrap_or("");
    let url = run.get("html_url").and_then(|u| u.as_str()).map(|s| s.to_string());
    let short_sha: String = sha.chars().take(7).collect();
    Some(Event::with_url(
        "github",
        "ci_failure",
        format!("{repo} CI failing on {branch}: {name} ({short_sha})"),
        format!("Check '{name}' failed on {branch} at commit {short_sha} for {repo}."),
        Priority::High,
        content_hash(repo, &format!("ci-{sha}-{name}"), url.as_deref().unwrap_or("")),
        url,
    ))
}

/// Pure parser: GitHub releases JSON array -> events (drafts skipped).
/// Dedupe happens downstream via content_hash (repo+tag+url).
pub fn parse_releases(repo: &str, value: &serde_json::Value, max: usize) -> Vec<Event> {
    let Some(arr) = value.as_array() else {
        return vec![];
    };

    let mut events: Vec<Event> = Vec::new();
    for rel in arr.iter().take(max) {
        if rel.get("draft").and_then(|d| d.as_bool()).unwrap_or(false) {
            continue;
        }
        let Some(tag) = rel.get("tag_name").and_then(|t| t.as_str()).filter(|t| !t.is_empty()) else {
            continue;
        };
        let name = rel
            .get("name")
            .and_then(|n| n.as_str())
            .filter(|n| !n.trim().is_empty())
            .unwrap_or(tag);
        let url = rel
            .get("html_url")
            .and_then(|u| u.as_str())
            .filter(|u| !u.trim().is_empty())
            .map(|u| u.to_string());
        let prerelease = rel.get("prerelease").and_then(|p| p.as_bool()).unwrap_or(false);
        let body = rel
            .get("body")
            .and_then(|b| b.as_str())
            .map(|b| b.trim())
            .filter(|b| !b.is_empty());

        let description = match body {
            Some(b) => truncate_chars(b, 600),
            None => format!("New release {tag} published for {repo}."),
        };
        let priority = if prerelease {
            Priority::Low
        } else if description.to_lowercase().contains("breaking") {
            Priority::High
        } else {
            Priority::Medium
        };

        events.push(Event::with_url(
            "github",
            "new_release",
            format!("{repo} released {tag}"),
            format!("{name}\n\n{description}"),
            priority,
            content_hash(repo, tag, url.as_deref().unwrap_or("")),
            url,
        ));
    }

    // API returns newest first; emit oldest first.
    events.reverse();
    events
}

pub fn content_hash(repo: &str, tag: &str, url: &str) -> String {
    let mut h = Sha256::new();
    h.update(b"github\n");
    h.update(repo.as_bytes());
    h.update(b"\n");
    h.update(tag.as_bytes());
    h.update(b"\n");
    h.update(url.as_bytes());
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

fn truncate_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let mut t: String = s.chars().take(max).collect();
        t.push('…');
        t
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_releases_skips_drafts() {
        let v = json!([
            {"tag_name":"v2.0.0","name":"Release 2","html_url":"https://x/2","draft":false,"prerelease":false,"body":"notes"},
            {"tag_name":"v1.0.0","name":"Release 1","html_url":"https://x/1","draft":true,"prerelease":false,"body":"draft notes"}
        ]);
        let events = parse_releases("o/r", &v, 5);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].title, "o/r released v2.0.0");
        assert_eq!(events[0].priority, Priority::Medium);
        assert_eq!(events[0].url.as_deref(), Some("https://x/2"));
    }

    #[test]
    fn prerelease_is_low_and_breaking_is_high() {
        let v = json!([
            {"tag_name":"v3.0.0-rc1","html_url":"https://x/3","draft":false,"prerelease":true,"body":"rc"},
            {"tag_name":"v2.1.0","html_url":"https://x/2","draft":false,"prerelease":false,"body":"BREAKING CHANGE: api removed"}
        ]);
        let events = parse_releases("o/r", &v, 5);
        assert_eq!(events.len(), 2);
        // oldest first after reverse
        assert_eq!(events[0].priority, Priority::High);
        assert_eq!(events[1].priority, Priority::Low);
    }

    #[test]
    fn parses_issues_prs_and_ci() {
        let issues = json!([
            {"number": 7, "title": "Crash on start", "html_url": "https://x/7", "user": {"login": "amy"}, "labels": [{"name": "bug"}], "body": "steps..."},
            {"number": 8, "title": "A PR mixed in", "pull_request": {}, "html_url": "https://x/8", "user": {"login": "bo"}, "labels": [], "body": ""}
        ]);
        let evs = parse_issues("o/r", &issues, 5);
        assert_eq!(evs.len(), 1); // PR filtered out
        assert_eq!(evs[0].event_type, "new_issue");
        assert_eq!(evs[0].priority, Priority::Medium); // bug label

        let prs = json!([{"number": 3, "title": "Add thing", "html_url": "https://x/3", "user": {"login": "cy"}, "body": "b"}]);
        let evs = parse_prs("o/r", &prs, 5);
        assert_eq!(evs.len(), 1);
        assert_eq!(evs[0].event_type, "new_pr");

        let ci = json!({"check_runs": [
            {"name": "test", "conclusion": "failure", "head_sha": "abcdef1234567", "html_url": "https://x/ci", "started_at": "2026-01-01T00:00:00Z"},
            {"name": "lint", "conclusion": "success", "head_sha": "abcdef1234567", "started_at": "2026-01-01T01:00:00Z"}
        ]});
        let ev = parse_check_runs("o/r", "main", &ci).unwrap();
        assert_eq!(ev.event_type, "ci_failure");
        assert_eq!(ev.priority, Priority::High);
        assert!(ev.title.contains("test"));
        let ok_ci = json!({"check_runs": [{"name": "test", "conclusion": "success"}]});
        assert!(parse_check_runs("o/r", "main", &ok_ci).is_none());
    }

    #[test]
    fn hash_stable() {
        assert_eq!(
            content_hash("o/r", "v1", "https://x/1"),
            content_hash("o/r", "v1", "https://x/1")
        );
        assert_eq!(content_hash("o/r", "v1", "u").len(), 64);
    }
}
