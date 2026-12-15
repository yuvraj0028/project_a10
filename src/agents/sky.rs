//! Sky watcher: ISS overhead passes + USGS earthquakes near home.

use crate::agents::{AgentContext, Worker};
use crate::models::event::{Event, Priority};
use crate::storage::repositories;
use anyhow::{Context, Result};
use async_trait::async_trait;
use chrono::Utc;

#[derive(Debug, Clone, PartialEq)]
pub struct Quake {
    pub id: String,
    pub magnitude: f64,
    pub place: String,
    pub latitude: f64,
    pub longitude: f64,
}

pub fn parse_iss_wheretheiss(v: &serde_json::Value) -> Option<(f64, f64)> {
    Some((v.get("latitude")?.as_f64()?, v.get("longitude")?.as_f64()?))
}

pub fn parse_iss_opennotify(v: &serde_json::Value) -> Option<(f64, f64)> {
    let pos = v.get("iss_position")?;
    Some((
        pos.get("latitude")?.as_str()?.parse().ok()?,
        pos.get("longitude")?.as_str()?.parse().ok()?,
    ))
}

pub fn parse_quakes(v: &serde_json::Value) -> Vec<Quake> {
    let Some(features) = v.get("features").and_then(|f| f.as_array()) else { return vec![] };
    let mut out = Vec::new();
    for f in features {
        let Some(props) = f.get("properties") else { continue };
        let Some(coords) = f.get("geometry").and_then(|g| g.get("coordinates")).and_then(|c| c.as_array()) else { continue };
        if coords.len() < 2 {
            continue;
        }
        let (Some(lon), Some(lat)) = (coords[0].as_f64(), coords[1].as_f64()) else { continue };
        let Some(mag) = props.get("mag").and_then(|m| m.as_f64()) else { continue };
        out.push(Quake {
            id: f.get("id").and_then(|i| i.as_str()).unwrap_or("").to_string(),
            magnitude: mag,
            place: props.get("place").and_then(|p| p.as_str()).unwrap_or("unknown").to_string(),
            latitude: lat,
            longitude: lon,
        });
    }
    out
}

pub struct SkyAgent {
    pub enabled: bool,
    pub interval_seconds: u64,
    pub iss_radius_km: f64,
    pub quake_radius_km: f64,
    pub quake_min_magnitude: f64,
}

async fn home_coords(ctx: &AgentContext) -> Option<(f64, f64)> {
    if let Some(c) = ctx.home_coords {
        return Some(c);
    }
    let lat = repositories::get_worker_state(&ctx.db, "location", "home_lat").await.ok().flatten()?.parse().ok()?;
    let lon = repositories::get_worker_state(&ctx.db, "location", "home_lon").await.ok().flatten()?.parse().ok()?;
    Some((lat, lon))
}

async fn fetch_iss(ctx: &AgentContext) -> Option<(f64, f64)> {
    if let Ok(resp) = ctx.http.get("https://api.wheretheiss.at/v1/satellites/25544").send().await {
        if resp.status().is_success() {
            if let Ok(v) = resp.json::<serde_json::Value>().await {
                if let Some(p) = parse_iss_wheretheiss(&v) {
                    return Some(p);
                }
            }
        }
    }
    // Fallback: open-notify (ISS-now) — plain http, string coordinates.
    if let Ok(resp) = ctx.http.get("http://api.open-notify.org/iss-now.json").send().await {
        if resp.status().is_success() {
            if let Ok(v) = resp.json::<serde_json::Value>().await {
                return parse_iss_opennotify(&v);
            }
        }
    }
    None
}

#[async_trait]
impl Worker for SkyAgent {
    fn name(&self) -> &'static str {
        "sky"
    }
    fn interval_seconds(&self) -> u64 {
        self.interval_seconds
    }
    fn enabled(&self) -> bool {
        self.enabled
    }
    async fn tick(&self, ctx: &AgentContext) -> Result<Vec<Event>> {
        let Some(home) = home_coords(ctx).await else {
            tracing::debug!("sky: no home coordinates yet");
            return Ok(vec![]);
        };
        let now = Utc::now().timestamp();
        let mut events = Vec::new();

        // ISS (every tick, alert cooldown 1h).
        if let Some((lat, lon)) = fetch_iss(ctx).await {
            let dist = crate::device::haversine_km(home.0, home.1, lat, lon);
            let last = repositories::get_worker_state(&ctx.db, "sky", "iss_alert_at")
                .await
                .ok()
                .flatten()
                .and_then(|v| v.parse::<i64>().ok())
                .unwrap_or(0);
            if dist <= self.iss_radius_km && now - last >= 3600 {
                events.push(Event::new(
                    "sky",
                    "iss_overhead",
                    format!("ISS is ~{dist:.0} km away — look up soon 🛰️"),
                    format!("The International Space Station is currently ~{dist:.0} km from home ({lat:.2}, {lon:.2}). Step outside and look for a bright moving dot."),
                    Priority::High,
                    format!("sky:iss:{now}"),
                ));
                let _ = repositories::set_worker_state(&ctx.db, "sky", "iss_alert_at", &now.to_string()).await;
            }
        }

        // Earthquakes (hourly guard).
        let last_quake_check = repositories::get_worker_state(&ctx.db, "sky", "quake_checked_at")
            .await
            .ok()
            .flatten()
            .and_then(|v| v.parse::<i64>().ok())
            .unwrap_or(0);
        if now - last_quake_check >= 3600 {
            let _ = repositories::set_worker_state(&ctx.db, "sky", "quake_checked_at", &now.to_string()).await;
            if let Ok(resp) = ctx.http.get("https://earthquake.usgs.gov/earthquakes/feed/v1.0/summary/4.5_week.geojson").send().await.with_context(|| "usgs fetch") {
                if resp.status().is_success() {
                    if let Ok(v) = resp.json::<serde_json::Value>().await {
                        for q in parse_quakes(&v) {
                            if q.magnitude < self.quake_min_magnitude {
                                continue;
                            }
                            let dist = crate::device::haversine_km(home.0, home.1, q.latitude, q.longitude);
                            if dist > self.quake_radius_km {
                                continue;
                            }
                            events.push(Event::new(
                                "sky",
                                "earthquake",
                                format!("M{:.1} earthquake — {} (~{:.0} km away)", q.magnitude, q.place, dist),
                                format!("Magnitude {:.1} earthquake reported near {} ({:.2}, {:.2}), ~{:.0} km from home (USGS).", q.magnitude, q.place, q.latitude, q.longitude, dist),
                                if q.magnitude >= 6.0 { Priority::High } else { Priority::Medium },
                                if q.id.is_empty() { format!("sky:quake:{}:{}", q.magnitude, q.place) } else { format!("sky:quake:{}", q.id) },
                            ));
                        }
                    }
                }
            }
        }
        Ok(events)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_iss_and_quakes() {
        assert_eq!(
            parse_iss_wheretheiss(&json!({"latitude": 28.5, "longitude": 77.1})),
            Some((28.5, 77.1))
        );
        assert_eq!(
            parse_iss_opennotify(&json!({"iss_position": {"latitude": "28.5", "longitude": "77.1"}})),
            Some((28.5, 77.1))
        );
        let v = json!({"features": [
            {"id": "us1", "properties": {"mag": 5.2, "place": "Somewhere near"}, "geometry": {"coordinates": [77.2, 28.6, 10.0]}},
            {"id": "us2", "properties": {"mag": null, "place": "x"}, "geometry": {"coordinates": [0.0, 0.0]}}
        ]});
        let quakes = parse_quakes(&v);
        assert_eq!(quakes.len(), 1);
        assert_eq!(quakes[0].magnitude, 5.2);
        assert!((quakes[0].latitude - 28.6).abs() < 0.001);
    }
}
