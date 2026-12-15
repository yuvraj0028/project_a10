use anyhow::Result;
use async_trait::async_trait;

#[derive(Debug, Clone)]
pub struct AnalysisResult {
    pub text: String,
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
