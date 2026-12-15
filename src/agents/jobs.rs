use crate::agents::{AgentContext, Worker};
use crate::agents::rss::strip_html;
use crate::models::event::{Event, Priority};
use crate::storage::repositories;
use anyhow::{Context, Result};
use async_trait::async_trait;
use sha2::{Digest, Sha256};

/// Job sources are official, public, no-key APIs designed for programmatic
/// access. No scraping of protected sites. Unknown source names are ignored.
pub const KNOWN_SOURCES: &[&str] = &["remoteok", "arbeitnow", "remotive"];

#[derive(Debug, Clone)]
pub struct JobFilter {
    pub keywords: Vec<String>,
    pub exclude_keywords: Vec<String>,
    pub locations: Vec<String>,
    /// Skills profile for 0-100 match scoring (falls back to keywords).
    pub skills: Vec<String>,
    /// Minimum score to notify (0 = any keyword match passes).
    pub min_score: u8,
}

/// Score a posting 0-100 against a skills profile (title >> tags >> body).
/// Returns (score, matched skills).
pub fn score_job(job: &ParsedJob, skills: &[String]) -> (u8, Vec<String>) {
    let title_l = job.title.to_lowercase();
    let desc_l = truncate_chars(&strip_html(&job.description), 1200).to_lowercase();
    let mut score: i32 = 0;
    let mut matched: Vec<String> = Vec::new();
    for skill in skills {
        let s = skill.trim().to_lowercase();
        if s.is_empty() {
            continue;
        }
        let mut hit = false;
        if title_l.contains(&s) {
            score += 25;
            hit = true;
        }
        if job.tags.iter().any(|t| t.to_lowercase().contains(&s)) {
            score += 15;
            hit = true;
        }
        if desc_l.contains(&s) {
            score += 5;
            hit = true;
        }
        if hit {
            matched.push(skill.trim().to_string());
        }
    }
    let loc = job.location.to_lowercase();
    if loc.contains("remote") || loc.contains("worldwide") {
        score += 5;
    }
    (score.clamp(0, 100) as u8, matched)
}

#[derive(Debug, Clone, PartialEq)]
pub struct ParsedJob {
    pub source_id: String,
    pub external_id: String,
    pub title: String,
    pub company: String,
    pub location: String,
    pub job_type: String,
    pub url: Option<String>,
    pub description: String,
    pub tags: Vec<String>,
}

pub struct JobsAgent {
    pub enabled: bool,
    pub interval_seconds: u64,
    pub sources: Vec<String>,
    pub filter: JobFilter,
    pub max_per_poll: usize,
}

#[async_trait]
impl Worker for JobsAgent {
    fn name(&self) -> &'static str {
        "jobs"
    }

    fn interval_seconds(&self) -> u64 {
        self.interval_seconds
    }

    fn enabled(&self) -> bool {
        self.enabled
    }

    async fn tick(&self, ctx: &AgentContext) -> Result<Vec<Event>> {
        let sources: Vec<&String> = self
            .sources
            .iter()
            .filter(|s| KNOWN_SOURCES.contains(&s.as_str()))
            .collect();
        if sources.is_empty() {
            tracing::debug!("jobs: no known sources configured ({} configured)", self.sources.len());
            return Ok(vec![]);
        }

        let max = self.max_per_poll.clamp(1, 50);
        let mut all: Vec<Event> = Vec::new();
        let mut any_ok = false;
        let mut last_err: Option<anyhow::Error> = None;

        for source in sources {
            match self.fetch_source(ctx, source, max).await {
                Ok(mut events) => {
                    any_ok = true;
                    all.append(&mut events);
                }
                Err(e) => {
                    tracing::error!(source = %source, error = %e, "jobs source fetch failed");
                    last_err = Some(e);
                }
            }
        }

        if !any_ok {
            if let Some(e) = last_err {
                return Err(e).context("all job sources failed");
            }
            return Ok(vec![]);
        }
        Ok(all)
    }
}

impl JobsAgent {
    async fn fetch_source(&self, ctx: &AgentContext, source: &str, max: usize) -> Result<Vec<Event>> {
        let (url, parser): (String, fn(&serde_json::Value) -> Vec<ParsedJob>) = match source {
            "remoteok" => ("https://remoteok.com/api".to_string(), parse_remoteok),
            "arbeitnow" => (
                "https://www.arbeitnow.com/api/job-board-api?page=1".to_string(),
                parse_arbeitnow,
            ),
            "remotive" => (
                "https://remotive.com/api/remote-jobs?limit=50".to_string(),
                parse_remotive,
            ),
            _ => anyhow::bail!("unknown job source {source}"),
        };

        let resp = ctx
            .http
            .get(&url)
            .send()
            .await
            .with_context(|| format!("failed to fetch jobs from {source}"))?;
        let status = resp.status();
        if !status.is_success() {
            anyhow::bail!("jobs source {source} returned status {status}");
        }
        let value: serde_json::Value = resp
            .json()
            .await
            .with_context(|| format!("invalid json from jobs source {source}"))?;

        let jobs = parser(&value);
        let mut events: Vec<Event> = Vec::new();
        for job in &jobs {
            if events.len() >= max {
                break;
            }
            if let Some(ev) = job_to_event(job, &self.filter) {
                events.push(ev);
            }
        }

        if let Some(first) = jobs.first() {
            let key = format!("source:{source}:newest_id");
            if let Err(e) = repositories::set_worker_state(&ctx.db, "jobs", &key, &first.external_id).await {
                tracing::warn!(error = %e, source = %source, "failed to persist jobs cursor");
            }
        }

        tracing::info!(
            source = %source,
            fetched = jobs.len(),
            matched = events.len(),
            "jobs source processed"
        );
        Ok(events)
    }
}

/// Apply keyword/exclude/location filters and build an event. None = filtered out.
pub fn job_to_event(job: &ParsedJob, filter: &JobFilter) -> Option<Event> {
    let title_l = job.title.to_lowercase();
    let haystack = format!(
        "{} {} {} {} {}",
        job.title,
        job.company,
        job.location,
        job.tags.join(" "),
        truncate_chars(&job.description, 1200)
    )
    .to_lowercase();

    for ex in &filter.exclude_keywords {
        let ex = ex.trim().to_lowercase();
        if !ex.is_empty() && (title_l.contains(&ex) || haystack.contains(&ex)) {
            return None;
        }
    }

    let mut matched = 0usize;
    let mut title_match = false;
    for kw in &filter.keywords {
        let kw = kw.trim().to_lowercase();
        if kw.is_empty() {
            continue;
        }
        if haystack.contains(&kw) {
            matched += 1;
        }
        if title_l.contains(&kw) {
            title_match = true;
        }
    }
    if !filter.keywords.is_empty() && matched == 0 {
        return None;
    }

    if !filter.locations.is_empty() {
        let loc = job.location.to_lowercase();
        let ok = filter
            .locations
            .iter()
            .any(|l| loc.contains(&l.trim().to_lowercase()));
        if !ok {
            return None;
        }
    }

    // Match scoring against the skills profile (config JOB_SKILLS, else keywords).
    let skills = if filter.skills.is_empty() { &filter.keywords } else { &filter.skills };
    let (score, matched_skills) = score_job(job, skills);
    if filter.min_score > 0 && score < filter.min_score {
        return None;
    }

    let priority = if score >= 85 {
        Priority::High
    } else if title_match || matched >= 2 || score >= 40 {
        Priority::Medium
    } else {
        Priority::Low
    };

    let mut description = format!("{} — {}", job.company, job.title);
    if !job.location.is_empty() {
        description.push_str(&format!("\nLocation: {}", job.location));
    }
    if !job.job_type.is_empty() {
        description.push_str(&format!("\nType: {}", job.job_type));
    }
    if !job.tags.is_empty() {
        description.push_str(&format!("\nTags: {}", job.tags.join(", ")));
    }
    if !job.description.is_empty() {
        description.push_str(&format!("\n\n{}", truncate_chars(&strip_html(&job.description), 500)));
    }
    description.push_str(&format!("\nMatch: {score}/100"));
    if !matched_skills.is_empty() {
        description.push_str(&format!(" · skills: {}", matched_skills.join(", ")));
    }

    Some(Event::with_url(
        "jobs",
        "new_job",
        format!("{}: {}", job.company, job.title),
        description,
        priority,
        content_hash(&job.source_id, &job.external_id, job.url.as_deref().unwrap_or("")),
        job.url.clone(),
    ))
}

pub fn parse_remoteok(value: &serde_json::Value) -> Vec<ParsedJob> {
    let Some(arr) = value.as_array() else { return vec![] };
    let mut out = Vec::new();
    for item in arr {
        // First element is a legal-notice object without id/position: skipped by filters below.
        let Some(external_id) = id_to_string(item.get("id")) else { continue };
        let Some(title) = str_field(item, "position") else { continue };
        out.push(ParsedJob {
            source_id: "remoteok".into(),
            external_id,
            title,
            company: str_field(item, "company").unwrap_or_default(),
            location: str_field(item, "location").unwrap_or_default(),
            job_type: str_field(item, "job_type").unwrap_or_default(),
            url: str_field(item, "url").or_else(|| {
                str_field(item, "slug").map(|s| format!("https://remoteok.com/remote-jobs/{s}"))
            }),
            description: str_field(item, "description").unwrap_or_default(),
            tags: str_list(item.get("tags")),
        });
    }
    out
}

pub fn parse_arbeitnow(value: &serde_json::Value) -> Vec<ParsedJob> {
    let Some(arr) = value.get("data").and_then(|d| d.as_array()) else { return vec![] };
    let mut out = Vec::new();
    for item in arr {
        let title = match str_field(item, "title") {
            Some(t) => t,
            None => continue,
        };
        let url = str_field(item, "url");
        let external_id = id_to_string(item.get("id"))
            .or_else(|| url.clone())
            .unwrap_or_else(|| title.clone());
        let remote = item.get("remote").and_then(|r| r.as_bool()).unwrap_or(false);
        let location = match (str_field(item, "location"), remote) {
            (Some(l), true) if !l.to_lowercase().contains("remote") => format!("{l} (Remote)"),
            (Some(l), _) => l,
            (None, true) => "Remote".to_string(),
            (None, false) => String::new(),
        };
        out.push(ParsedJob {
            source_id: "arbeitnow".into(),
            external_id,
            title,
            company: str_field(item, "company_name")
                .or_else(|| str_field(item, "company"))
                .unwrap_or_default(),
            location,
            job_type: str_list(item.get("job_types")).join(", "),
            url,
            description: str_field(item, "description").unwrap_or_default(),
            tags: str_list(item.get("tags")),
        });
    }
    out
}

pub fn parse_remotive(value: &serde_json::Value) -> Vec<ParsedJob> {
    let Some(arr) = value.get("jobs").and_then(|j| j.as_array()) else { return vec![] };
    let mut out = Vec::new();
    for item in arr {
        let Some(title) = str_field(item, "title") else { continue };
        let url = str_field(item, "url");
        let external_id = id_to_string(item.get("id"))
            .or_else(|| url.clone())
            .unwrap_or_else(|| title.clone());
        out.push(ParsedJob {
            source_id: "remotive".into(),
            external_id,
            title,
            company: str_field(item, "company_name")
                .or_else(|| str_field(item, "company"))
                .unwrap_or_default(),
            location: str_field(item, "candidate_required_location").unwrap_or_default(),
            job_type: str_field(item, "job_type").unwrap_or_default(),
            url,
            description: str_field(item, "description").unwrap_or_default(),
            tags: str_list(item.get("tags")),
        });
    }
    out
}

fn str_field(obj: &serde_json::Value, key: &str) -> Option<String> {
    obj.get(key)
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn id_to_string(v: Option<&serde_json::Value>) -> Option<String> {
    let v = v?;
    if let Some(s) = v.as_str() {
        if !s.trim().is_empty() {
            return Some(s.trim().to_string());
        }
        return None;
    }
    v.as_i64().map(|n| n.to_string()).or_else(|| v.as_u64().map(|n| n.to_string()))
}

fn str_list(v: Option<&serde_json::Value>) -> Vec<String> {
    match v.and_then(|x| x.as_array()) {
        Some(arr) => arr
            .iter()
            .filter_map(|x| x.as_str().map(|s| s.trim().to_string()))
            .filter(|s| !s.is_empty())
            .collect(),
        None => vec![],
    }
}

pub fn content_hash(source_id: &str, external_id: &str, url: &str) -> String {
    let mut h = Sha256::new();
    h.update(b"jobs\n");
    h.update(source_id.as_bytes());
    h.update(b"\n");
    h.update(external_id.as_bytes());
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

    fn sample_job() -> ParsedJob {
        ParsedJob {
            source_id: "remoteok".into(),
            external_id: "42".into(),
            title: "Backend Engineer (Rust)".into(),
            company: "Acme".into(),
            location: "Worldwide".into(),
            job_type: "fulltime".into(),
            url: Some("https://example.com/job".into()),
            description: "<p>Build distributed platform services</p>".into(),
            tags: vec!["rust".into(), "backend".into()],
        }
    }

    fn filter() -> JobFilter {
        JobFilter {
            keywords: vec!["backend".into(), "rust".into(), "distributed".into()],
            exclude_keywords: vec![],
            locations: vec![],
            skills: vec![],
            min_score: 0,
        }
    }

    #[test]
    fn matches_and_builds_event() {
        let ev = job_to_event(&sample_job(), &filter()).expect("should match");
        assert_eq!(ev.source, "jobs");
        assert_eq!(ev.event_type, "new_job");
        // backend+rust in title (50) + tags (30) + distributed in body (5)
        // + remote/worldwide location (5) = 90 -> High.
        assert_eq!(ev.priority, Priority::High);
        assert_eq!(ev.url.as_deref(), Some("https://example.com/job"));
        assert!(ev.description.contains("distributed platform"));
        assert!(ev.description.contains("Match: 90/100"), "got {}", ev.description);

        let (score, matched) = score_job(&sample_job(), &filter().keywords);
        assert_eq!(score, 90);
        assert_eq!(matched.len(), 3);

        // Minimum-score gate: a high bar filters the same job out.
        let mut strict = filter();
        strict.min_score = 95;
        assert!(job_to_event(&sample_job(), &strict).is_none());
        strict.min_score = 80;
        assert!(job_to_event(&sample_job(), &strict).is_some());
    }

    #[test]
    fn keyword_miss_excluded() {
        let mut j = sample_job();
        j.title = "Product Designer".into();
        j.description = "Figma work".into();
        j.tags = vec!["design".into()];
        assert!(job_to_event(&j, &filter()).is_none());
    }

    #[test]
    fn exclude_and_location_filters() {
        let mut f = filter();
        f.exclude_keywords = vec!["backend".into()];
        assert!(job_to_event(&sample_job(), &f).is_none());

        let mut f2 = filter();
        f2.locations = vec!["berlin".into()];
        assert!(job_to_event(&sample_job(), &f2).is_none());
        f2.locations = vec!["worldwide".into()];
        assert!(job_to_event(&sample_job(), &f2).is_some());
    }

    #[test]
    fn parses_remoteok_skips_legal_notice() {
        let v = json!([
            {"legal": "API rules..."},
            {"id": 123, "position": "Backend Dev", "company": "Acme", "location": "Remote",
             "url": "https://remoteok.com/x", "tags": ["rust"], "description": "<p>hi</p>"}
        ]);
        let jobs = parse_remoteok(&v);
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].external_id, "123");
        assert_eq!(jobs[0].title, "Backend Dev");
    }

    #[test]
    fn parses_arbeitnow_and_remotive() {
        let a = json!({"data": [{
            "title": "Go Engineer", "company_name": "Beta", "location": "New York",
            "remote": true, "url": "https://arbeitnow.com/x", "tags": ["golang"],
            "job_types": ["Full-time"], "description": "<p>apis</p>"
        }]});
        let jobs = parse_arbeitnow(&a);
        assert_eq!(jobs.len(), 1);
        assert!(jobs[0].location.contains("Remote"));
        assert_eq!(jobs[0].job_type, "Full-time");

        let r = json!({"jobs": [{
            "id": 9, "title": "Rust Dev", "company_name": "Gamma",
            "candidate_required_location": "Europe", "url": "https://remotive.com/x",
            "job_type": "full-time", "tags": ["rust"], "description": "<p>systems</p>"
        }]});
        let jobs = parse_remotive(&r);
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].external_id, "9");
        assert_eq!(jobs[0].location, "Europe");
    }
}
