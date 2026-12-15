//! Download-folder inbox: new files in ~/storage/downloads -> Telegram.
//! Text files are excerpted (and AI-summarized downstream); PDFs use
//! `pdftotext` when available; images are announced by name/size.

use crate::agents::{AgentContext, Worker};
use crate::models::event::{Event, Priority};
use crate::storage::repositories;
use anyhow::Result;
use async_trait::async_trait;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

pub struct InboxAgent {
    pub enabled: bool,
    pub interval_seconds: u64,
    pub dir: Option<String>,
    pub seed_baseline: bool,
}

pub const SUPPORTED_EXTS: &[&str] = &["txt", "md", "log", "csv", "pdf", "jpg", "jpeg", "png"];

pub fn is_supported(path: &Path) -> bool {
    path.extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .map(|e| SUPPORTED_EXTS.contains(&e.as_str()))
        .unwrap_or(false)
}

pub fn expand_home_with(path: &str, home: Option<&str>) -> PathBuf {
    if let Some(rest) = path.strip_prefix("~/") {
        if let Some(h) = home {
            return PathBuf::from(h).join(rest);
        }
    }
    if path == "~" {
        if let Some(h) = home {
            return PathBuf::from(h);
        }
    }
    PathBuf::from(path)
}

pub fn resolve_dir(configured: &Option<String>) -> PathBuf {
    let home = std::env::var("HOME").ok();
    if let Some(d) = configured {
        return expand_home_with(d, home.as_deref());
    }
    if let Some(h) = &home {
        return PathBuf::from(h).join("storage/downloads");
    }
    PathBuf::from("storage/downloads")
}

pub fn hash_bytes(bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    let take = bytes.len().min(256 * 1024);
    h.update(&bytes[..take]);
    h.update(format!("{}", bytes.len()).as_bytes());
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

pub fn text_excerpt(bytes: &[u8], max_chars: usize) -> String {
    let s = String::from_utf8_lossy(bytes);
    let collapsed: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
    collapsed.chars().take(max_chars).collect()
}

#[async_trait]
impl Worker for InboxAgent {
    fn name(&self) -> &'static str {
        "inbox"
    }
    fn interval_seconds(&self) -> u64 {
        self.interval_seconds
    }
    fn enabled(&self) -> bool {
        self.enabled
    }
    async fn tick(&self, ctx: &AgentContext) -> Result<Vec<Event>> {
        let dir = resolve_dir(&self.dir);
        if !dir.is_dir() {
            tracing::debug!(dir = %dir.display(), "inbox: directory not present");
            return Ok(vec![]);
        }
        let seeded = repositories::get_worker_state(&ctx.db, "inbox", "seeded")
            .await
            .ok()
            .flatten()
            .as_deref() == Some("1");
        let seed_silently = self.seed_baseline && !seeded;

        let mut rd = match tokio::fs::read_dir(&dir).await {
            Ok(r) => r,
            Err(_) => return Ok(vec![]),
        };
        let mut events = Vec::new();
        while let Ok(Some(entry)) = rd.next_entry().await {
            let path = entry.path();
            if !path.is_file() || !is_supported(&path) {
                continue;
            }
            let Ok(meta) = entry.metadata().await else { continue };
            if meta.len() > 10 * 1024 * 1024 {
                continue;
            }
            let Ok(bytes) = tokio::fs::read(&path).await else { continue };
            let hash = hash_bytes(&bytes);
            if repositories::has_seen_inbox_hash(&ctx.db, &hash).await.unwrap_or(false) {
                continue;
            }
            let _ = repositories::mark_inbox_seen(&ctx.db, &hash, &path.to_string_lossy()).await;
            if seed_silently {
                continue;
            }
            let file_name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
            let ext = path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
            let description = match ext.as_str() {
                "txt" | "md" | "log" | "csv" => {
                    let ex = text_excerpt(&bytes, 600);
                    if ex.is_empty() { format!("Text file {file_name} ({} KB) arrived in your downloads.", bytes.len() / 1024) } else { ex }
                }
                "pdf" => match pdf_text(&path).await {
                    Some(t) if !t.trim().is_empty() => t.chars().take(600).collect(),
                    _ => format!("PDF {file_name} ({} KB) arrived. Install poppler (pkg install poppler) for text extraction.", bytes.len() / 1024),
                },
                _ => format!("File {file_name} ({} KB) arrived in your downloads.", bytes.len() / 1024),
            };
            events.push(Event::new(
                "inbox",
                "new_file",
                format!("New file: {file_name}"),
                description,
                Priority::Low,
                format!("inbox:{hash}"),
            ));
        }
        if seed_silently {
            let _ = repositories::set_worker_state(&ctx.db, "inbox", "seeded", "1").await;
        }
        Ok(events)
    }
}

async fn pdf_text(path: &Path) -> Option<String> {
    if !crate::device::command_exists("pdftotext") {
        return None;
    }
    crate::device::run_cmd("pdftotext", &[path.to_string_lossy().as_ref(), "-"], 15).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn supported_and_expand() {
        assert!(is_supported(Path::new("/x/notes.txt")));
        assert!(is_supported(Path::new("/x/PHOTO.JPG")));
        assert!(!is_supported(Path::new("/x/movie.mp4")));
        assert_eq!(
            expand_home_with("~/storage/downloads", Some("/home/u")),
            PathBuf::from("/home/u/storage/downloads")
        );
        assert_eq!(expand_home_with("/abs/path", Some("/home/u")), PathBuf::from("/abs/path"));
        assert_eq!(hash_bytes(b"hello"), hash_bytes(b"hello"));
        assert_ne!(hash_bytes(b"hello"), hash_bytes(b"hellx"));
        assert!(text_excerpt(b"a  b\n c", 600) == "a b c");
    }
}
