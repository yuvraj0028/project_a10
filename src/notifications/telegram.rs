use anyhow::{Context, Result};
use reqwest::Client;
use serde::Deserialize;
use serde_json::json;
use std::time::Duration;

#[derive(Debug, Clone, Default)]
pub struct TelegramAuth {
    pub user_ids: Vec<i64>,
    pub usernames: Vec<String>,
}

impl TelegramAuth {
    pub fn allows(&self, user_id: i64, username: Option<&str>) -> bool {
        if self.user_ids.contains(&user_id) {
            return true;
        }
        if let Some(u) = username {
            let norm = u.trim().trim_start_matches('@').to_lowercase();
            if !norm.is_empty() && self.usernames.iter().any(|a| a == &norm) {
                return true;
            }
        }
        false
    }
}

#[derive(Debug, Clone)]
pub struct TelegramNotifier {
    client: Client,
    bot_token: String,
    pub auth: TelegramAuth,
}

#[derive(Debug, Deserialize)]
struct TgResponse<T> {
    ok: bool,
    result: Option<T>,
    description: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct TgUpdate {
    pub update_id: i64,
    pub message: Option<TgMessage>,
}

#[derive(Debug, Deserialize)]
pub struct TgMessage {
    pub chat: TgChat,
    pub from: Option<TgUser>,
    pub text: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct TgChat {
    pub id: i64,
}

#[derive(Debug, Deserialize)]
pub struct TgUser {
    pub id: i64,
    pub username: Option<String>,
}

impl TelegramNotifier {
    pub fn new(bot_token: String, auth: TelegramAuth) -> Result<Self> {
        let client = Client::builder()
            .timeout(Duration::from_secs(30))
            .build()
            .context("failed to build telegram http client")?;
        Ok(Self {
            client,
            bot_token,
            auth,
        })
    }

    pub fn is_authorized(&self, user_id: i64, username: Option<&str>) -> bool {
        self.auth.allows(user_id, username)
    }

    fn api_url(&self, method: &str) -> String {
        format!("https://api.telegram.org/bot{}/{}", self.bot_token, method)
    }

    pub async fn send_message(&self, chat_id: i64, text: &str) -> Result<()> {
        let url = self.api_url("sendMessage");
        let body = json!({
            "chat_id": chat_id,
            "text": text,
            "disable_web_page_preview": true,
        });
        let resp = self
            .client
            .post(url)
            .json(&body)
            .send()
            .await
            .context("telegram sendMessage request failed")?;
        let status = resp.status();
        let payload: TgResponse<serde_json::Value> = resp
            .json()
            .await
            .with_context(|| format!("telegram sendMessage invalid json (status {status})"))?;
        if !payload.ok {
            anyhow::bail!(
                "telegram sendMessage failed: {}",
                payload.description.unwrap_or_else(|| "unknown error".to_string())
            );
        }
        Ok(())
    }

    pub async fn get_updates(&self, offset: Option<i64>, timeout_secs: u64) -> Result<Vec<TgUpdate>> {
        let url = self.api_url("getUpdates");
        let mut body = json!({
            "timeout": timeout_secs,
            "allowed_updates": ["message"],
        });
        if let Some(o) = offset {
            body["offset"] = json!(o);
        }
        let resp = self
            .client
            .post(url)
            .json(&body)
            .timeout(Duration::from_secs(timeout_secs + 10))
            .send()
            .await
            .context("telegram getUpdates request failed")?;
        let status = resp.status();
        let payload: TgResponse<Vec<TgUpdate>> = resp
            .json()
            .await
            .with_context(|| format!("telegram getUpdates invalid json (status {status})"))?;
        if !payload.ok {
            anyhow::bail!(
                "telegram getUpdates failed: {}",
                payload.description.unwrap_or_else(|| "unknown error".to_string())
            );
        }
        Ok(payload.result.unwrap_or_default())
    }
}
