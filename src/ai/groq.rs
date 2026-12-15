use crate::ai::provider::{AIProvider, AnalysisResult, ChatMessage, ChatResponse, ToolCall};
use anyhow::{Context, Result};
use async_trait::async_trait;
use reqwest::{Client, StatusCode};
use serde_json::{json, Value};
use std::time::{Duration, Instant};
use tokio::sync::Mutex;

const GROQ_URL: &str = "https://api.groq.com/openai/v1/chat/completions";
const GROQ_TRANSCRIBE_URL: &str = "https://api.groq.com/openai/v1/audio/transcriptions";
/// Vision model used when GROQ_VISION_MODEL is not set, so photo tools
/// work on demand out of the box (override via env if your key lacks it).
/// (Llama-4 Scout/Maverick were deprecated by Groq in 2026; Qwen3.8-27B
/// is the generally-available multimodal model.)
pub const DEFAULT_VISION_MODEL: &str = "qwen/qwen3.8-27b";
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
    pub chat_model: Option<String>,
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
            vision_model: Some(DEFAULT_VISION_MODEL.to_string()),
            chat_model: None,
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
        // None/empty keeps the built-in default (on-demand vision); an
        // explicit env value overrides it.
        if let Some(m) = model.filter(|m| !m.trim().is_empty()) {
            self.vision_model = Some(m);
        }
        self
    }

    pub fn with_chat_model(mut self, model: Option<String>) -> Self {
        self.chat_model = model;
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

    async fn chat_with_tools(
        &self,
        messages: &[ChatMessage],
        tools: &[Value],
    ) -> Result<ChatResponse> {
        let model = self.chat_model.clone().unwrap_or_else(|| self.model.clone());
        let wire_messages: Vec<Value> = messages
            .iter()
            .map(|m| {
                let mut obj = json!({"role": m.role, "content": m.content});
                if let Some(id) = &m.tool_call_id {
                    obj["tool_call_id"] = json!(id);
                }
                if !m.tool_calls.is_empty() {
                    obj["tool_calls"] = json!(m
                        .tool_calls
                        .iter()
                        .map(|c| json!({
                            "id": c.id,
                            "type": "function",
                            "function": {"name": c.name, "arguments": c.arguments}
                        }))
                        .collect::<Vec<_>>());
                }
                obj
            })
            .collect();
        let payload = json!({
            "model": model,
            "messages": wire_messages,
            "tools": tools,
            "tool_choice": "auto",
            "temperature": 0.3,
            "max_tokens": self.max_tokens.max(1024),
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
                .context("groq chat request failed")?;
            let status = resp.status();
            let retry_after_hdr = resp
                .headers()
                .get(reqwest::header::RETRY_AFTER)
                .and_then(|v| v.to_str().ok())
                .map(|s| s.to_string());
            let body_text = resp.text().await.unwrap_or_default();
            if status.is_success() {
                let value: Value = serde_json::from_str(&body_text).context("chat response was not json")?;
                return parse_chat_response(&value, &model);
            }
            let snippet: String = body_text.chars().take(300).collect();
            last_error = format!("groq chat failed status={status} body={snippet}");
            if status == StatusCode::TOO_MANY_REQUESTS && attempt < MAX_ATTEMPTS {
                let delay = parse_retry_after(retry_after_hdr.as_deref(), &body_text);
                tracing::warn!(attempt, retry_after_seconds = delay.as_secs(), "groq chat rate limited; retrying");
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
        let mime = mime_for_filename(file_name);
        let mut last_error = String::new();
        for attempt in 1..=MAX_ATTEMPTS {
            self.wait_for_slot().await;
            // Multipart form is consumed by send(); rebuild per attempt.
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
            let retry_after_hdr = resp
                .headers()
                .get(reqwest::header::RETRY_AFTER)
                .and_then(|v| v.to_str().ok())
                .map(|s| s.to_string());
            let body_text = resp.text().await.unwrap_or_default();
            if status.is_success() {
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
                return Ok(text);
            }
            let snippet: String = body_text.chars().take(300).collect();
            last_error = format!("groq transcription failed status={status} body={snippet}");
            if status == StatusCode::TOO_MANY_REQUESTS && attempt < MAX_ATTEMPTS {
                let delay = parse_retry_after(retry_after_hdr.as_deref(), &body_text);
                tracing::warn!(attempt, retry_after_seconds = delay.as_secs(), "groq transcription rate limited; retrying");
                tokio::time::sleep(delay).await;
                continue;
            }
            break;
        }
        anyhow::bail!("{last_error}")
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
                .context("groq vision request failed")?;
            let status = resp.status();
            let retry_after_hdr = resp
                .headers()
                .get(reqwest::header::RETRY_AFTER)
                .and_then(|v| v.to_str().ok())
                .map(|s| s.to_string());
            let body_text = resp.text().await.unwrap_or_default();
            if status.is_success() {
                let value: Value = serde_json::from_str(&body_text).context("vision response was not json")?;
                let mut result = parse_groq_response(&value)?;
                if result.model == "unknown" {
                    result.model = model.clone();
                }
                return Ok(result);
            }
            let snippet: String = body_text.chars().take(300).collect();
            last_error = format!("groq vision failed status={status} body={snippet}");
            if status == StatusCode::TOO_MANY_REQUESTS && attempt < MAX_ATTEMPTS {
                let delay = parse_retry_after(retry_after_hdr.as_deref(), &body_text);
                tracing::warn!(attempt, retry_after_seconds = delay.as_secs(), "groq vision rate limited; retrying");
                tokio::time::sleep(delay).await;
                continue;
            }
            break;
        }
        anyhow::bail!("{last_error}")
    }
}

/// Parse a chat-completions response into text and/or tool calls.
pub fn parse_chat_response(body: &Value, fallback_model: &str) -> Result<ChatResponse> {
    let message = body
        .get("choices")
        .and_then(|c| c.get(0))
        .and_then(|c| c.get("message"))
        .context("chat response missing choices[0].message")?;
    let text = message
        .get("content")
        .and_then(|c| c.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let mut tool_calls = Vec::new();
    if let Some(calls) = message.get("tool_calls").and_then(|c| c.as_array()) {
        for call in calls {
            let name = call
                .get("function")
                .and_then(|f| f.get("name"))
                .and_then(|n| n.as_str())
                .unwrap_or("")
                .to_string();
            if name.is_empty() {
                continue;
            }
            tool_calls.push(ToolCall {
                id: call.get("id").and_then(|i| i.as_str()).unwrap_or("").to_string(),
                name,
                arguments: call
                    .get("function")
                    .and_then(|f| f.get("arguments"))
                    .and_then(|a| a.as_str())
                    .unwrap_or("{}")
                    .to_string(),
            });
        }
    }
    let usage = body.get("usage");
    Ok(ChatResponse {
        text,
        tool_calls,
        provider: "groq".to_string(),
        model: body
            .get("model")
            .and_then(|m| m.as_str())
            .unwrap_or(fallback_model)
            .to_string(),
        input_tokens: usage.and_then(|u| u.get("prompt_tokens")).and_then(|v| v.as_i64()),
        output_tokens: usage.and_then(|u| u.get("completion_tokens")).and_then(|v| v.as_i64()),
    })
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
    fn parses_chat_response_with_tools() {
        let body = json!({
            "model": "openai/gpt-oss-20b",
            "choices": [{"message": {"content": null, "tool_calls": [
                {"id": "call_1", "type": "function", "function": {"name": "search_events", "arguments": "{\"query\":\"rust\"}"}}
            ]}}],
            "usage": {"prompt_tokens": 30, "completion_tokens": 12}
        });
        let r = parse_chat_response(&body, "fallback").unwrap();
        assert_eq!(r.model, "openai/gpt-oss-20b");
        assert_eq!(r.text, None);
        assert_eq!(r.tool_calls.len(), 1);
        assert_eq!(r.tool_calls[0].name, "search_events");
        assert!(r.tool_calls[0].arguments.contains("rust"));
        assert_eq!(r.input_tokens, Some(30));

        let plain = json!({"choices": [{"message": {"content": "  hello there  "}}]});
        let r2 = parse_chat_response(&plain, "fb-model").unwrap();
        assert_eq!(r2.text.as_deref(), Some("hello there"));
        assert!(r2.tool_calls.is_empty());
        assert_eq!(r2.model, "fb-model");
    }

    #[test]
    fn vision_model_defaults_to_qwen38() {
        let p = GroqProvider::new("k".into(), "m".into(), 5, 64, 0).unwrap();
        assert_eq!(p.vision_model.as_deref(), Some(DEFAULT_VISION_MODEL));
        let p2 = GroqProvider::new("k".into(), "m".into(), 5, 64, 0).unwrap().with_vision_model(None);
        assert_eq!(p2.vision_model.as_deref(), Some(DEFAULT_VISION_MODEL));
        let p3 = GroqProvider::new("k".into(), "m".into(), 5, 64, 0).unwrap()
            .with_vision_model(Some("custom-vision".into()));
        assert_eq!(p3.vision_model.as_deref(), Some("custom-vision"));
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
