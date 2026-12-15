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
    // Layout: each section on its own line, sections separated by a blank
    // line (header / title / body / meta / link) — room to breathe, but
    // still short: no excerpt under an AI summary, no footer line.
    let enr = parse_description(&ev.description);
    let excerpt = clean_excerpt(&ev.source, &enr.excerpt);
    let summary = enr.summary.as_deref().map(|s| s.trim()).filter(|s| !s.is_empty());

    let mut sections: Vec<String> = vec![
        header_for(&ev.source, &ev.event_type).to_string(),
        truncate_chars(&ev.title, 140),
    ];

    if let Some(sum) = summary {
        sections.push(truncate_chars(sum, 220));
    } else if !excerpt.is_empty() && excerpt != ev.title {
        // Digest/weekly bodies are already-compact lists; let them breathe.
        let cap = if matches!(ev.source.as_str(), "digest" | "weekly") { 600 } else { 200 };
        sections.push(truncate_chars(&excerpt, cap));
    }

    let mut meta: Vec<String> = Vec::new();
    if let Some(cat) = &enr.category {
        meta.push(format!("📂 {cat}"));
    }
    if let Some(rel) = &enr.relevance {
        meta.push(format!("⭐ {rel}"));
    }
    if ev.source == "jobs" {
        if let Some(idx) = ev.description.find("Match: ") {
            let num: String = ev.description[idx + "Match: ".len()..]
                .chars()
                .take_while(|c| c.is_ascii_digit())
                .collect();
            if !num.is_empty() {
                meta.push(format!("🎯 {num}/100"));
            }
        }
    }
    if !meta.is_empty() {
        sections.push(meta.join(" · "));
    }

    if let Some(url) = &ev.url {
        if !url.trim().is_empty() {
            sections.push(format!("🔗 {}", url.trim()));
        }
    }

    sections.join("\n\n")
}

// ---------------------------------------------------------------------------
// Command reply formatting (/help, /status, /agents, /digest, /cost)
// ---------------------------------------------------------------------------

pub const HELP_TEXT: &str = "👋 A10 commands\n\n\
📊 /status — node & workers\n\
🤖 /agents — worker details\n\n\
📰 /digest — latest events\n\
📅 /weekly — weekly report\n\
💰 /cost — AI usage\n\n\
⏰ /remind 30m <text>\n\
📋 /reminders · ❌ /cancelreminder <id>\n\
🔇 /mute <keyword> · 📌 /pin <keyword>\n\n\
🚀 /wake <name>\n\
🏠 /lan — LAN devices\n\
🔌 /power — power/ISP history\n\
💸 /spend — money tracker\n\n\
🎙️ Send a voice note — I'll run it as a command\n\
💬 /chat <question> — or just ask in plain English\n\
📸 Send a photo — extracts text & tasks\n\
🎤 /record start | stop\n\
📸 /snapshot — camera photo now\n\
🔴 /live start | stop — live camera feed\n\n\
⏸️ /pause <worker>\n\
▶️ /resume <worker>\n\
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
    let pending_str = if pending > 0 {
        format!(" · {} pending", humanize_number(pending))
    } else {
        String::new()
    };
    let health_line = match health {
        Some(h) => h.to_status_line(),
        None => "n/a (no snapshot yet)".to_string(),
    };
    let mut worker_lines: Vec<String> = Vec::new();
    for (name, info) in sorted_workers(workers) {
        worker_lines.push(format!(
            "{} {} — {} · every {}",
            status_emoji(&info.last_status),
            name,
            info.last_status.as_str(),
            humanize_interval(info.interval_seconds)
        ));
    }
    let mut sections: Vec<String> = vec![
        format!("📊 {node_name} · {} workers{pending_str}", workers.len()),
        format!("🩺 Health\n{health_line}"),
    ];
    if !worker_lines.is_empty() {
        sections.push(format!("🤖 Workers\n{}", worker_lines.join("\n")));
    }
    sections.join("\n\n")
}

pub fn format_agents(workers: &[(String, AgentInfo)]) -> String {
    if workers.is_empty() {
        return "🤖 Workers\n\nNo workers registered.".to_string();
    }
    let mut sections: Vec<String> = vec![format!("🤖 Workers ({})", workers.len())];
    for (name, info) in sorted_workers(workers) {
        let last = info
            .last_execution
            .map(|t| t.format("%m-%d %H:%M").to_string())
            .unwrap_or_else(|| "never".to_string());
        let off = if info.enabled { "" } else { " · off" };
        let mut block = format!(
            "{} {} — {} · every {}{off} · last {last}",
            status_emoji(&info.last_status),
            name,
            info.last_status.as_str(),
            humanize_interval(info.interval_seconds)
        );
        if let Some(err) = info.last_error.as_deref().filter(|e| !e.trim().is_empty()) {
            block.push_str(&format!("\n⚠ {}", truncate_chars(err, 60)));
        }
        sections.push(block);
    }
    sections.join("\n\n")
}

pub fn format_digest(events: &[StoredEvent]) -> String {
    if events.is_empty() {
        return "📰 Latest events\n\nNo events yet.".to_string();
    }
    let items: Vec<String> = events
        .iter()
        .map(|ev| {
            format!(
                "• {} {} — {} · {}",
                source_emoji(&ev.source),
                truncate_chars(&ev.title, 70),
                capitalize(&ev.priority),
                ev.source
            )
        })
        .collect();
    format!("📰 Latest events\n\n{}", items.join("\n"))
}

pub fn format_reminders(reminders: &[crate::storage::repositories::Reminder]) -> String {
    if reminders.is_empty() {
        return "⏰ Reminders\n\nNo upcoming reminders.\nAdd one: /remind 30m <text>".to_string();
    }
    let items: Vec<String> = reminders
        .iter()
        .map(|r| {
            let due = crate::timeutil::parse_utc_ts(&r.due_at)
                .map(|d| d.format("%m-%d %H:%M").to_string())
                .unwrap_or_else(|| r.due_at.clone());
            format!("• #{} {} — {}", r.id, truncate_chars(&r.text, 60), due)
        })
        .collect();
    format!("⏰ Reminders\n\n{}", items.join("\n"))
}

pub fn format_rules(rules: &[crate::storage::repositories::FeedbackRule], kind: &str) -> String {
    let (title, icon) = if kind == "pin" { ("Pinned patterns", "📌") } else { ("Muted patterns", "🔇") };
    if rules.is_empty() {
        return format!("{icon} {title}\n\nNone yet — /{kind} <kw>");
    }
    let mut lines = vec![format!("{icon} {title}"), String::new()];
    for r in rules {
        lines.push(format!("• {}:{}", r.match_type, r.pattern));
    }
    lines.join("\n")
}

pub fn format_lan(devices: &[crate::storage::repositories::LanDevice]) -> String {
    if devices.is_empty() {
        return "🏠 LAN devices\n\nNone seen yet (sentinel off?)".to_string();
    }
    let items: Vec<String> = devices
        .iter()
        .take(15)
        .map(|d| format!("• {} {} · {}", d.ip, d.mac, short_ts(&d.last_seen)))
        .collect();
    format!("🏠 LAN devices ({})\n\n{}", devices.len(), items.join("\n"))
}

fn short_ts(s: &str) -> String {
    crate::timeutil::parse_utc_ts(s)
        .map(|d| d.format("%m-%d %H:%M").to_string())
        .unwrap_or_else(|| s.to_string())
}

pub fn format_power(stats: &[crate::storage::repositories::SensorStats], new_lan: i64) -> String {
    let get = |kind: &str| stats.iter().find(|s| s.kind == kind);
    let mins = |kind: &str| get(kind).map(|s| (s.avg.unwrap_or(0.0) * s.count as f64) as i64).unwrap_or(0);
    let cnt = |kind: &str| get(kind).map(|s| s.count).unwrap_or(0);
    format!(
        "🔌 Power & ISP — last 7 days\n\nPower cuts: {} ({}m total)\n\nInternet down: {} ({}m total)\n\nNew LAN devices: {}",
        cnt("power_cut"), mins("power_cut"),
        cnt("isp_down"), mins("isp_up"),
        new_lan
    )
}

pub fn format_spend(
    totals7: (f64, f64, i64),
    totals30: (f64, f64, i64),
    recurring: &[crate::storage::repositories::RecurringMerchant],
) -> String {
    let money = |v: f64| format!("₹{}", humanize_number(v.round() as i64));
    let mut sections: Vec<String> = vec![
        "💸 Money tracker".to_string(),
        format!(
            "Last 7 days\nSpent {} · Received {} ({} txns)",
            money(totals7.0), money(totals7.1), totals7.2
        ),
        format!(
            "Last 30 days\nSpent {} · Received {} ({} txns)",
            money(totals30.0), money(totals30.1), totals30.2
        ),
    ];
    if !recurring.is_empty() {
        let items: Vec<String> = recurring
            .iter()
            .take(5)
            .map(|m| format!("• {} — {}× · {}", m.merchant, m.count, money(m.total_debit)))
            .collect();
        sections.push(format!("🔁 Recurring debits\n{}", items.join("\n")));
    }
    sections.join("\n\n")
}

pub fn format_cost(stats: &AiUsageStats) -> String {
    format!(
        "💰 AI usage\n\nCalls: {}\n\nTokens: {} in · {} out\n\nModel: {}",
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
        assert!(!out.contains("🤖 AI summary"), "heading clutter removed:\n{out}");
        assert!(out.contains("\n\n"), "sections must be blank-line separated:\n{out}");
        assert!(out.lines().count() <= 10, "alert stays short:\n{out}");
        assert!(out.contains("Rust 1.100.1 is out"));
        assert!(out.contains("📂 software release · ⭐ High"));
        
        assert!(out.contains("🔗 https://blog.rust-lang.org/x"));
        assert!(!out.contains("priority"), "footer clutter removed:\n{out}");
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
        assert!(!out.contains("priority"));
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
        assert!(status.contains("📊 a10 · 2 workers"), "got:\n{status}");
        assert!(status.contains("🩺 Health"));
        assert!(status.contains("db=ok · net=ok · mem=42% · batt=79%"));
        assert!(status.contains("🟢 github — idle · every 30m"));
        assert!(status.contains("🔴 rss — error · every 1h"));
        assert!(!status.contains("1800s"));

        let agents = format_agents(&workers);
        assert!(agents.contains("🤖 Workers"));
        assert!(agents.contains("⚠ feed timeout"));
        assert!(agents.contains("🟢 github — idle · every 30m · last"));

        let none_status = format_status("a10", 3, None, &[]);
        assert!(none_status.contains("🩺 Health"));
        assert!(none_status.contains("n/a (no snapshot yet)"));
        assert!(none_status.contains("3 pending"));
    }

    #[test]
    fn formats_digest_cost_and_help() {
        let events = vec![
            ev("rss", "new_article", "Post A", "d", "high", None),
            ev("github", "new_release", "o/r released v1", "d", "medium", None),
        ];
        let digest = format_digest(&events);
        assert!(digest.contains("📰 Latest"));
        assert!(digest.contains("📰 Post A — High · rss"));
        assert!(digest.contains("🚀 o/r released v1 — Medium · github"));
        assert!(format_digest(&[]).contains("No events yet."));

        let cost = format_cost(&AiUsageStats {
            calls: 1234,
            input_tokens: 56789,
            output_tokens: 1011,
            last_model: "allam-2-7b".to_string(),
        });
        assert!(cost.contains("💰 AI usage"));
        assert!(cost.contains("Calls: 1,234"));
        
        assert!(cost.contains("56,789 in · 1,011 out"));

        assert!(HELP_TEXT.contains("/status"));
        assert!(HELP_TEXT.contains("/pause"));
        assert!(HELP_TEXT.lines().count() <= 30, "help stays scannable:\n{HELP_TEXT}");
        assert!(HELP_TEXT.contains("\n\n📊"), "help groups separated by blank lines");
    }

    #[test]
    fn long_descriptions_are_capped() {
        let long = "x".repeat(5000);
        let out = format_event_notification(&ev("rss", "new_article", "T", &long, "low", None));
        assert!(out.chars().count() < 1500, "len={}", out.chars().count());
    }
}
