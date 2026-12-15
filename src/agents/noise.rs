//! Noise diary: hourly 2-second mic loudness samples logged to SQLite;
//! loud events alert (with cooldown). Weekly report includes stats.
//! Audio is measured locally and deleted — never retained or uploaded.

use crate::agents::{AgentContext, Worker};
use crate::models::event::{Event, Priority};
use crate::storage::repositories;
use anyhow::Result;
use async_trait::async_trait;
use chrono::Utc;

pub struct NoiseAgent {
    pub enabled: bool,
    pub interval_seconds: u64,
    pub threshold_db: f64,
}

/// RMS-based approx level in dBFS (0 = full scale). Silence floors at -90.
pub fn rms_db(samples: &[i16]) -> f64 {
    if samples.is_empty() {
        return -90.0;
    }
    let sum_sq: f64 = samples.iter().map(|&s| (s as f64) * (s as f64)).sum();
    let rms = (sum_sq / samples.len() as f64).sqrt();
    if rms < 1.0 {
        return -90.0;
    }
    (20.0 * (rms / 32768.0).log10()).max(-90.0)
}

#[async_trait]
impl Worker for NoiseAgent {
    fn name(&self) -> &'static str {
        "noise"
    }
    fn interval_seconds(&self) -> u64 {
        self.interval_seconds
    }
    fn enabled(&self) -> bool {
        self.enabled
    }
    async fn tick(&self, ctx: &AgentContext) -> Result<Vec<Event>> {
        let work = std::path::PathBuf::from("data/recordings/noise-sample.m4a");
        // Prefer ffmpeg volumedetect (mean_volume); fall back to decoded RMS.
        let db = match crate::device::record_audio(&work, 2).await {
            Ok(()) => {
                let volumedetect = crate::device::measure_noise_db(&work).await;
                let samples = if volumedetect.is_none() {
                    crate::device::decode_to_samples(&work).await
                } else {
                    None
                };
                let _ = tokio::fs::remove_file(&work).await;
                volumedetect.or_else(|| samples.as_deref().map(rms_db))
            }
            Err(e) => {
                tracing::debug!(error = %e, "noise: microphone unavailable");
                return Ok(vec![]);
            }
        };
        let Some(db_val) = db else { return Ok(vec![]) };
        let _ = repositories::insert_sensor_sample(&ctx.db, "noise_db", Some(db_val), None).await;

        let now = Utc::now().timestamp();
        let last_alert = repositories::get_worker_state(&ctx.db, "noise", "loud_alert_at")
            .await
            .ok()
            .flatten()
            .and_then(|v| v.parse::<i64>().ok())
            .unwrap_or(0);
        // volumedetect mean_volume is typically << 0 dBFS; threshold config
        // is in dBFS terms when using RMS, but ffmpeg values land similar.
        // Compare directly against the configured threshold (default -20
        // is NOT used; see .env.example NOISE_THRESHOLD_DB=-18).
        if db_val >= self.threshold_db && now - last_alert >= 6 * 3600 {
            let _ = repositories::set_worker_state(&ctx.db, "noise", "loud_alert_at", &now.to_string()).await;
            return Ok(vec![Event::new(
                "noise",
                "loud_noise",
                format!("Loud noise detected ({db_val:.0} dB)"),
                format!("The phone microphone measured {db_val:.1} dB during its hourly sample — louder than your {threshold} dB threshold.", threshold = self.threshold_db),
                Priority::Medium,
                format!("noise:loud:{now}"),
            )]);
        }
        Ok(vec![])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rms_levels() {
        assert_eq!(rms_db(&[]), -90.0);
        assert_eq!(rms_db(&[0i16; 100]), -90.0);
        let loud: Vec<i16> = (0..8000)
            .map(|i| (30000.0 * (2.0 * std::f64::consts::PI * 440.0 * i as f64 / 8000.0).sin()) as i16)
            .collect();
        let db = rms_db(&loud);
        // Sine RMS is peak/sqrt(2): 30000 peak -> ~0.65 FS -> ~-3.8 dBFS.
        assert!(db > -5.0 && db < -2.0, "sine RMS level, got {db}");
        let quiet: Vec<i16> = loud.iter().map(|s| s / 100).collect();
        assert!(rms_db(&quiet) < db - 30.0);
    }
}
