use crate::ai::provider::{AIProvider, AnalysisResult};
use anyhow::{Context, Result};
use async_trait::async_trait;
use reqwest::{Client, StatusCode};
use serde_json::{json, Value};
use std::time::{Duration, Instant};
use tokio::sync::Mutex;

const GROQ_URL: &str = "https://api.groq.com/openai/v1/chat/completions";
const GROQ_TRANSCRIBE_URL: &str = "https://api.groq.com/openai/v1/audio/transcriptions";
const SYSTEM_PROMPT: &str = "You are a concise technical analyst for a personal automation node. \
Reply ONLY in exactly this format:\nCategory: <short category>\nRelevance: low|medium|high|critical\nSummary: <2-3 sentence summary, plain text>";
const MAX_ATTEMPTS: u32 = 3;
const MAX_RETRY_SLEEP: Duration = Duration::from_secs(30);

#[derive(Clone)]
pub struct GroqProvider {
    client: Client,
    api_key: String,
    pub model: String,
    pub whisper_model: String,
    pub vision_model: Option<String>,
    pub max_tokens: u32,
    min_interval: Duration,
    last_call: std::sync::Arc<Mutex<Option<Instant>>>,
}

impl std::fmt::Debug for GroqProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GroqProvider")
            .field("model", &self.model)
            .field("max_tokens", &self.max_tokens)
            .field("min_interval_ms", &self.min_interval.as_millis())
            .finish_non_exhaustive()
    }
}

impl GroqProvider {
    pub fn new(
        api_key: String,
        model: String,
        timeout_seconds: u64,
        max_tokens: u32,
        min_interval_ms: u64,
    ) -> Result<Self> {
        let client = Client::builder()
            .timeout(Duration::from_secs(timeout_seconds.max(5)))
            .user_agent("a10-node/0.1")
            .build()
            .context("failed to build groq http client")?;
        Ok(Self {
            client,
            api_key,
            model,
            whisper_model: "whisper-large-v3-turbo".to_string(),
            vision_model: None,
            max_tokens: max_tokens.max(64),
            min_interval: Duration::from_millis(min_interval_ms),
            last_call: std::sync::Arc::new(Mutex::new(None)),
        })
    }

    pub fn with_whisper_model(mut self, model: String) -> Self {
        self.whisper_model = model;
        self
    }

    pub fn with_vision_model(mut self, model: Option<String>) -> Self {
        self.vision_model = model;
        self
    }

    /// Client-side pacing: never send two requests closer than min_interval.
    /// With the default 6.5s this stays under Groq free-tier 10 RPM limits
    /// even during first-run bursts of new items.
    async fn wait_for_slot(&self) {
        if self.min_interval.is_zero() {
            return;
        }
        let wait = {
            let mut last = self.last_call.lock().await;
            let now = Instant::now();
            let w = slot_wait(*last, now, self.min_interval);
            *last = Some(now + w);
            w
        };
        if !wait.is_zero() {
            tokio::time::sleep(wait).await;
        }
    }
}

/// Pure scheduling math, unit-testable without the provider.
pub fn slot_wait(last: Option<Instant>, now: Instant, min_interval: Duration) -> Duration {
    match last {
        None => Duration::ZERO,
        Some(t) => {
            let earliest = t + min_interval;
            if earliest > now {
                earliest - now
            } else {
                Duration::ZERO
            }
        }
    }
}

/// Extract a retry delay from the Retry-After header, falling back to
/// Groq's "Please try again in Xs" body text. Capped at MAX_RETRY_SLEEP.
pub fn parse_retry_after(header: Option<&str>, body: &str) -> Duration {
    if let Some(h) = header {
        if let Ok(secs) = h.trim().parse::<f64>() {
            if secs >= 0.0 {
                return Duration::from_secs_f64(secs).min(MAX_RETRY_SLEEP);
            }
        }
    }
    if let Some(idx) = body.find("try again in ") {
        let rest = &body[idx + "try again in ".len()..];
        let num: String = rest.chars().take_while(|c| c.is_ascii_digit() || *c == '.').collect();
        if let Ok(secs) = num.parse::<f64>() {
            if secs >= 0.0 {
                return Duration::from_secs_f64(secs).min(MAX_RETRY_SLEEP);
            }
        }
    }
    Duration::from_secs(6).min(MAX_RETRY_SLEEP)
}

pub fn parse_groq_response(body: &Value) -> Result<AnalysisResult> {
    let text = body
        .get("choices")
        .and_then(|c| c.get(0))
        .and_then(|c| c.get("message"))
        .and_then(|m| m.get("content"))
        .and_then(|c| c.as_str())
        .context("groq response missing choices[0].message.content")?
        .trim()
        .to_string();
    if text.is_empty() {
        anyhow::bail!("groq response had empty content");
    }
    let usage = body.get("usage");
    let model = body
        .get("model")
        .and_then(|m| m.as_str())
        .unwrap_or("unknown")
        .to_string();
    Ok(AnalysisResult {
        text,
        provider: "groq".to_string(),
        model,
        input_tokens: usage.and_then(|u| u.get("prompt_tokens")).and_then(|v| v.as_i64()),
        output_tokens: usage.and_then(|u| u.get("completion_tokens")).and_then(|v| v.as_i64()),
    })
}

#[async_trait]
impl AIProvider for GroqProvider {
    async fn analyze(&self, input: &str) -> Result<String> {
        Ok(self.analyze_detailed(input).await?.text)
    }

    async fn analyze_detailed(&self, input: &str) -> Result<AnalysisResult> {
        let payload = json!({
            "model": self.model,
            "messages": [
                {"role": "system", "content": SYSTEM_PROMPT},
                {"role": "user", "content": input},
            ],
            "temperature": 0.2,
            "max_tokens": self.max_tokens,
        });

        let mut last_error = String::new();
        for attempt in 1..=MAX_ATTEMPTS {
            self.wait_for_slot().await;

            let resp = self
                .client
                .post(GROQ_URL)
                .bearer_auth(&self.api_key)
                .json(&payload)
                .send()
                .await
                .context("groq request failed")?;

            let status = resp.status();
            let retry_after_hdr = resp
                .headers()
                .get(reqwest::header::RETRY_AFTER)
                .and_then(|v| v.to_str().ok())
                .map(|s| s.to_string());
            let body_text = resp.text().await.unwrap_or_default();

            if status.is_success() {
                let value: Value =
                    serde_json::from_str(&body_text).context("groq response was not valid json")?;
                let mut result = parse_groq_response(&value)?;
                if result.model == "unknown" {
                    result.model = self.model.clone();
                }
                return Ok(result);
            }

            let snippet: String = body_text.chars().take(300).collect();
            last_error = format!("groq api error status={status} body={snippet}");

            if status == StatusCode::TOO_MANY_REQUESTS && attempt < MAX_ATTEMPTS {
                let delay = parse_retry_after(retry_after_hdr.as_deref(), &body_text);
                tracing::warn!(
                    attempt = attempt,
                    retry_after_seconds = delay.as_secs(),
                    "groq rate limited; retrying after backoff"
                );
                tokio::time::sleep(delay).await;
                continue;
            }
            break;
        }

        anyhow::bail!("{last_error}")
    }

    async fn transcribe(&self, audio: &[u8], file_name: &str) -> Result<String> {
        if audio.is_empty() || audio.len() > 25 * 1024 * 1024 {
            anyhow::bail!("audio size out of range for transcription");
        }
        self.wait_for_slot().await;
        let mime = mime_for_filename(file_name);
        let part = reqwest::multipart::Part::bytes(audio.to_vec())
            .file_name(file_name.to_string())
            .mime_str(mime)
            .context("invalid mime for transcription upload")?;
        let form = reqwest::multipart::Form::new()
            .part("file", part)
            .text("model", self.whisper_model.clone())
            .text("response_format", "json");
        let resp = self
            .client
            .post(GROQ_TRANSCRIBE_URL)
            .bearer_auth(&self.api_key)
            .multipart(form)
            .send()
            .await
            .context("groq transcription request failed")?;
        let status = resp.status();
        let body_text = resp.text().await.unwrap_or_default();
        if !status.is_success() {
            let snippet: String = body_text.chars().take(300).collect();
            anyhow::bail!("groq transcription failed status={status} body={snippet}");
        }
        let value: Value =
            serde_json::from_str(&body_text).context("transcription response was not json")?;
        let text = value
            .get("text")
            .and_then(|t| t.as_str())
            .context("transcription response missing text")?
            .trim()
            .to_string();
        if text.is_empty() {
            anyhow::bail!("transcription returned empty text");
        }
        Ok(text)
    }

    async fn analyze_image(
        &self,
        image: &[u8],
        mime: &str,
        prompt: &str,
    ) -> Result<AnalysisResult> {
        let Some(model) = self.vision_model.clone() else {
            anyhow::bail!("vision model not configured (set GROQ_VISION_MODEL)");
        };
        self.wait_for_slot().await;
        let data_url = format!(
            "data:{};base64,{}",
            if mime.trim().is_empty() { "image/jpeg" } else { mime },
            crate::device::base64_encode(image)
        );
        let payload = json!({
            "model": model,
            "messages": [
                {"role": "user", "content": [
                    {"type": "text", "text": prompt},
                    {"type": "image_url", "image_url": {"url": data_url}}
                ]}
            ],
            "temperature": 0.2,
            "max_tokens": self.max_tokens,
        });
        let resp = self
            .client
            .post(GROQ_URL)
            .bearer_auth(&self.api_key)
            .json(&payload)
            .send()
            .await
            .context("groq vision request failed")?;
        let status = resp.status();
        let body_text = resp.text().await.unwrap_or_default();
        if !status.is_success() {
            let snippet: String = body_text.chars().take(300).collect();
            anyhow::bail!("groq vision failed status={status} body={snippet}");
        }
        let value: Value =
            serde_json::from_str(&body_text).context("vision response was not json")?;
        let mut result = parse_groq_response(&value)?;
        if result.model == "unknown" {
            result.model = model;
        }
        Ok(result)
    }
}

pub fn mime_for_filename(name: &str) -> &'static str {
    let lower = name.to_lowercase();
    if lower.ends_with(".ogg") || lower.ends_with(".oga") {
        "audio/ogg"
    } else if lower.ends_with(".mp3") {
        "audio/mpeg"
    } else if lower.ends_with(".wav") {
        "audio/wav"
    } else if lower.ends_with(".m4a") {
        "audio/mp4"
    } else if lower.ends_with(".mp4") {
        "audio/mp4"
    } else {
        "audio/ogg"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_content_and_usage() {
        let body = json!({
            "model": "llama-test",
            "choices": [{"message": {"content": "Category: Rust\nRelevance: high\nSummary: ok"}}],
            "usage": {"prompt_tokens": 42, "completion_tokens": 17}
        });
        let r = parse_groq_response(&body).unwrap();
        assert_eq!(r.model, "llama-test");
        assert_eq!(r.input_tokens, Some(42));
        assert_eq!(r.output_tokens, Some(17));
        assert!(r.text.starts_with("Category:"));
    }

    #[test]
    fn rejects_missing_content() {
        let body = json!({"choices": []});
        assert!(parse_groq_response(&body).is_err());
    }

    #[test]
    fn slot_wait_math() {
        let now = Instant::now();
        let min = Duration::from_secs(10);
        assert_eq!(slot_wait(None, now, min), Duration::ZERO);
        assert_eq!(slot_wait(Some(now), now, min), Duration::from_secs(10));
        assert_eq!(
            slot_wait(Some(now - Duration::from_secs(20)), now, min),
            Duration::ZERO
        );
        let w = slot_wait(Some(now - Duration::from_secs(3)), now, min);
        assert!(w > Duration::from_secs(6) && w <= Duration::from_secs(7));
    }

    #[test]
    fn retry_after_parsing() {
        assert_eq!(parse_retry_after(Some("12"), "ignored"), Duration::from_secs(12));
        assert_eq!(
            parse_retry_after(None, "Please try again in 6s. Need more tokens?"),
            Duration::from_secs(6)
        );
        // Header wins over body; values capped at 30s.
        assert_eq!(parse_retry_after(Some("999"), "try again in 6s"), Duration::from_secs(30));
        assert_eq!(parse_retry_after(None, "no hint"), Duration::from_secs(6));
    }
}
