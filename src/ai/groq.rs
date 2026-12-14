use crate::ai::provider::{AIProvider, AnalysisResult};
use anyhow::{Context, Result};
use async_trait::async_trait;
use reqwest::Client;
use serde_json::{json, Value};
use std::time::Duration;

const GROQ_URL: &str = "https://api.groq.com/openai/v1/chat/completions";
const SYSTEM_PROMPT: &str = "You are a concise technical analyst for a personal automation node. \
Reply ONLY in exactly this format:\nCategory: <short category>\nRelevance: low|medium|high|critical\nSummary: <2-3 sentence summary, plain text>";

#[derive(Clone)]
pub struct GroqProvider {
    client: Client,
    api_key: String,
    pub model: String,
    pub max_tokens: u32,
}

impl std::fmt::Debug for GroqProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GroqProvider")
            .field("model", &self.model)
            .field("max_tokens", &self.max_tokens)
            .finish_non_exhaustive()
    }
}

impl GroqProvider {
    pub fn new(api_key: String, model: String, timeout_seconds: u64, max_tokens: u32) -> Result<Self> {
        let client = Client::builder()
            .timeout(Duration::from_secs(timeout_seconds.max(5)))
            .user_agent("a10-node/0.1")
            .build()
            .context("failed to build groq http client")?;
        Ok(Self {
            client,
            api_key,
            model,
            max_tokens: max_tokens.max(64),
        })
    }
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
    fn provider_name(&self) -> &str {
        "groq"
    }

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

        let resp = self
            .client
            .post(GROQ_URL)
            .bearer_auth(&self.api_key)
            .json(&payload)
            .send()
            .await
            .context("groq request failed")?;

        let status = resp.status();
        let body_text = resp.text().await.unwrap_or_default();
        if !status.is_success() {
            let snippet: String = body_text.chars().take(300).collect();
            anyhow::bail!("groq api error status={status} body={snippet}");
        }

        let value: Value =
            serde_json::from_str(&body_text).context("groq response was not valid json")?;
        let mut result = parse_groq_response(&value)?;
        if result.model == "unknown" {
            result.model = self.model.clone();
        }
        Ok(result)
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
}
