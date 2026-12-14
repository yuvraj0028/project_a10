use crate::ai::provider::AIProvider;
use anyhow::Result;
use async_trait::async_trait;

#[derive(Debug, Clone)]
pub struct GroqProvider {
    pub api_key: String,
    pub model: String,
    pub timeout_seconds: u64,
    pub max_tokens: u32,
}

#[async_trait]
impl AIProvider for GroqProvider {
    async fn analyze(&self, _input: &str) -> Result<String> {
        // TODO(M4): call Groq chat completions with timeout and usage capture.
        anyhow::bail!("GroqProvider not implemented yet");
    }
}
