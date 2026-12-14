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

    fn provider_name(&self) -> &str {
        "unknown"
    }
}
