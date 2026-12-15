//! Termux:API / device helpers. Every helper degrades gracefully (None/false)
//! when the Termux:API app or the underlying command is absent — the node
//! runs fine on any Linux box, sensors simply stay silent.
//!
//! Pure parsers (battery JSON, /proc/net/arp, /proc/net/route, ffmpeg volume,
//! openssl enddate, Goertzel, haversine, magic packet, base64) are unit
//! tested; the process-spawning wrappers are thin.

use anyhow::{Context, Result};
use std::time::Duration;

// ---------------------------------------------------------------------------
// Command runner
// ---------------------------------------------------------------------------

pub async fn run_cmd(program: &str, args: &[&str], timeout_secs: u64) -> Option<String> {
    let out = tokio::time::timeout(
        Duration::from_secs(timeout_secs.max(1)),
        tokio::process::Command::new(program)
            .args(args)
            .kill_on_drop(true)
            .output(),
    )
    .await
    .ok()?
    .ok()?;
    if out.status.success() {
        Some(String::from_utf8_lossy(&out.stdout).to_string())
    } else {
        None
    }
}

pub fn command_exists(program: &str) -> bool {
    // PATH lookup without extra crates.
    let path_var = std::env::var_os("PATH").unwrap_or_default();
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(program);
        if candidate.is_file() {
            return true;
        }
    }
    false
}

// ---------------------------------------------------------------------------
// Battery (Termux:API json + sysfs fallback handled by caller/health)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub struct BatteryInfo {
    pub percentage: Option<i64>,
    pub plugged: Option<bool>,
    pub status: Option<String>, // Charging|Discharging|Full|...
}

pub fn parse_battery_info(text: &str) -> BatteryInfo {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(text) else {
        return BatteryInfo { percentage: None, plugged: None, status: None };
    };
    let percentage = v
        .get("percentage")
        .and_then(|p| p.as_i64().or_else(|| p.as_f64().map(|f| f as i64)));
    let plugged = v.get("plugged").and_then(|p| {
        p.as_bool().or_else(|| {
            p.as_str().map(|s| {
                let s = s.to_lowercase();
                s.contains("true") || s.contains("ac") || s.contains("usb") || s == "1"
            })
        })
    });
    let status = v
        .get("status")
        .and_then(|s| s.as_str())
        .map(|s| s.to_string());
    BatteryInfo { percentage, plugged, status }
}

pub async fn battery_info() -> BatteryInfo {
    if let Some(text) = run_cmd("termux-battery-status", &[], 3).await {
        if let Some(info) = parse_battery_info_opt(&text) {
            return info;
        }
    }
    let pct = tokio::fs::read_to_string("/sys/class/power_supply/battery/capacity")
        .await
        .ok()
        .and_then(|s| s.trim().parse::<i64>().ok());
    let plugged = tokio::fs::read_to_string("/sys/class/power_supply/battery/status")
        .await
        .ok()
        .map(|s| {
            let s = s.trim().to_lowercase();
            s.contains("charging") || s.contains("full")
        });
    BatteryInfo { percentage: pct, plugged, status: None }
}

fn parse_battery_info_opt(text: &str) -> Option<BatteryInfo> {
    let info = parse_battery_info(text);
    if info.percentage.is_some() { Some(info) } else { None }
}

// ---------------------------------------------------------------------------
// Wi-Fi / location
// ---------------------------------------------------------------------------

pub fn parse_wifi_ssid(text: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(text).ok()?;
    let ssid = v.get("ssid")?.as_str()?.trim().trim_matches('"');
    if ssid.is_empty() || ssid == "<unknown ssid>" { None } else { Some(ssid.to_string()) }
}

pub async fn wifi_ssid() -> Option<String> {
    let text = run_cmd("termux-wifi-connectioninfo", &[], 3).await?;
    parse_wifi_ssid(&text)
}

pub fn is_home_wifi(current: Option<&str>, expected: Option<&str>) -> bool {
    match (current, expected) {
        (Some(c), Some(e)) => c.trim().eq_ignore_ascii_case(e.trim()),
        // No expected SSID configured: don't claim to be home.
        _ => false,
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct GeoFix {
    pub latitude: f64,
    pub longitude: f64,
    pub accuracy_m: Option<f64>,
}

pub fn parse_location(text: &str) -> Option<GeoFix> {
    let v: serde_json::Value = serde_json::from_str(text).ok()?;
    let latitude = v.get("latitude")?.as_f64()?;
    let longitude = v.get("longitude")?.as_f64()?;
    let accuracy_m = v.get("accuracy").and_then(|a| a.as_f64());
    Some(GeoFix { latitude, longitude, accuracy_m })
}

pub async fn location_fix() -> Option<GeoFix> {
    // Network provider is faster/cheaper indoors; termux-location prints JSON.
    let text = run_cmd("termux-location", &["-p", "network"], 15).await
        .or(run_cmd("termux-location", &[], 15).await)?;
    parse_location(&text)
}

// ---------------------------------------------------------------------------
// Feedback actuators (fire-and-forget)
// ---------------------------------------------------------------------------

pub async fn tts_speak(text: &str) -> bool {
    if !command_exists("termux-tts-speak") {
        return false;
    }
    // Cap spoken length; nobody wants a 5-minute briefing.
    let capped: String = text.chars().take(600).collect();
    tokio::process::Command::new("termux-tts-speak")
        .arg(&capped)
        .kill_on_drop(true)
        .spawn()
        .map(|_| true)
        .unwrap_or(false)
}

pub async fn vibrate_ms(ms: u64) -> bool {
    if !command_exists("termux-vibrate") {
        return false;
    }
    tokio::process::Command::new("termux-vibrate")
        .arg("-d")
        .arg(ms.to_string())
        .kill_on_drop(true)
        .spawn()
        .map(|_| true)
        .unwrap_or(false)
}

pub async fn torch(on: bool) -> bool {
    let cmd = if on { "termux-torch" } else { "termux-torch" };
    if !command_exists(cmd) {
        return false;
    }
    let mut c = tokio::process::Command::new(cmd);
    if !on {
        c.arg("off");
    }
    c.kill_on_drop(true).spawn().map(|_| true).unwrap_or(false)
}

/// Flash pattern for critical alerts (best-effort, never blocks pipeline).
pub async fn torch_alert_pattern() {
    if !command_exists("termux-torch") {
        return;
    }
    tokio::spawn(async {
        for _ in 0..3 {
            let _ = torch(true).await;
            tokio::time::sleep(Duration::from_millis(200)).await;
            let _ = torch(false).await;
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    });
}

// ---------------------------------------------------------------------------
// Camera / microphone
// ---------------------------------------------------------------------------

pub const CAMERA_HINT: &str = "unlock the phone screen, keep Termux in the foreground, grant Camera permission to the Termux:API app (Settings → Apps → Termux:API → Permissions → Camera), and set its Battery to Unrestricted";

/// Make a path absolute using the process cwd. The Termux:API app may
/// resolve relative output paths against its own directory, so camera
/// capture always receives an absolute `-o` path.
pub fn absolute_path(path: &std::path::Path) -> std::path::PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_default()
            .join(path)
    }
}

pub async fn capture_photo(path: &std::path::Path) -> Result<()> {
    if !command_exists("termux-camera-photo") {
        let path_env: String = std::env::var("PATH").unwrap_or_default().chars().take(200).collect();
        anyhow::bail!(
            "termux-camera-photo not found in PATH ({path_env}) — install it with: pkg install termux-api (plus the Termux:API app)"
        );
    }
    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent).await.ok();
    }
    let abs = absolute_path(path);
    let mut last_err = String::from("unknown error");
    // Attempts: default camera, retry default (warm-up), then front camera
    // (some devices fail the back-camera intent path). 30s per attempt.
    for attempt in 0..3 {
        let _ = tokio::fs::remove_file(&abs).await;
        // Real usage: termux-camera-photo [-c camera-id] output-file
        // (positional output, numeric ID: 0 = back, 1 = front). There is no -o.
        let mut command = tokio::process::Command::new("termux-camera-photo");
        command.kill_on_drop(true);
        if attempt == 2 {
            command.arg("-c").arg("1");
        }
        command.arg(&abs);
        let attempt_result = tokio::time::timeout(
            Duration::from_secs(30),
            command.output(),
        )
        .await;
        match attempt_result {
            Err(_) => {
                last_err = "timed out after 30s waiting for the camera".to_string();
            }
            Ok(Err(e)) => {
                last_err = format!("could not run termux-camera-photo: {e}");
            }
            Ok(Ok(out)) => {
                // Termux:API reports many failures as JSON on stdout (and can
                // exit 0 while returning an "error" field) — surface both
                // streams instead of masking them behind a bare exit status.
                let stdout_text: String = String::from_utf8_lossy(&out.stdout).chars().take(300).collect();
                let stderr_text: String = String::from_utf8_lossy(&out.stderr).chars().take(200).collect();
                if !out.status.success() {
                    last_err = format!(
                        "exit {} (stdout: {} | stderr: {})",
                        out.status,
                        stdout_text.trim(),
                        stderr_text.trim()
                    );
                } else if stdout_text.to_lowercase().contains("error") {
                    last_err = format!("camera reported error: {}", stdout_text.trim());
                } else {
                    match validate_captured_file(&abs).await {
                        Ok(()) => return Ok(()),
                        Err(e) => last_err = e.to_string(),
                    }
                }
            }
        }
        tracing::warn!(attempt, error = %last_err, path = %abs.display(), "camera capture attempt failed");
        if attempt < 2 {
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    }
    anyhow::bail!("termux-camera-photo failed: {last_err} — {CAMERA_HINT}")
}

/// The camera intent can "succeed" yet produce no file (locked screen /
/// missing permission) — treat empty/missing output as a clear failure.
pub async fn validate_captured_file(path: &std::path::Path) -> Result<()> {
    match tokio::fs::metadata(path).await {
        Ok(meta) if meta.len() > 0 => Ok(()),
        _ => anyhow::bail!("termux-camera-photo produced no image — {CAMERA_HINT}"),
    }
}

/// Record `seconds` of audio to `path` via Termux:API. Returns path on success.
pub async fn record_audio(path: &std::path::Path, seconds: u64) -> Result<()> {
    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent).await.ok();
    }
    let out = tokio::time::timeout(
        Duration::from_secs(seconds + 10),
        tokio::process::Command::new("termux-microphone-record")
            .arg("-f")
            .arg(path)
            .arg("-d")
            .arg(seconds.to_string())
            .kill_on_drop(true)
            .output(),
    )
    .await
    .context("termux-microphone-record timed out")??;
    if !out.status.success() {
        anyhow::bail!("termux-microphone-record failed");
    }
    Ok(())
}

/// Decode an audio file to mono 8 kHz s16le samples using ffmpeg (stdout).
pub async fn decode_to_samples(path: &std::path::Path) -> Option<Vec<i16>> {
    if !command_exists("ffmpeg") {
        return None;
    }
    let out = tokio::time::timeout(
        Duration::from_secs(15),
        tokio::process::Command::new("ffmpeg")
            .args(["-v", "error", "-i"])
            .arg(path)
            .args(["-f", "s16le", "-ar", "8000", "-ac", "1", "-"])
            .kill_on_drop(true)
            .output(),
    )
    .await
    .ok()?
    .ok()?;
    if !out.status.success() || out.stdout.len() < 2 {
        return None;
    }
    Some(
        out.stdout
            .chunks_exact(2)
            .map(|c| i16::from_le_bytes([c[0], c[1]]))
            .collect(),
    )
}

/// Record briefly and decode to samples (used by smoke + noise workers).
pub async fn sample_microphone(seconds: u64, work_path: &std::path::Path) -> Option<Vec<i16>> {
    record_audio(work_path, seconds).await.ok()?;
    let samples = decode_to_samples(work_path).await;
    let _ = tokio::fs::remove_file(work_path).await; // privacy: never retain samples
    samples
}

// ---------------------------------------------------------------------------
// LAN: /proc/net/arp + /proc/net/route
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub struct ArpEntry {
    pub ip: String,
    pub mac: String,
}

pub fn parse_arp(content: &str) -> Vec<ArpEntry> {
    let mut out = Vec::new();
    for line in content.lines().skip(1) {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.len() < 6 {
            continue;
        }
        let ip = fields[0].to_string();
        let mac = fields[3].to_lowercase();
        // Ignore incomplete entries (00:00:00:00:00:00) and non-IP first fields.
        if mac == "00:00:00:00:00:00" || !ip.contains('.') {
            continue;
        }
        out.push(ArpEntry { ip, mac });
    }
    out
}

pub async fn arp_entries() -> Vec<ArpEntry> {
    match tokio::fs::read_to_string("/proc/net/arp").await {
        Ok(c) => parse_arp(&c),
        Err(_) => vec![],
    }
}

/// Default gateway from /proc/net/route (little-endian hex, Icelake flag 0003).
pub fn parse_default_gateway(content: &str) -> Option<String> {
    for line in content.lines().skip(1) {
        let f: Vec<&str> = line.split_whitespace().collect();
        if f.len() >= 3 && f[1] == "00000000" && f[2] != "00000000" {
            return hex_le_to_ipv4(f[2]);
        }
    }
    None
}

pub fn hex_le_to_ipv4(hex: &str) -> Option<String> {
    if hex.len() != 8 {
        return None;
    }
    let mut octets = [0u8; 4];
    for i in 0..4 {
        let byte_str = &hex[i * 2..i * 2 + 2];
        octets[3 - i] = u8::from_str_radix(byte_str, 16).ok()?;
    }
    Some(octets.iter().map(|o| o.to_string()).collect::<Vec<_>>().join("."))
}

pub async fn default_gateway() -> Option<String> {
    let c = tokio::fs::read_to_string("/proc/net/route").await.ok()?;
    parse_default_gateway(&c)
}

// ---------------------------------------------------------------------------
// Wake-on-LAN
// ---------------------------------------------------------------------------

pub fn parse_mac(mac: &str) -> Option<[u8; 6]> {
    let clean: String = mac.chars().filter(|c| !c.is_whitespace()).collect();
    let parts: Vec<&str> = clean.split(|c| c == ':' || c == '-').collect();
    if parts.len() != 6 {
        return None;
    }
    let mut out = [0u8; 6];
    for (i, p) in parts.iter().enumerate() {
        out[i] = u8::from_str_radix(p, 16).ok()?;
    }
    Some(out)
}

pub fn magic_packet(mac: &[u8; 6]) -> [u8; 102] {
    let mut pkt = [0u8; 102];
    pkt[0..6].fill(0xFF);
    for i in 0..16 {
        pkt[6 + i * 6..6 + (i + 1) * 6].copy_from_slice(mac);
    }
    pkt
}

pub async fn wake_on_lan(mac: &str) -> Result<()> {
    let mac_bytes = parse_mac(mac).context("invalid MAC address")?;
    let pkt = magic_packet(&mac_bytes);
    let socket = tokio::net::UdpSocket::bind("0.0.0.0:0").await.context("bind udp")?;
    socket.set_broadcast(true).ok();
    socket
        .send_to(&pkt, "255.255.255.255:9")
        .await
        .context("send wake packet")?;
    Ok(())
}

/// Parse "name=AA:BB:CC:DD:EE:FF" target lists.
pub fn parse_named_mac_targets(entries: &[String]) -> Vec<(String, String)> {
    entries
        .iter()
        .filter_map(|e| {
            let (name, mac) = e.split_once('=')?;
            let mac = mac.trim().to_string();
            if parse_mac(&mac).is_some() {
                Some((name.trim().to_string(), mac))
            } else {
                None
            }
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Signal processing: Goertzel (smoke-alarm beep ~3.1 kHz), ffmpeg volume
// ---------------------------------------------------------------------------

/// Normalized Goertzel power at `freq_hz` for mono `sample_rate` samples.
/// Returns power in [0, ~1] relative to full-scale (very rough but stable
/// for ratio comparisons).
pub fn goertzel_power(samples: &[i16], freq_hz: f64, sample_rate: f64) -> f64 {
    if samples.is_empty() || sample_rate <= 0.0 {
        return 0.0;
    }
    let k = (samples.len() as f64 * freq_hz / sample_rate).round();
    let w = 2.0 * std::f64::consts::PI * k / samples.len() as f64;
    let coeff = 2.0 * w.cos();
    let (mut s_prev, mut s_prev2) = (0.0f64, 0.0f64);
    for &s in samples {
        let cur = (s as f64) + coeff * s_prev - s_prev2;
        s_prev2 = s_prev;
        s_prev = cur;
    }
    let power = s_prev2 * s_prev2 + s_prev * s_prev - coeff * s_prev * s_prev2;
    // Normalize by (N/2)^2 * fullscale^2 so a full-scale sine ~= 1.
    let n = samples.len() as f64;
    let norm = (n / 2.0) * 32768.0;
    (power.max(0.0) / (norm * norm).max(1.0)).sqrt()
}

/// True when the 3.1 kHz smoke-alarm tone dominates the spectrum.
pub fn looks_like_smoke_alarm(samples: &[i16], sample_rate: f64) -> bool {
    if samples.len() < 800 {
        return false;
    }
    let tone = goertzel_power(samples, 3100.0, sample_rate);
    let low = goertzel_power(samples, 500.0, sample_rate);
    let high = goertzel_power(samples, 1500.0, sample_rate);
    tone > 0.08 && tone > low * 3.0 && tone > high * 3.0
}

/// Parse `mean_volume: -23.4 dB` from ffmpeg volumedetect stderr.
pub fn parse_volumedetect_db(stderr: &str) -> Option<f64> {
    for line in stderr.lines() {
        if let Some(idx) = line.find("mean_volume:") {
            let rest = line[idx + "mean_volume:".len()..].trim();
            let num: String = rest
                .chars()
                .take_while(|c| c.is_ascii_digit() || *c == '-' || *c == '.')
                .collect();
            if let Ok(v) = num.parse::<f64>() {
                return Some(v);
            }
        }
    }
    None
}

/// ISO-BMFF major brand from an MP4/3GP/M4A header (bytes 8..12), e.g.
/// "3gp4" (AMR in 3GP — Whisper rejects), "M4A " / "mp42" (AAC — accepted
/// as .mp4). None for non-ftyp data (wav/ogg/mp3-magic files).
pub fn container_brand(bytes: &[u8]) -> Option<String> {
    if bytes.len() >= 12 && &bytes[4..8] == b"ftyp" {
        Some(String::from_utf8_lossy(&bytes[8..12]).to_string())
    } else {
        None
    }
}

/// ffmpeg args to transcode any audio file to 16 kHz mono WAV
/// (the format Whisper endpoints accept most reliably; raw .m4a uploads
/// get rejected with "invalid file type").
pub fn wav_convert_args(input: &std::path::Path, output: &std::path::Path) -> Vec<String> {
    vec![
        "-y".into(),
        "-i".into(),
        input.to_string_lossy().to_string(),
        "-ac".into(),
        "1".into(),
        "-ar".into(),
        "16000".into(),
        output.to_string_lossy().to_string(),
    ]
}

/// Wait until a file's size stops changing (recorder finalizing in the
/// background after the CLI exits) or the timeout elapses.
/// Returns the last observed size (0 when the file is missing).
pub async fn wait_file_stable(path: &std::path::Path, timeout_secs: u64) -> u64 {
    let deadline = std::time::Instant::now() + Duration::from_secs(timeout_secs.max(1));
    let mut last: Option<u64> = None;
    let mut stable_samples = 0u32;
    loop {
        let size = tokio::fs::metadata(path).await.map(|m| m.len()).unwrap_or(0);
        match last {
            Some(prev) if prev == size && size > 0 => {
                stable_samples += 1;
                if stable_samples >= 2 {
                    return size;
                }
            }
            _ => {
                stable_samples = 0;
            }
        }
        last = Some(size);
        if std::time::Instant::now() >= deadline {
            return size;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

pub async fn convert_to_wav(input: &std::path::Path, output: &std::path::Path) -> Result<()> {
    if !command_exists("ffmpeg") {
        anyhow::bail!("ffmpeg not installed");
    }
    let args = wav_convert_args(input, output);
    let out = tokio::time::timeout(
        Duration::from_secs(120),
        tokio::process::Command::new("ffmpeg")
            .args(&args)
            .kill_on_drop(true)
            .output(),
    )
    .await
    .context("ffmpeg conversion timed out")??;
    if !out.status.success() {
        let snippet: String = String::from_utf8_lossy(&out.stderr).chars().take(300).collect();
        anyhow::bail!("ffmpeg wav conversion failed: {snippet}");
    }
    Ok(())
}

pub async fn measure_noise_db(path: &std::path::Path) -> Option<f64> {
    if !command_exists("ffmpeg") {
        return None;
    }
    let out = tokio::time::timeout(
        Duration::from_secs(15),
        tokio::process::Command::new("ffmpeg")
            .arg("-i")
            .arg(path)
            .arg("-af")
            .arg("volumedetect")
            .arg("-f")
            .arg("null")
            .arg("-")
            .kill_on_drop(true)
            .output(),
    )
    .await
    .ok()?
    .ok()?;
    parse_volumedetect_db(&String::from_utf8_lossy(&out.stderr))
}

// ---------------------------------------------------------------------------
// Geo / cert helpers (pure)
// ---------------------------------------------------------------------------

pub fn haversine_km(lat1: f64, lon1: f64, lat2: f64, lon2: f64) -> f64 {
    const R: f64 = 6371.0;
    let d_lat = (lat2 - lat1).to_radians();
    let d_lon = (lon2 - lon1).to_radians();
    let a = (d_lat / 2.0).sin().powi(2)
        + lat1.to_radians().cos() * lat2.to_radians().cos() * (d_lon / 2.0).sin().powi(2);
    2.0 * R * a.sqrt().asin().clamp(0.0, 1.0)
}

/// Parse an openssl enddate value ("Dec 31 23:59:59 2027 GMT" or
/// "notAfter=Dec 31 ... GMT") into a UTC timestamp (unix seconds).
pub fn parse_openssl_enddate(text: &str) -> Option<i64> {
    for line in text.lines() {
        if let Some(idx) = line.find("notAfter=") {
            return parse_openssl_date(&line[idx + "notAfter=".len()..]);
        }
        if let Some(idx) = line.find("NotAfter:") {
            let rest = line[idx + "NotAfter:".len()..].trim();
            if let Some(v) = parse_openssl_date(rest) {
                return Some(v);
            }
        }
        if line.trim().starts_with("notAfter=") {
            return parse_openssl_date(line.trim().trim_start_matches("notAfter="));
        }
    }
    None
}

fn parse_openssl_date(s: &str) -> Option<i64> {
    // openssl pads single-digit days with a second space; chrono's "%e"
    // handles that, but normalizing whitespace is simpler and robust.
    let cleaned = s.trim().trim_end_matches("GMT").trim_end_matches("UTC").trim();
    let normalized: String = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    let dt = chrono::NaiveDateTime::parse_from_str(&normalized, "%b %e %H:%M:%S %Y")
        .or_else(|_| chrono::NaiveDateTime::parse_from_str(&normalized, "%b %d %H:%M:%S %Y"))
        .ok()?;
    Some(dt.and_utc().timestamp())
}

// ---------------------------------------------------------------------------
// base64 (no extra dependency; used for vision payloads)
// ---------------------------------------------------------------------------

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

pub fn base64_encode(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        let n = ((b[0] as u32) << 16) | ((b[1] as u32) << 8) | b[2] as u32;
        out.push(B64[(n >> 18) as usize & 63] as char);
        out.push(B64[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 { B64[(n >> 6) as usize & 63] as char } else { '=' });
        out.push(if chunk.len() > 2 { B64[n as usize & 63] as char } else { '=' });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_battery_variants() {
        let info = parse_battery_info(r#"{"percentage": 84, "plugged": true, "status": "Discharging"}"#);
        assert_eq!(info.percentage, Some(84));
        assert_eq!(info.plugged, Some(true));
        assert_eq!(info.status.as_deref(), Some("Discharging"));
        let info2 = parse_battery_info(r#"{"percentage":"61"}"#);
        assert_eq!(info2.percentage, None); // string pct unsupported -> fallback path handles
        assert_eq!(parse_battery_info("junk").percentage, None);
    }

    #[test]
    fn parses_arp_and_route() {
        let arp = "IP address       HW type     Flags       HW address            Mask     Device\n192.168.1.1      0x1         0x2         AA:BB:CC:DD:EE:FF     *        wlan0\n192.168.1.5      0x1         0x0         00:00:00:00:00:00     *        wlan0\n";
        let entries = parse_arp(arp);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].ip, "192.168.1.1");
        assert_eq!(entries[0].mac, "aa:bb:cc:dd:ee:ff");

        let route = "Iface\tDestination\tGateway\tFlags\nwlan0\t00000000\t0101A8C0\t0003\n";
        assert_eq!(parse_default_gateway(route).as_deref(), Some("192.168.1.1"));
        assert_eq!(hex_le_to_ipv4("0101A8C0").as_deref(), Some("192.168.1.1"));
    }

    #[test]
    fn mac_and_magic_packet() {
        let mac = parse_mac("AA:BB:CC:DD:EE:FF").unwrap();
        let pkt = magic_packet(&mac);
        assert_eq!(pkt.len(), 102);
        assert!(pkt[0..6].iter().all(|&b| b == 0xFF));
        assert_eq!(&pkt[6..12], &mac);
        assert_eq!(&pkt[96..102], &mac);
        assert!(parse_mac("not-a-mac").is_none());
        let targets = parse_named_mac_targets(&["pc=AA:BB:CC:DD:EE:FF".into(), "bad".into()]);
        assert_eq!(targets.len(), 1);
        assert_eq!(targets[0].0, "pc");
    }

    #[test]
    fn goertzel_detects_tone() {
        let sr = 8000.0;
        let tone: Vec<i16> = (0..8000)
            .map(|i| (20000.0 * (2.0 * std::f64::consts::PI * 3100.0 * i as f64 / sr).sin()) as i16)
            .collect();
        assert!(looks_like_smoke_alarm(&tone, sr));
        let low: Vec<i16> = (0..8000)
            .map(|i| (20000.0 * (2.0 * std::f64::consts::PI * 300.0 * i as f64 / sr).sin()) as i16)
            .collect();
        assert!(!looks_like_smoke_alarm(&low, sr));
        assert!(!looks_like_smoke_alarm(&[0i16; 100], sr));
    }

    #[test]
    fn parses_volume_and_wifi_and_location() {
        assert_eq!(parse_volumedetect_db("[Parsed_volumedetect] mean_volume: -23.4 dB"), Some(-23.4));
        assert_eq!(parse_volumedetect_db("nothing"), None);
        assert_eq!(parse_wifi_ssid(r#"{"ssid":"\"HomeNet\"","bssid":"x"}"#).as_deref(), Some("HomeNet"));
        assert_eq!(parse_wifi_ssid(r#"{"ssid":"<unknown ssid>"}"#), None);
        let fix = parse_location(r#"{"latitude":28.61,"longitude":77.20,"accuracy":30.0}"#).unwrap();
        assert!((fix.latitude - 28.61).abs() < 0.001);
        assert!(is_home_wifi(Some("HomeNet"), Some("homenet")));
        assert!(!is_home_wifi(Some("Cafe"), Some("HomeNet")));
        assert!(!is_home_wifi(None, Some("HomeNet")));
    }

    #[test]
    fn container_brand_cases() {
        let mut m4a = vec![0u8; 4];
        m4a.extend_from_slice(b"ftyp");
        m4a.extend_from_slice(b"M4A ");
        m4a.extend_from_slice(&[0u8; 8]);
        assert_eq!(container_brand(&m4a).as_deref(), Some("M4A "));
        let mut threegp = vec![0u8; 4];
        threegp.extend_from_slice(b"ftyp");
        threegp.extend_from_slice(b"3gp4");
        assert_eq!(container_brand(&threegp).as_deref(), Some("3gp4"));
        assert_eq!(container_brand(b"RIFF....WAVEfmt"), None);
        assert_eq!(container_brand(b"short"), None);
    }

    #[test]
    fn absolute_path_cases() {
        let abs = absolute_path(std::path::Path::new("/data/photos/x.jpg"));
        assert_eq!(abs, std::path::PathBuf::from("/data/photos/x.jpg"));
        let rel = absolute_path(std::path::Path::new("data/photos/x.jpg"));
        assert!(rel.is_absolute());
        assert!(rel.ends_with("data/photos/x.jpg"));
    }

    #[tokio::test]
    async fn validate_captured_file_cases() {
        let dir = std::env::temp_dir().join(format!("a10-cam-test-{}", std::process::id()));
        tokio::fs::create_dir_all(&dir).await.unwrap();
        let missing = dir.join("nope.jpg");
        assert!(validate_captured_file(&missing).await.is_err());
        let empty = dir.join("empty.jpg");
        tokio::fs::write(&empty, b"").await.unwrap();
        assert!(validate_captured_file(&empty).await.is_err());
        let good = dir.join("good.jpg");
        tokio::fs::write(&good, b"\xFF\xD8\xFFfake-jpeg").await.unwrap();
        assert!(validate_captured_file(&good).await.is_ok());
        let _ = tokio::fs::remove_dir_all(&dir).await;
    }

    #[test]
    fn wav_convert_args_shape() {
        let args = wav_convert_args(std::path::Path::new("rec.m4a"), std::path::Path::new("rec.wav"));
        assert_eq!(args[0], "-y");
        assert!(args.contains(&"16000".to_string()));
        assert_eq!(args.last().unwrap(), "rec.wav");
        assert!(args.iter().any(|a| a == "rec.m4a"));
    }

    #[test]
    fn haversine_and_base64_and_cert_date() {
        let d = haversine_km(0.0, 0.0, 0.0, 1.0);
        assert!(d > 110.0 && d < 112.0, "1 degree lon at equator ~111km, got {d}");
        assert_eq!(base64_encode(b"hello"), "aGVsbG8=");
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b"f"), "Zg==");
        let ts = parse_openssl_enddate("NotAfter: Dec 31 23:59:59 2027 GMT").unwrap();
        assert_eq!(ts, 1830297599); // 2027-12-31T23:59:59Z
        assert!(parse_openssl_enddate("nope").is_none());
    }
}
