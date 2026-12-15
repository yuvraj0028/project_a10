use crate::models::agent::{AgentInfo, AgentStatus};
use crate::monitoring::health::HealthSnapshot;
use crate::storage::repositories::{AiUsageStats, StoredEvent};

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
        ("github", "new_issue") => "🐛 New issue",
        ("github", "new_pr") => "🔀 New pull request",
        ("github", "ci_failure") => "🔴 CI failing",
        ("jobs", "new_job") => "💼 New job",
        ("health", t) if t.contains("recover") => "✅ Health recovered",
        ("health", _) => "⚠️ Health alert",
        ("sentinel", "power_cut") => "🔌 Power cut",
        ("sentinel", "power_restored") => "⚡ Power restored",
        ("sentinel", "isp_down") => "📡 Internet down",
        ("sentinel", "isp_up") => "🌐 Internet back",
        ("sentinel", "new_lan_device") => "🏠 New device on LAN",
        ("sentinel", t) if t.contains("smoke") => "🚨 Smoke alarm!",
        ("sentinel", "battery_coach") => "🔋 Battery coach",
        ("reminders", _) => "⏰ Reminder",
        ("digest", "daily_digest") => "🌅 Daily digest",
        ("weekly", _) => "📅 Weekly report",
        ("weather", "forecast") => "🌤️ Weather heads-up",
        ("weather", "air_quality") => "😷 Air quality",
        ("registries", "new_version") => "📦 New version",
        ("calendar", _) => "📅 Calendar",
        ("uptime", "target_down") => "🔴 Service down",
        ("uptime", "target_up") => "🟢 Service back up",
        ("certs", _) => "🔐 Certificate expiring",
        ("webwatch", "page_changed") => "🌐 Website changed",
        ("inbox", "new_file") => "📥 New file",
        ("sms", "new_sms") => "📱 SMS",
        ("sms", "transaction") => "💸 Money",
        ("sms", "subscription") => "🔁 Subscription",
        ("location", "left_home") => "🚶 Left home",
        ("location", "arrived_home") => "🏠 Arrived home",
        ("sky", "iss_overhead") => "🛰️ ISS overhead soon",
        ("sky", "earthquake") => "🌋 Earthquake",
        ("plant", "plant_timelapse") => "🌱 Plant timelapse",
        ("plant", "snapshot") => "📸 Plant snapshot",
        ("noise", "loud_noise") => "🔊 Loud noise",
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

// ---------------------------------------------------------------------------
// Command reply formatting (/help, /status, /agents, /digest, /cost)
// ---------------------------------------------------------------------------

pub const HELP_TEXT: &str = "👋 A10 Node — commands\n\n\
📊 /status — node & worker status\n\
🤖 /agents — worker details\n\
📰 /digest — latest events\n\
📅 /weekly — weekly report preview\n\
💰 /cost — AI usage\n\
⏰ /remind 30m <text> · /remind tomorrow 9am <text>\n\
📋 /reminders — upcoming reminders\n\
❌ /cancelreminder <id> — cancel a reminder\n\
🔇 /mute <keyword|source:xxx> — silence matching alerts\n\
📌 /pin <keyword|source:xxx> — boost matching alerts\n\
🚀 /wake <name> — wake-on-LAN a target\n\
🏠 /lan — devices seen on your LAN\n\
🔌 /power — power/ISP history (7d)\n\
💸 /spend — money tracker (7d/30d)\n\
🎙️ Send a voice note or 📸 a photo — I'll act on it\n\
🎤 /record start|stop — record & summarize audio\n\
📸 /snapshot — plant camera snapshot now\n\
⏸️ /pause <worker> — pause a worker\n\
▶️ /resume <worker> — resume a worker\n\
❓ /help — this message";

pub fn humanize_interval(secs: u64) -> String {
    if secs >= 3600 {
        let h = secs / 3600;
        let m = (secs % 3600) / 60;
        if m == 0 {
            format!("{h}h")
        } else {
            format!("{h}h {m}m")
        }
    } else if secs >= 60 {
        let m = secs / 60;
        let s = secs % 60;
        if s == 0 {
            format!("{m}m")
        } else {
            format!("{m}m {s}s")
        }
    } else {
        format!("{secs}s")
    }
}

pub fn humanize_number(n: i64) -> String {
    let digits = n.unsigned_abs().to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    if n < 0 {
        format!("-{out}")
    } else {
        out
    }
}

fn status_emoji(status: &AgentStatus) -> &'static str {
    match status {
        AgentStatus::Idle => "🟢",
        AgentStatus::Running => "🔄",
        AgentStatus::Paused => "⏸️",
        AgentStatus::Error => "🔴",
    }
}

pub fn source_emoji(source: &str) -> &'static str {
    match source {
        "rss" => "📰",
        "github" => "🚀",
        "jobs" => "💼",
        "health" => "🩺",
        "sentinel" => "🏠",
        "reminders" => "⏰",
        "digest" => "🌅",
        "weekly" => "📅",
        "weather" => "🌤️",
        "registries" => "📦",
        "calendar" => "🗓️",
        "uptime" => "📡",
        "certs" => "🔐",
        "webwatch" => "🌐",
        "inbox" => "📥",
        "sms" => "📱",
        "location" => "📍",
        "sky" => "🛰️",
        "plant" => "🌱",
        "noise" => "🔊",
        _ => "🔔",
    }
}

fn sorted_workers(workers: &[(String, AgentInfo)]) -> Vec<&(String, AgentInfo)> {
    let mut v: Vec<&(String, AgentInfo)> = workers.iter().collect();
    v.sort_by(|a, b| a.0.cmp(&b.0));
    v
}

pub fn format_status(
    node_name: &str,
    pending: i64,
    health: Option<&HealthSnapshot>,
    workers: &[(String, AgentInfo)],
) -> String {
    let mut lines: Vec<String> = vec![
        "📊 A10 status".to_string(),
        format!("Node: {node_name}"),
        format!("Workers: {}", workers.len()),
        format!("Pending notifications: {}", humanize_number(pending)),
        String::new(),
        "🩺 Health".to_string(),
        match health {
            Some(h) => h.to_status_line(),
            None => "n/a (no snapshot yet)".to_string(),
        },
        String::new(),
        "🤖 Workers".to_string(),
    ];
    for (name, info) in sorted_workers(workers) {
        lines.push(format!(
            "{} {} — {} · every {}",
            status_emoji(&info.last_status),
            name,
            info.last_status.as_str(),
            humanize_interval(info.interval_seconds)
        ));
    }
    lines.join("\n")
}

pub fn format_agents(workers: &[(String, AgentInfo)]) -> String {
    if workers.is_empty() {
        return "🤖 Workers\n\nNo workers registered.".to_string();
    }
    let mut lines: Vec<String> = vec!["🤖 Workers".to_string()];
    for (name, info) in sorted_workers(workers) {
        lines.push(String::new());
        lines.push(format!("{} {}", status_emoji(&info.last_status), name));
        let enabled = if info.enabled { "enabled" } else { "disabled" };
        lines.push(format!(
            "Status: {} · {} · every {}",
            info.last_status.as_str(),
            enabled,
            humanize_interval(info.interval_seconds)
        ));
        let last = info
            .last_execution
            .map(|t| t.format("%Y-%m-%d %H:%M UTC").to_string())
            .unwrap_or_else(|| "never".to_string());
        lines.push(format!("Last run: {last}"));
        if let Some(err) = &info.last_error {
            if !err.is_empty() {
                lines.push(format!("Last error: {err}"));
            }
        }
    }
    lines.join("\n")
}

pub fn format_digest(events: &[StoredEvent]) -> String {
    if events.is_empty() {
        return "📰 Latest events\n\nNo events recorded yet.".to_string();
    }
    let mut lines: Vec<String> = vec!["📰 Latest events".to_string(), String::new()];
    for ev in events {
        lines.push(format!(
            "• {} {} — {} priority · via {}",
            source_emoji(&ev.source),
            ev.title,
            capitalize(&ev.priority),
            ev.source
        ));
    }
    lines.join("\n")
}

pub fn format_reminders(reminders: &[crate::storage::repositories::Reminder]) -> String {
    if reminders.is_empty() {
        return "⏰ Reminders\n\nNo upcoming reminders. Add one with /remind 30m <text>".to_string();
    }
    let mut lines = vec!["⏰ Upcoming reminders".to_string(), String::new()];
    for r in reminders {
        let due = crate::timeutil::parse_utc_ts(&r.due_at)
            .map(|d| d.format("%Y-%m-%d %H:%M UTC").to_string())
            .unwrap_or_else(|| r.due_at.clone());
        lines.push(format!("• #{} {} — due {}", r.id, r.text, due));
    }
    lines.join("\n")
}

pub fn format_rules(rules: &[crate::storage::repositories::FeedbackRule], kind: &str) -> String {
    let (title, icon) = if kind == "pin" { ("Pinned patterns", "📌") } else { ("Muted patterns", "🔇") };
    if rules.is_empty() {
        return format!("{icon} {title}\n\nNone. Add with /{kind} <keyword> or /{kind} source:<name>");
    }
    let mut lines = vec![format!("{icon} {title}"), String::new()];
    for r in rules {
        lines.push(format!("• {}:{}", r.match_type, r.pattern));
    }
    lines.join("\n")
}

pub fn format_lan(devices: &[crate::storage::repositories::LanDevice]) -> String {
    if devices.is_empty() {
        return "🏠 LAN devices\n\nNone seen yet (sentinel may be disabled).".to_string();
    }
    let mut lines = vec!["🏠 LAN devices".to_string(), String::new()];
    for d in devices.iter().take(30) {
        lines.push(format!("• {} — {} (first {}, last {})", d.ip, d.mac, short_ts(&d.first_seen), short_ts(&d.last_seen)));
    }
    lines.join("\n")
}

fn short_ts(s: &str) -> String {
    crate::timeutil::parse_utc_ts(s)
        .map(|d| d.format("%m-%d %H:%M").to_string())
        .unwrap_or_else(|| s.to_string())
}

pub fn format_power(stats: &[crate::storage::repositories::SensorStats], new_lan: i64) -> String {
    let find = |kind: &str| stats.iter().find(|s| s.kind == kind).map(|s| s.count).unwrap_or(0);
    format!(
        "🔌 Power & network (7d)\n\nPower cuts: {}\nPower restored: {}\nInternet down events: {}\nInternet back events: {}\nNew LAN devices: {}",
        find("power_cut"),
        find("power_restored"),
        find("isp_down"),
        find("isp_up"),
        new_lan
    )
}

pub fn format_spend(
    totals7: (f64, f64, i64),
    totals30: (f64, f64, i64),
    recurring: &[crate::storage::repositories::RecurringMerchant],
) -> String {
    let money = |v: f64| format!("₹{}", humanize_number(v.round() as i64));
    let mut out = format!(
        "💸 Money tracker\n\nLast 7 days — spent {} · received {} ({} txns)\nLast 30 days — spent {} · received {} ({} txns)",
        money(totals7.0), money(totals7.1), totals7.2, money(totals30.0), money(totals30.1), totals30.2
    );
    if !recurring.is_empty() {
        out.push_str("\n\n🔁 Recurring debits (30d):");
        for m in recurring.iter().take(8) {
            out.push_str(&format!("\n• {} — {}× · {}", m.merchant, m.count, money(m.total_debit)));
        }
    }
    out
}

pub fn format_cost(stats: &AiUsageStats) -> String {
    format!(
        "💰 AI usage\n\nCalls: {}\nInput tokens: {}\nOutput tokens: {}\nLast model: {}",
        humanize_number(stats.calls),
        humanize_number(stats.input_tokens),
        humanize_number(stats.output_tokens),
        if stats.last_model.is_empty() { "n/a" } else { &stats.last_model }
    )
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
    fn humanizes_interval_and_number() {
        assert_eq!(humanize_interval(300), "5m");
        assert_eq!(humanize_interval(1800), "30m");
        assert_eq!(humanize_interval(3600), "1h");
        assert_eq!(humanize_interval(5400), "1h 30m");
        assert_eq!(humanize_interval(45), "45s");
        assert_eq!(humanize_number(1234567), "1,234,567");
        assert_eq!(humanize_number(0), "0");
    }

    #[test]
    fn formats_status_and_agents() {
        use crate::models::agent::AgentStatus;
        let mut gh = AgentInfo::new("github", true, 1800);
        gh.last_status = AgentStatus::Idle;
        let mut rss = AgentInfo::new("rss", true, 3600);
        rss.last_status = AgentStatus::Error;
        rss.last_error = Some("feed timeout".to_string());
        let workers = vec![("rss".to_string(), rss), ("github".to_string(), gh)];

        let health = HealthSnapshot {
            checked_at: chrono::Utc::now(),
            db_ok: true,
            network_ok: true,
            mem_used_percent: Some(42),
            battery_percent: Some(79),
            ..Default::default()
        };
        let status = format_status("a10", 0, Some(&health), &workers);
        assert!(status.contains("📊 A10 status"), "got:\n{status}");
        assert!(status.contains("🩺 Health"));
        assert!(status.contains("db=ok · network=ok · memory=42% · battery=79%"));
        assert!(status.contains("🟢 github — idle · every 30m"));
        assert!(status.contains("🔴 rss — error · every 1h"));
        assert!(!status.contains("1800s"));

        let agents = format_agents(&workers);
        assert!(agents.contains("🤖 Workers"));
        assert!(agents.contains("Last error: feed timeout"));
        assert!(agents.contains("enabled · every 30m"));

        let none_status = format_status("a10", 3, None, &[]);
        assert!(none_status.contains("n/a (no snapshot yet)"));
        assert!(none_status.contains("Pending notifications: 3"));
    }

    #[test]
    fn formats_digest_cost_and_help() {
        let events = vec![
            ev("rss", "new_article", "Post A", "d", "high", None),
            ev("github", "new_release", "o/r released v1", "d", "medium", None),
        ];
        let digest = format_digest(&events);
        assert!(digest.contains("📰 Latest events"));
        assert!(digest.contains("📰 Post A — High priority · via rss"));
        assert!(digest.contains("🚀 o/r released v1 — Medium priority · via github"));
        assert!(format_digest(&[]).contains("No events recorded yet."));

        let cost = format_cost(&AiUsageStats {
            calls: 1234,
            input_tokens: 56789,
            output_tokens: 1011,
            last_model: "allam-2-7b".to_string(),
        });
        assert!(cost.contains("💰 AI usage"));
        assert!(cost.contains("Calls: 1,234"));
        assert!(cost.contains("Input tokens: 56,789"));

        assert!(HELP_TEXT.contains("/status"));
        assert!(HELP_TEXT.contains("/pause"));
    }

    #[test]
    fn long_descriptions_are_capped() {
        let long = "x".repeat(5000);
        let out = format_event_notification(&ev("rss", "new_article", "T", &long, "low", None));
        assert!(out.chars().count() < 1500, "len={}", out.chars().count());
    }
}
