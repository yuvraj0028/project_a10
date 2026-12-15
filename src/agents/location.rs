//! Location geofence: home/away transitions from `termux-location`.
//! First fix (when no HOME_LATITUDE/LONGITUDE configured) seeds "home"
//! silently and is reused by weather/sky workers.

use crate::agents::{AgentContext, Worker};
use crate::models::event::{Event, Priority};
use crate::storage::repositories;
use anyhow::Result;
use async_trait::async_trait;

pub struct LocationAgent {
    pub enabled: bool,
    pub interval_seconds: u64,
    pub home_radius_meters: f64,
}

pub fn distance_meters(a: (f64, f64), b: (f64, f64)) -> f64 {
    crate::device::haversine_km(a.0, a.1, b.0, b.1) * 1000.0
}

pub fn is_at_home(dist_m: f64, radius_m: f64) -> bool {
    dist_m <= radius_m.max(50.0)
}

async fn state(ctx: &AgentContext, key: &str) -> Option<String> {
    repositories::get_worker_state(&ctx.db, "location", key).await.ok().flatten()
}

#[async_trait]
impl Worker for LocationAgent {
    fn name(&self) -> &'static str {
        "location"
    }
    fn interval_seconds(&self) -> u64 {
        self.interval_seconds
    }
    fn enabled(&self) -> bool {
        self.enabled
    }
    async fn tick(&self, ctx: &AgentContext) -> Result<Vec<Event>> {
        let Some(fix) = crate::device::location_fix().await else {
            tracing::debug!("location: termux-location unavailable");
            return Ok(vec![]);
        };
        let _ = repositories::set_worker_state(&ctx.db, "location", "last_lat", &format!("{:.5}", fix.latitude)).await;
        let _ = repositories::set_worker_state(&ctx.db, "location", "last_lon", &format!("{:.5}", fix.longitude)).await;

        // Resolve home: config wins; otherwise first fix seeds it.
        let home: (f64, f64) = if let Some(h) = ctx.home_coords {
            h
        } else {
            match (state(ctx, "home_lat").await, state(ctx, "home_lon").await) {
                (Some(lat), Some(lon)) => match (lat.parse(), lon.parse()) {
                    (Ok(a), Ok(b)) => (a, b),
                    _ => {
                        seed_home(ctx, fix.latitude, fix.longitude).await;
                        return Ok(vec![]);
                    }
                },
                _ => {
                    seed_home(ctx, fix.latitude, fix.longitude).await;
                    return Ok(vec![]);
                }
            }
        };

        let dist = distance_meters(home, (fix.latitude, fix.longitude));
        let at_home = is_at_home(dist, self.home_radius_meters);
        let _ = repositories::insert_sensor_sample(
            &ctx.db,
            "location_home_distance_m",
            Some(dist),
            Some(&format!("{:.3},{:.3}", fix.latitude, fix.longitude)),
        )
        .await;

        let prev = state(ctx, "at_home").await.map(|v| v == "1");
        let _ = repositories::set_worker_state(&ctx.db, "location", "at_home", if at_home { "1" } else { "0" }).await;
        let Some(prev_home) = prev else { return Ok(vec![]) };

        if prev_home && !at_home {
            let km = dist / 1000.0;
            return Ok(vec![Event::new(
                "location",
                "left_home",
                format!("Left home — now {km:.1} km away"),
                format!("The phone is {km:.1} km from home (accuracy ±{} m).", fix.accuracy_m.map(|a| a.round() as i64).unwrap_or(-1)),
                Priority::Medium,
                format!("location:left_home:{}", chrono::Utc::now().timestamp()),
            )]);
        }
        if !prev_home && at_home {
            return Ok(vec![Event::new(
                "location",
                "arrived_home",
                "Arrived home".to_string(),
                "The phone is back within your home radius.".to_string(),
                Priority::Low,
                format!("location:arrived_home:{}", chrono::Utc::now().timestamp()),
            )]);
        }
        Ok(vec![])
    }
}

async fn seed_home(ctx: &AgentContext, lat: f64, lon: f64) {
    let _ = repositories::set_worker_state(&ctx.db, "location", "home_lat", &format!("{lat:.5}")).await;
    let _ = repositories::set_worker_state(&ctx.db, "location", "home_lon", &format!("{lon:.5}")).await;
    let _ = repositories::set_worker_state(&ctx.db, "location", "at_home", "1").await;
    tracing::info!(lat, lon, "location home seeded from first fix");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn geofence_math() {
        // ~111 m per 0.001 degree latitude.
        let d = distance_meters((28.61, 77.20), (28.611, 77.20));
        assert!(d > 100.0 && d < 122.0, "got {d}");
        assert!(is_at_home(400.0, 500.0));
        assert!(!is_at_home(600.0, 500.0));
        assert!(is_at_home(40.0, 10.0)); // radius floor 50m
    }
}
