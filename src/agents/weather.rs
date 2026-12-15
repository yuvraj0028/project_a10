//! Weather + air-quality heads-ups via Open-Meteo (free, no API key).

use crate::agents::{AgentContext, Worker};
use crate::models::event::{Event, Priority};
use crate::storage::repositories;
use anyhow::{Context, Result};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct WeatherReport {
    pub temperature_c: Option<f64>,
    pub weather_code: Option<i64>,
    pub temp_max_c: Option<f64>,
    pub temp_min_c: Option<f64>,
    pub rain_prob_max_percent: Option<f64>,
    pub aqi_us: Option<f64>,
    pub pm25: Option<f64>,
}

pub fn weather_code_desc(code: i64) -> &'static str {
    match code {
        0 => "clear sky",
        1 | 2 | 3 => "partly cloudy",
        45 | 48 => "foggy",
        51 | 53 | 55 | 56 | 57 => "drizzle",
        61 | 63 | 65 | 66 | 67 | 80 | 81 | 82 => "rain",
        71 | 73 | 75 | 77 | 85 | 86 => "snow",
        95 | 96 | 99 => "thunderstorm",
        _ => "mixed",
    }
}

pub fn parse_forecast(v: &serde_json::Value) -> WeatherReport {
    let current = v.get("current");
    let daily = v.get("daily");
    let first_f = |key: &str| {
        daily
            .and_then(|d| d.get(key))
            .and_then(|a| a.as_array())
            .and_then(|a| a.first())
            .and_then(|x| x.as_f64())
    };
    WeatherReport {
        temperature_c: current.and_then(|c| c.get("temperature_2m")).and_then(|x| x.as_f64()),
        weather_code: current
            .and_then(|c| c.get("weather_code"))
            .and_then(|x| x.as_i64()),
        temp_max_c: first_f("temperature_2m_max"),
        temp_min_c: first_f("temperature_2m_min"),
        rain_prob_max_percent: first_f("precipitation_probability_max"),
        aqi_us: None,
        pm25: None,
    }
}

pub fn parse_air_quality(v: &serde_json::Value) -> (Option<f64>, Option<f64>) {
    let current = v.get("current");
    (
        current.and_then(|c| c.get("us_aqi")).and_then(|x| x.as_f64()),
        current.and_then(|c| c.get("pm2_5")).and_then(|x| x.as_f64()),
    )
}

pub fn url_encode_component(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// Parse Open-Meteo geocoding response -> (lat, lon, "Name, Country").
pub fn parse_geocoding(v: &serde_json::Value) -> Option<(f64, f64, String)> {
    let first = v.get("results")?.as_array()?.first()?;
    let lat = first.get("latitude")?.as_f64()?;
    let lon = first.get("longitude")?.as_f64()?;
    let name = first.get("name").and_then(|n| n.as_str()).unwrap_or("Unknown");
    let country = first.get("country").and_then(|c| c.as_str()).unwrap_or("");
    let admin = first.get("admin1").and_then(|a| a.as_str()).unwrap_or("");
    let label = if !country.is_empty() && country != name {
        format!("{name}, {country}")
    } else if !admin.is_empty() {
        format!("{name}, {admin}")
    } else {
        name.to_string()
    };
    Some((lat, lon, label))
}

/// One-line human summary of a weather report for a place label.
pub fn format_report_summary(label: &str, r: &WeatherReport) -> String {
    let mut parts: Vec<String> = Vec::new();
    if let Some(t) = r.temperature_c {
        let desc = r.weather_code.map(weather_code_desc).unwrap_or("mixed");
        parts.push(format!("{t:.0}°C {desc}"));
    }
    if let (Some(hi), Some(lo)) = (r.temp_max_c, r.temp_min_c) {
        parts.push(format!("hi {hi:.0}° · low {lo:.0}°"));
    }
    if let Some(rain) = r.rain_prob_max_percent {
        parts.push(format!("rain {rain:.0}%"));
    }
    if let Some(aqi) = r.aqi_us {
        parts.push(format!("AQI {aqi:.0}"));
    }
    if let Some(pm) = r.pm25 {
        parts.push(format!("PM2.5 {pm:.0} µg/m³"));
    }
    if parts.is_empty() {
        format!("{label}: no data")
    } else {
        format!("{label}: {}", parts.join(" · "))
    }
}

/// Fetch forecast + air quality for coordinates (shared by the worker
/// and the chatbot's on-demand weather tools).
pub async fn fetch_weather_for_coords(
    http: &reqwest::Client,
    lat: f64,
    lon: f64,
) -> Result<WeatherReport> {
    let forecast_url = format!(
        "https://api.open-meteo.com/v1/forecast?latitude={lat}&longitude={lon}&current=temperature_2m,weather_code&daily=weather_code,temperature_2m_max,temperature_2m_min,precipitation_probability_max&timezone=auto"
    );
    let resp = http.get(&forecast_url).send().await.context("weather fetch failed")?;
    if !resp.status().is_success() {
        anyhow::bail!("weather api status={}", resp.status());
    }
    let value: serde_json::Value = resp.json().await.context("weather json invalid")?;
    let mut report = parse_forecast(&value);

    let air_url = format!(
        "https://air-quality-api.open-meteo.com/v1/air-quality?latitude={lat}&longitude={lon}&current=pm2_5,us_aqi,european_aqi"
    );
    if let Ok(resp) = http.get(&air_url).send().await {
        if resp.status().is_success() {
            if let Ok(v) = resp.json::<serde_json::Value>().await {
                let (aqi, pm) = parse_air_quality(&v);
                report.aqi_us = aqi;
                report.pm25 = pm;
            }
        }
    }
    Ok(report)
}

/// Geocode a place name ("Delhi, India") and fetch its live weather.
/// Returns (display label, report).
pub async fn fetch_weather_for_place(
    http: &reqwest::Client,
    place: &str,
) -> Result<(String, WeatherReport)> {
    let url = format!(
        "https://geocoding-api.open-meteo.com/v1/search?name={}&count=1&language=en&format=json",
        url_encode_component(place.trim())
    );
    let resp = http.get(&url).send().await.context("geocoding fetch failed")?;
    if !resp.status().is_success() {
        anyhow::bail!("geocoding api status={}", resp.status());
    }
    let value: serde_json::Value = resp.json().await.context("geocoding json invalid")?;
    let (lat, lon, label) = parse_geocoding(&value)
        .with_context(|| format!("place not found: {place}"))?;
    let report = fetch_weather_for_coords(http, lat, lon).await?;
    Ok((label, report))
}

pub struct WeatherAgent {
    pub enabled: bool,
    pub interval_seconds: u64,
    pub rain_threshold: f64,
    pub aqi_threshold: f64,
}

async fn home_coords(ctx: &AgentContext) -> Option<(f64, f64)> {
    if let Some(c) = ctx.home_coords {
        return Some(c);
    }
    let lat = repositories::get_worker_state(&ctx.db, "location", "home_lat").await.ok().flatten()?.parse().ok()?;
    let lon = repositories::get_worker_state(&ctx.db, "location", "home_lon").await.ok().flatten()?.parse().ok()?;
    Some((lat, lon))
}

#[async_trait]
impl Worker for WeatherAgent {
    fn name(&self) -> &'static str {
        "weather"
    }
    fn interval_seconds(&self) -> u64 {
        self.interval_seconds
    }
    fn enabled(&self) -> bool {
        self.enabled
    }
    async fn tick(&self, ctx: &AgentContext) -> Result<Vec<Event>> {
        let Some((lat, lon)) = home_coords(ctx).await else {
            tracing::debug!("weather: no home coordinates (set HOME_LATITUDE/HOME_LONGITUDE)");
            return Ok(vec![]);
        };
        let report = fetch_weather_for_coords(&ctx.http, lat, lon).await?;
        if let Ok(json) = serde_json::to_string(&report) {
            let _ = repositories::set_worker_state(&ctx.db, "weather", "snapshot", &json).await;
        }

        let today = crate::timeutil::local_date_str(&crate::timeutil::local_now(ctx.local_utc_offset_minutes));
        let mut events = Vec::new();
        let code_desc = report.weather_code.map(weather_code_desc).unwrap_or("mixed");
        if report.rain_prob_max_percent.map(|p| p >= self.rain_threshold).unwrap_or(false) {
            let title = format!(
                "Rain likely today ({}%) · {}°C, high {}°C",
                report.rain_prob_max_percent.unwrap_or_default() as i64,
                report.temperature_c.map(|t| t.round() as i64).unwrap_or(0),
                report.temp_max_c.map(|t| t.round() as i64).unwrap_or(0)
            );
            events.push(Event::new(
                "weather",
                "forecast",
                title.clone(),
                format!("{title} · conditions: {code_desc} (Open-Meteo)"),
                Priority::Medium,
                format!("weather:forecast:{today}"),
            ));
        }
        if report.aqi_us.map(|a| a >= self.aqi_threshold).unwrap_or(false) {
            let aqi = report.aqi_us.unwrap_or_default() as i64;
            let title = format!("Poor air quality today — US AQI {aqi}");
            events.push(Event::new(
                "weather",
                "air_quality",
                title.clone(),
                format!("{title} · PM2.5 {:.0} µg/m³ (Open-Meteo air quality). Consider a mask outdoors.", report.pm25.unwrap_or(0.0)),
                Priority::Medium,
                format!("weather:aqi:{today}:{aqi}"),
            ));
        }
        if events.is_empty() {
            tracing::info!(temp = ?report.temperature_c, code = code_desc, rain = ?report.rain_prob_max_percent, aqi = ?report.aqi_us, "weather ok, no alert");
        }
        Ok(events)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_geocoding_and_formats_summary() {
        let v = json!({"results": [{"latitude": 28.6139, "longitude": 77.209, "name": "Delhi", "country": "India"}]});
        let (lat, lon, label) = parse_geocoding(&v).unwrap();
        assert!((lat - 28.6139).abs() < 0.001);
        assert_eq!(label, "Delhi, India");
        assert!(parse_geocoding(&json!({"results": []})).is_none());
        assert!(parse_geocoding(&json!({})).is_none());
        assert_eq!(url_encode_component("Delhi, India"), "Delhi%2C%20India");
        assert_eq!(url_encode_component("New-Delhi_1"), "New-Delhi_1");

        let report = WeatherReport {
            temperature_c: Some(31.4),
            weather_code: Some(61),
            temp_max_c: Some(34.0),
            temp_min_c: Some(27.0),
            rain_prob_max_percent: Some(80.0),
            aqi_us: Some(172.0),
            pm25: Some(88.5),
        };
        let s = format_report_summary("Delhi, India", &report);
        assert!(s.starts_with("Delhi, India: 31°C rain"), "got {s}");
        assert!(s.contains("hi 34° · low 27°"));
        assert!(s.contains("rain 80%"));
        assert!(s.contains("AQI 172"));
        assert_eq!(format_report_summary("Nowhere", &WeatherReport::default()), "Nowhere: no data");
    }

    #[test]
    fn parses_forecast_and_air() {
        let v = json!({
            "current": {"temperature_2m": 31.4, "weather_code": 61},
            "daily": {"temperature_2m_max": [34.0], "temperature_2m_min": [27.0], "precipitation_probability_max": [80]}
        });
        let r = parse_forecast(&v);
        assert_eq!(r.temperature_c, Some(31.4));
        assert_eq!(r.weather_code, Some(61));
        assert_eq!(r.rain_prob_max_percent, Some(80.0));
        assert_eq!(weather_code_desc(61), "rain");
        assert_eq!(weather_code_desc(0), "clear sky");
        let (aqi, pm) = parse_air_quality(&json!({"current": {"us_aqi": 172, "pm2_5": 88.5}}));
        assert_eq!(aqi, Some(172.0));
        assert_eq!(pm, Some(88.5));
    }
}
