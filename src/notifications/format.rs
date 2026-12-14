use crate::storage::repositories::StoredEvent;

struct Enrichment {
    summary: Option<String>,
    category: Option<String>,
    relevance: Option<String>,
    excerpt: String,
}

/// Parse the stored description produced by the event processor:
/// plain text, or enriched:
///   "AI Summary: <summary>\n\nCategory: X | Relevance: y\n\n<original excerpt>"
fn parse_description(desc: &str) -> Enrichment {
    let Some(rest) = desc.strip_prefix("AI Summary:") else {
        return Enrichment {
            summary: None,
            category: None,
            relevance: None,
            excerpt: desc.trim().to_string(),
        };
    };

    let mut summary = None;
    let mut category = None;
    let mut relevance = None;
    let mut excerpt_parts: Vec<String> = Vec::new();

    for (i, para) in rest.split("\n\n").enumerate() {
        let para = para.trim();
        if para.is_empty() {
            continue;
        }
        if i == 0 {
            summary = Some(para.to_string());
            continue;
        }
        if para.starts_with("Category:") || para.starts_with("Relevance:") {
            for part in para.split('|') {
                let part = part.trim();
                if let Some(v) = part.strip_prefix("Category:") {
                    category = Some(v.trim().to_string());
                } else if let Some(v) = part.strip_prefix("Relevance:") {
                    relevance = Some(capitalize(v.trim()));
                }
            }
            continue;
        }
        excerpt_parts.push(para.to_string());
    }

    Enrichment {
        summary,
        category,
        relevance,
        excerpt: excerpt_parts.join("\n\n"),
    }
}

fn capitalize(s: &str) -> String {
    let mut chars = s.chars();
    match chars.next() {
        None => String::new(),
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
    }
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

fn header_for(source: &str, event_type: &str) -> &'static str {
    match (source, event_type) {
        ("rss", "new_article") => "📰 New article",
        ("github", "new_release") => "🚀 New release",
        ("jobs", "new_job") => "💼 New job",
        ("health", t) if t.contains("recover") => "✅ Health recovered",
        ("health", _) => "⚠️ Health alert",
        _ => "🔔 New event",
    }
}

/// For jobs, the stored description starts with a "Company — Role" line that
/// duplicates the title; drop it when structured lines follow.
fn clean_excerpt(source: &str, excerpt: &str) -> String {
    if source == "jobs" {
        let mut lines = excerpt.lines();
        if let Some(first) = lines.next() {
            if first.contains(" — ") {
                let rest: Vec<&str> = lines.collect();
                if rest.iter().any(|l| l.starts_with("Location:") || l.starts_with("Type:") || l.starts_with("Tags:")) {
                    return rest.join("\n").trim().to_string();
                }
            }
        }
    }
    excerpt.to_string()
}

/// Format a stored event as a clean Telegram notification (plain text, no
/// parse_mode needed).
pub fn format_event_notification(ev: &StoredEvent) -> String {
    let enr = parse_description(&ev.description);
    let excerpt = clean_excerpt(&ev.source, &enr.excerpt);
    let has_summary = enr.summary.as_deref().map(|s| !s.is_empty()).unwrap_or(false);

    let mut lines: Vec<String> = Vec::new();
    lines.push(header_for(&ev.source, &ev.event_type).to_string());
    lines.push(ev.title.clone());

    if has_summary {
        lines.push(String::new());
        lines.push("🤖 AI summary".to_string());
        lines.push(enr.summary.clone().unwrap());
    }

    if let Some(cat) = &enr.category {
        lines.push(String::new());
        lines.push(format!("📂 Category: {cat}"));
    }
    if let Some(rel) = &enr.relevance {
        if enr.category.is_none() {
            lines.push(String::new());
        }
        lines.push(format!("⭐ Relevance: {rel}"));
    }

    // Excerpt: skip when it merely repeats the title (health events).
    if !excerpt.is_empty() && excerpt != ev.title {
        lines.push(String::new());
        let cap = if has_summary { 350 } else { 600 };
        lines.push(truncate_chars(&excerpt, cap));
    }

    if let Some(url) = &ev.url {
        if !url.trim().is_empty() {
            lines.push(String::new());
            lines.push(format!("🔗 {}", url.trim()));
        }
    }

    lines.push(String::new());
    lines.push(format!(
        "— via {} · priority {}",
        ev.source,
        capitalize(&ev.priority)
    ));

    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(source: &str, event_type: &str, title: &str, desc: &str, priority: &str, url: Option<&str>) -> StoredEvent {
        StoredEvent {
            source: source.into(),
            event_type: event_type.into(),
            title: title.into(),
            description: desc.into(),
            priority: priority.into(),
            url: url.map(|s| s.to_string()),
        }
    }

    #[test]
    fn formats_rss_with_ai() {
        let desc = "AI Summary: Rust 1.100.1 is out with bug fixes.\n\nCategory: software release | Relevance: high\n\nThe Rust team has published a new point release including fixes for everyone.";
        let out = format_event_notification(&ev(
            "rss",
            "new_article",
            "Announcing Rust 1.100.1",
            desc,
            "high",
            Some("https://blog.rust-lang.org/x"),
        ));
        assert!(out.starts_with("📰 New article"), "got:\n{out}");
        assert!(out.contains("Announcing Rust 1.100.1"));
        assert!(out.contains("🤖 AI summary"));
        assert!(out.contains("Rust 1.100.1 is out"));
        assert!(out.contains("📂 Category: software release"));
        assert!(out.contains("⭐ Relevance: High"));
        assert!(out.contains("🔗 https://blog.rust-lang.org/x"));
        assert!(out.contains("— via rss · priority High"));
        assert!(!out.contains("[A10]"));
        assert!(!out.contains("AI Summary:"));
    }

    #[test]
    fn formats_rss_plain_without_ai_section() {
        let out = format_event_notification(&ev(
            "rss",
            "new_article",
            "Some Post",
            "An excerpt about distributed systems and consensus.",
            "low",
            Some("https://example.com/post"),
        ));
        assert!(out.contains("📰 New article"));
        assert!(!out.contains("🤖"));
        assert!(out.contains("An excerpt about distributed systems"));
        assert!(out.contains("priority Low"));
    }

    #[test]
    fn formats_github_and_jobs() {
        let gh = format_event_notification(&ev(
            "github",
            "new_release",
            "rust-lang/rust released 1.100.1",
            "Bug fix release.\n\nLong notes here.",
            "medium",
            Some("https://github.com/rust-lang/rust/releases/tag/1.100.1"),
        ));
        assert!(gh.starts_with("🚀 New release"));
        assert!(gh.contains("Bug fix release."));

        let job_desc = "Acme — Backend Engineer\nLocation: Remote\nTags: rust, backend\n\nBuild APIs.";
        let job = format_event_notification(&ev(
            "jobs",
            "new_job",
            "Acme: Backend Engineer",
            job_desc,
            "medium",
            Some("https://example.com/job"),
        ));
        assert!(job.starts_with("💼 New job"));
        assert!(job.contains("Location: Remote"));
        assert!(!job.contains("Acme — Backend Engineer\nLocation"), "duplicated first line:\n{job}");
    }

    #[test]
    fn health_does_not_repeat_title() {
        let out = format_event_notification(&ev(
            "health",
            "low_battery",
            "Health: battery 15% (threshold 20%)",
            "Health: battery 15% (threshold 20%)",
            "medium",
            None,
        ));
        assert!(out.starts_with("⚠️ Health alert"));
        assert_eq!(out.matches("Health: battery").count(), 1, "got:\n{out}");
    }

    #[test]
    fn long_descriptions_are_capped() {
        let long = "x".repeat(5000);
        let out = format_event_notification(&ev("rss", "new_article", "T", &long, "low", None));
        assert!(out.chars().count() < 1500, "len={}", out.chars().count());
    }
}
