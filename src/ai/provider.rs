use anyhow::Result;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone)]
pub struct AnalysisResult {
    pub text: String,
    pub provider: String,
    pub model: String,
    pub input_tokens: Option<i64>,
    pub output_tokens: Option<i64>,
}

/// One function/tool invocation requested by the model.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: String, // JSON string, per OpenAI/Groq wire format
}

/// A chat turn. `tool_calls` is set on assistant turns that request tools;
/// `tool_call_id` is set on tool-result turns answering them.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatMessage {
    pub role: String, // system|user|assistant|tool
    #[serde(default)]
    pub content: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_calls: Vec<ToolCall>,
}

impl ChatMessage {
    pub fn system(content: impl Into<String>) -> Self {
        Self { role: "system".into(), content: content.into(), tool_call_id: None, tool_calls: vec![] }
    }
    pub fn user(content: impl Into<String>) -> Self {
        Self { role: "user".into(), content: content.into(), tool_call_id: None, tool_calls: vec![] }
    }
    pub fn assistant(content: impl Into<String>) -> Self {
        Self { role: "assistant".into(), content: content.into(), tool_call_id: None, tool_calls: vec![] }
    }
    pub fn tool(tool_call_id: impl Into<String>, content: impl Into<String>) -> Self {
        Self { role: "tool".into(), content: content.into(), tool_call_id: Some(tool_call_id.into()), tool_calls: vec![] }
    }
}

#[derive(Debug, Clone)]
pub struct ChatResponse {
    pub text: Option<String>,
    pub tool_calls: Vec<ToolCall>,
    pub provider: String,
    pub model: String,
    pub input_tokens: Option<i64>,
    pub output_tokens: Option<i64>,
}

#[async_trait]
pub trait AIProvider: Send + Sync {
    async fn analyze(&self, input: &str) -> Result<String>;

    async fn analyze_detailed(&self, input: &str) -> Result<AnalysisResult> {
        let text = self.analyze(input).await?;
        Ok(AnalysisResult {
            text,
            provider: "unknown".to_string(),
            model: "unknown".to_string(),
            input_tokens: None,
            output_tokens: None,
        })
    }

    /// Speech-to-text (Groq Whisper). Default: unsupported.
    async fn transcribe(&self, _audio: &[u8], _file_name: &str) -> Result<String> {
        anyhow::bail!("transcription not supported by this provider")
    }

    /// Multi-turn chat with function/tool calling (chatbot). `tools` are
    /// OpenAI-format tool definition JSON values. Default: unsupported.
    async fn chat_with_tools(
        &self,
        _messages: &[ChatMessage],
        _tools: &[serde_json::Value],
    ) -> Result<ChatResponse> {
        anyhow::bail!("chat/tool-calling not supported by this provider (set GROQ_CHAT_MODEL to a tool-capable model)")
    }

    /// Vision analysis of an image (whiteboard-photo extraction etc.).
    /// Default: unsupported — configure a vision-capable model.
    async fn analyze_image(
        &self,
        _image: &[u8],
        _mime: &str,
        _prompt: &str,
    ) -> Result<AnalysisResult> {
        anyhow::bail!("vision not supported by this provider (set GROQ_VISION_MODEL)")
    }
}
