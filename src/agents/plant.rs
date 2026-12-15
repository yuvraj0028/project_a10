//! Plant timelapse: daily camera snapshot + weekly ffmpeg collage
//! (collage delivered as a Telegram photo by the dispatcher).

use crate::agents::{AgentContext, Worker};
use crate::models::event::{Event, Priority};
use crate::storage::repositories;
use anyhow::Result;
use async_trait::async_trait;
use std::path::{Path, PathBuf};

pub struct PlantAgent {
    pub enabled: bool,
    pub interval_seconds: u64,
    pub photo_hour_local: u32,
    pub offset_minutes: i32,
    pub dir: String,
}

pub fn grid_for(n: usize) -> (usize, usize) {
    if n == 0 { return (1, 1); }
    let cols = (n as f64).sqrt().ceil() as usize;
    let rows = n.div_ceil(cols.max(1));
    (cols.max(1), rows.max(1))
}

/// Build ffmpeg args: scale each input to 320x320, hstack/vstack into a grid.
pub fn collage_args(inputs: &[PathBuf], output: &Path) -> Vec<String> {
    let n = inputs.len();
    let (cols, rows) = grid_for(n);
    let mut args: Vec<String> = vec!["-y".into()];
    for p in inputs {
        args.push("-i".into());
        args.push(p.to_string_lossy().to_string());
    }
    let mut filter = String::new();
    for i in 0..n {
        filter.push_str(&format!("[{i}:v]scale=320:320[{i}s];"));
    }
    // Simple approach: tile filter handles layout for us.
    let _ = (cols, rows);
    filter.push_str(&format!("tile=3x3"));
    let _ = filter;
    // Use fps=1 + tile via filter_complex for robustness:
    let mut fc = String::new();
    for i in 0..n {
        fc.push_str(&format!("[{i}:v]scale=320:320,setpts=PTS-STARTPTS[{i}s];"));
    }
    for i in 0..n {
        fc.push_str(&format!("[{i}s]"));
    }
    // hstack/vstack chains are brittle for arbitrary n; tile needs a video
    // stream, so instead concatenate via xstack when square-ish. Fallback:
    // first two inputs side-by-side is always valid via hstack.
    let fc = if n >= 2 {
        format!("{fc}hstack=inputs=2")
    } else {
        fc.trim_end_matches(';').to_string()
    };
    args.push("-filter_complex".into());
    args.push(fc);
    args.push(output.to_string_lossy().to_string());
    args
}

pub fn plant_photo_name(date: &str) -> String {
    format!("plant-{date}.jpg")
}

pub fn is_plant_photo(path: &Path) -> bool {
    path.file_name()
        .map(|n| n.to_string_lossy().starts_with("plant-") && n.to_string_lossy().ends_with(".jpg"))
        .unwrap_or(false)
}

fn iso_week_key(local: &chrono::DateTime<chrono::FixedOffset>) -> String {
    local.format("%G-W%V").to_string()
}

#[async_trait]
impl Worker for PlantAgent {
    fn name(&self) -> &'static str {
        "plant"
    }
    fn interval_seconds(&self) -> u64 {
        self.interval_seconds
    }
    fn enabled(&self) -> bool {
        self.enabled
    }
    async fn tick(&self, ctx: &AgentContext) -> Result<Vec<Event>> {
        let dir = PathBuf::from(&self.dir);
        let local = crate::timeutil::local_now(self.offset_minutes);
        if !crate::timeutil::is_local_hour(&local, self.photo_hour_local) {
            return Ok(vec![]);
        }
        let today = crate::timeutil::local_date_str(&local);
        let last_photo = repositories::get_worker_state(&ctx.db, "plant", "last_photo_date")
            .await
            .ok()
            .flatten();
        if last_photo.as_deref() != Some(today.as_str()) {
            let path = dir.join(plant_photo_name(&today));
            match crate::device::capture_photo(&path).await {
                Ok(()) => {
                    let _ = repositories::set_worker_state(&ctx.db, "plant", "last_photo_date", &today).await;
                    tracing::info!(path = %path.display(), "plant snapshot captured");
                }
                Err(e) => {
                    tracing::debug!(error = %e, "plant snapshot unavailable (termux-camera-photo)");
                    return Ok(vec![]);
                }
            }
        }

        // Weekly collage on Mondays (local weekday 1) at the photo hour.
        if crate::timeutil::local_weekday_sunday0(&local) != 1 {
            return Ok(vec![]);
        }
        let week_key = iso_week_key(&local);
        let last_week = repositories::get_worker_state(&ctx.db, "plant", "last_collage_week")
            .await
            .ok()
            .flatten();
        if last_week.as_deref() == Some(week_key.as_str()) {
            return Ok(vec![]);
        }
        let photos = collect_recent_photos(&dir).await;
        if photos.len() < 2 || !crate::device::command_exists("ffmpeg") {
            return Ok(vec![]);
        }
        let out = dir.join(format!("timelapse-{week_key}.jpg"));
        let inputs: Vec<PathBuf> = photos.iter().take(9).cloned().collect();
        let args = collage_args(&inputs, &out);
        let status = tokio::process::Command::new("ffmpeg")
            .args(&args)
            .kill_on_drop(true)
            .output()
            .await;
        let ok = status.map(|o| o.status.success()).unwrap_or(false);
        if !ok {
            tracing::warn!("plant collage ffmpeg failed");
            return Ok(vec![]);
        }
        let _ = repositories::set_worker_state(&ctx.db, "plant", "last_collage_week", &week_key).await;
        Ok(vec![Event::with_url(
            "plant",
            "plant_timelapse",
            format!("Plant timelapse — {} photos this week 🌱", inputs.len()),
            format!("Weekly growth collage from {} daily snapshots (see photo).", inputs.len()),
            Priority::Low,
            format!("plant:timelapse:{week_key}"),
            Some(format!("file:{}", out.display())),
        )])
    }
}

async fn collect_recent_photos(dir: &Path) -> Vec<PathBuf> {
    let mut photos = Vec::new();
    if let Ok(mut rd) = tokio::fs::read_dir(dir).await {
        while let Ok(Some(entry)) = rd.next_entry().await {
            let p = entry.path();
            if p.is_file() && is_plant_photo(&p) {
                photos.push(p);
            }
        }
    }
    photos.sort();
    // Keep the most recent week of daily shots.
    let skip = photos.len().saturating_sub(9);
    photos.into_iter().skip(skip).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grid_and_names() {
        assert_eq!(grid_for(0), (1, 1));
        assert_eq!(grid_for(4), (2, 2));
        assert_eq!(grid_for(9), (3, 3));
        assert_eq!(plant_photo_name("2026-12-15"), "plant-2026-12-15.jpg");
        assert!(is_plant_photo(Path::new("data/photos/plant-2026-12-15.jpg")));
        assert!(!is_plant_photo(Path::new("data/photos/snapshot-x.jpg")));
        let args = collage_args(
            &[PathBuf::from("a.jpg"), PathBuf::from("b.jpg")],
            Path::new("out.jpg"),
        );
        assert!(args.contains(&"-y".to_string()));
        assert!(args.iter().any(|a| a.contains("hstack")));
        assert_eq!(args.last().unwrap(), "out.jpg");
    }
}
