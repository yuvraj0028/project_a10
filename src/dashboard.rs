//! Ambient dashboard: tiny read-only HTTP page (no extra dependencies).
//! Binds to DASHBOARD_ADDR (default 127.0.0.1:8080) — keep it off the LAN
//! unless you accept that anyone on your Wi-Fi can view it (no auth).

use crate::monitoring::health::HealthSnapshot;
use crate::storage::repositories::{self, StoredEvent};
use crate::storage::sqlite::DbPool;
use anyhow::{Context, Result};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::watch;

pub fn escape_html(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}

pub fn render_dashboard(
    health: Option<&HealthSnapshot>,
    events: &[StoredEvent],
    weather_summary: Option<&str>,
    pending_reminders: i64,
    ai_calls: i64,
) -> String {
    let health_line = match health {
        Some(h) => escape_html(&h.to_status_line()),
        None => "n/a (no snapshot yet)".to_string(),
    };
    let mut event_rows = String::new();
    for ev in events.iter().take(15) {
        event_rows.push_str(&format!(
            "<li><b>{}</b> {} — <i>{}</i></li>",
            escape_html(&ev.source),
            escape_html(&ev.title),
            escape_html(&ev.priority)
        ));
    }
    if event_rows.is_empty() {
        event_rows = "<li>No events yet.</li>".to_string();
    }
    let weather = weather_summary.map(escape_html).unwrap_or_else(|| "n/a".to_string());
    format!(
        r#"<!doctype html>
<html lang="en"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>A10 Node Dashboard</title>
<style>body{{font-family:system-ui,sans-serif;background:#0f172a;color:#e2e8f0;margin:2rem}}
h1{{font-size:1.4rem}} .card{{background:#1e293b;border-radius:12px;padding:1rem 1.25rem;margin:1rem 0}}
li{{margin:.35rem 0}} code{{color:#93c5fd}}</style>
</head><body>
<h1>📱 A10 Node</h1>
<div class="card"><h2>🩺 Health</h2><p><code>{health}</code></p>
<p>⏰ Pending reminders: {pending} · 🤖 AI calls: {ai}</p></div>
<div class="card"><h2>🌤️ Weather</h2><p>{weather}</p></div>
<div class="card"><h2>📹 Live camera</h2><p><a href="/stream" style="color:#93c5fd">Watch live feed (/stream)</a> — MJPEG from the phone camera; needs unlocked screen + Termux:API camera permission.</p></div>
<div class="card"><h2>📰 Latest events</h2><ul>{rows}</ul></div>
</body></html>"#,
        health = health_line,
        pending = pending_reminders,
        ai = ai_calls,
        weather = weather,
        rows = event_rows
    )
}

fn weather_summary(json: Option<&str>) -> Option<String> {
    let json = json?;
    let v: serde_json::Value = serde_json::from_str(json).ok()?;
    let temp = v.get("temperature_c")?.as_f64()?;
    let code = v.get("weather_code").and_then(|c| c.as_i64()).unwrap_or(0);
    let desc = crate::agents::weather::weather_code_desc(code);
    let hi = v.get("temp_max_c").and_then(|x| x.as_f64()).map(|x| format!("hi {:.0}°", x)).unwrap_or_default();
    let rain = v.get("rain_prob_max_percent").and_then(|x| x.as_f64()).map(|x| format!(" · rain {:.0}%", x)).unwrap_or_default();
    let aqi = v.get("aqi_us").and_then(|x| x.as_f64()).map(|x| format!(" · AQI {:.0}", x)).unwrap_or_default();
    Some(format!("{:.0}°C {desc} {hi}{rain}{aqi}", temp))
}

/// MJPEG live stream: capture a camera frame, send as multipart chunk,
/// repeat (~1 fps + capture latency) until the client disconnects or
/// 5 minutes elapse. Needs the phone screen unlocked (camera intent).
async fn handle_stream(mut stream: tokio::net::TcpStream) {
    let header = "HTTP/1.1 200 OK\r\nContent-Type: multipart/x-mixed-replace; boundary=frame\r\nCache-Control: no-cache\r\nConnection: close\r\n\r\n";
    if stream.write_all(header.as_bytes()).await.is_err() {
        return;
    }
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let frame_path = std::path::PathBuf::from("data/recordings")
        .join(format!("stream-{}.jpg", nanos % 1_000_000_000));
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(300);
    let mut failures = 0u32;
    while std::time::Instant::now() < deadline {
        match crate::device::capture_photo(&frame_path).await {
            Ok(()) => {
                failures = 0;
                if let Ok(bytes) = tokio::fs::read(&frame_path).await {
                    let part_header = format!(
                        "--frame\r\nContent-Type: image/jpeg\r\nContent-Length: {}\r\n\r\n",
                        bytes.len()
                    );
                    if stream.write_all(part_header.as_bytes()).await.is_err() {
                        break;
                    }
                    if stream.write_all(&bytes).await.is_err() {
                        break;
                    }
                    if stream.write_all(b"\r\n").await.is_err() {
                        break;
                    }
                    if stream.flush().await.is_err() {
                        break;
                    }
                }
            }
            Err(e) => {
                failures += 1;
                tracing::debug!(error = %e, failures, "dashboard stream capture failed");
                if failures >= 10 {
                    break;
                }
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    }
    let _ = tokio::fs::remove_file(&frame_path).await;
}

async fn handle_conn(mut stream: tokio::net::TcpStream, db: DbPool) {
    let mut buf = vec![0u8; 8192];
    let n = match tokio::time::timeout(std::time::Duration::from_secs(5), stream.read(&mut buf)).await {
        Ok(Ok(n)) => n,
        _ => return,
    };
    let request = String::from_utf8_lossy(&buf[..n]).to_string();
    let first_line = request.lines().next().unwrap_or("");
    let mut parts = first_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let path = parts.next().unwrap_or("/");
    if method == "GET" && path == "/stream" {
        handle_stream(stream).await;
        return;
    }
    let (status, body) = if method == "GET" && (path == "/" || path == "/index.html") {
        let health_json = repositories::get_worker_state(&db, "health", "snapshot").await.ok().flatten();
        let health = health_json
            .as_deref()
            .and_then(|j| serde_json::from_str::<HealthSnapshot>(j).ok());
        let events = repositories::recent_events(&db, 15).await.unwrap_or_default();
        let weather_json = repositories::get_worker_state(&db, "weather", "snapshot").await.ok().flatten();
        let pending = repositories::list_reminders(&db, "pending", 500).await.map(|v| v.len() as i64).unwrap_or(0);
        let ai_calls = repositories::ai_usage_stats(&db).await.map(|s| s.calls).unwrap_or(0);
        let summary = weather_summary(weather_json.as_deref());
        (
            "200 OK".to_string(),
            render_dashboard(health.as_ref(), &events, summary.as_deref(), pending, ai_calls),
        )
    } else if method == "GET" && path == "/healthz" {
        ("200 OK".to_string(), "ok".to_string())
    } else {
        ("404 Not Found".to_string(), "not found".to_string())
    };
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(response.as_bytes()).await;
    let _ = stream.flush().await;
}

/// True when the bind address is loopback-only (127.0.0.1 / localhost / ::1).
pub fn is_loopback_bind(addr: &str) -> bool {
    let host = addr.rsplit_once(':').map(|(h, _)| h).unwrap_or(addr);
    matches!(host, "127.0.0.1" | "localhost" | "::1" | "[::1]")
}

pub fn spawn_dashboard(
    addr: String,
    db: DbPool,
    mut shutdown: watch::Receiver<bool>,
) -> Result<tokio::task::JoinHandle<()>> {
    if !is_loopback_bind(&addr) {
        tracing::warn!(addr = %addr, "dashboard bound beyond loopback WITHOUT authentication — anyone on the network can view it (including /stream)");
    }
    let listener = std::net::TcpListener::bind(&addr).with_context(|| format!("bind dashboard {addr}"))?;
    listener.set_nonblocking(true).ok();
    let std_listener = listener;
    Ok(tokio::spawn(async move {
        let listener = match tokio::net::TcpListener::from_std(std_listener) {
            Ok(l) => l,
            Err(e) => {
                tracing::error!(error = %e, "dashboard listener init failed");
                return;
            }
        };
        loop {
            tokio::select! {
                accepted = listener.accept() => {
                    if let Ok((stream, _)) = accepted {
                        tokio::spawn(handle_conn(stream, db.clone()));
                    }
                }
                changed = shutdown.changed() => {
                    if changed.is_err() || *shutdown.borrow() {
                        tracing::info!("dashboard stopping");
                        break;
                    }
                }
            }
        }
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_and_renders() {
        assert_eq!(escape_html("<script>\"&'"), "&lt;script&gt;&quot;&amp;&#39;");
        let health = HealthSnapshot { db_ok: true, network_ok: true, battery_percent: Some(80), ..Default::default() };
        let events = vec![StoredEvent {
            source: "rss".into(),
            event_type: "new_article".into(),
            title: "<b>Bold</b> title".into(),
            description: "d".into(),
            priority: "low".into(),
            url: None,
        }];
        let html = render_dashboard(Some(&health), &events, Some("31°C rain"), 3, 42);
        assert!(html.contains("A10 Node"));
        assert!(html.contains("&lt;b&gt;Bold&lt;/b&gt;"));
        assert!(!html.contains("<b>Bold</b>"));
        assert!(html.contains("31°C rain"));
        assert!(html.contains("Pending reminders: 3"));
        assert!(html.contains("/stream"));
        assert!(is_loopback_bind("127.0.0.1:8080"));
        assert!(is_loopback_bind("localhost:8080"));
        assert!(is_loopback_bind("[::1]:8080"));
        assert!(!is_loopback_bind("0.0.0.0:8080"));
        assert!(!is_loopback_bind("192.168.1.42:8080"));
    }
}
