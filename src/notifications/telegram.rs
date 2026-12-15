use crate::config::TelegramAuth;
use anyhow::{Context, Result};
use reqwest::Client;
use serde::Deserialize;
use serde_json::json;
use std::time::Duration;

#[derive(Clone)]
pub struct TelegramNotifier {
    client: Client,
    bot_token: String,
    pub auth: TelegramAuth,
}

// Manual Debug: the derived impl would print the bot token.
impl std::fmt::Debug for TelegramNotifier {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TelegramNotifier")
            .field("bot_token", &"<redacted>")
            .field("auth", &self.auth)
            .finish_non_exhaustive()
    }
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
#[allow(dead_code)]
#[derive(Clone)]
pub struct TgMessage {
    pub chat: TgChat,
    pub from: Option<TgUser>,
    pub text: Option<String>,
    pub caption: Option<String>,
    pub voice: Option<TgVoice>,
    pub photo: Option<Vec<TgPhotoSize>>,
    pub document: Option<TgDocument>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct TgChat {
    pub id: i64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct TgUser {
    pub id: i64,
    pub username: Option<String>,
}

#[derive(Debug, Deserialize)]
#[allow(dead_code)]
#[derive(Clone)]
pub struct TgVoice {
    pub file_id: String,
    pub duration: Option<i64>,
    pub mime_type: Option<String>,
}

#[derive(Debug, Deserialize)]
#[allow(dead_code)]
#[derive(Clone)]
pub struct TgPhotoSize {
    pub file_id: String,
    pub width: Option<i64>,
    pub height: Option<i64>,
    pub file_size: Option<i64>,
}

#[derive(Debug, Deserialize)]
#[allow(dead_code)]
#[derive(Clone)]
pub struct TgDocument {
    pub file_id: String,
    pub file_name: Option<String>,
    pub mime_type: Option<String>,
    pub file_size: Option<i64>,
}

#[derive(Debug, Deserialize)]
struct TgFile {
    file_path: String,
}

impl TelegramNotifier {
    pub fn new(bot_token: String, auth: TelegramAuth) -> Result<Self> {
        let client = Client::builder()
            .timeout(Duration::from_secs(60))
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

    async fn call_value(&self, method: &str, body: &serde_json::Value) -> Result<serde_json::Value> {
        let url = self.api_url(method);
        let resp = self
            .client
            .post(url)
            .json(body)
            .send()
            .await
            .with_context(|| format!("telegram {method} request failed"))?;
        let status = resp.status();
        let payload: TgResponse<serde_json::Value> = resp
            .json()
            .await
            .with_context(|| format!("telegram {method} invalid json (status {status})"))?;
        if !payload.ok {
            anyhow::bail!(
                "telegram {method} failed: {}",
                payload.description.unwrap_or_else(|| "unknown error".to_string())
            );
        }
        Ok(payload.result.unwrap_or(serde_json::Value::Null))
    }

    pub async fn send_message(&self, chat_id: i64, text: &str) -> Result<()> {
        // Telegram caps at 4096 chars; chunk on existing newlines when needed.
        if text.chars().count() <= 4000 {
            return self.send_message_once(chat_id, text).await;
        }
        let mut sent_any = false;
        let mut rest = text.to_string();
        while rest.chars().count() > 4000 {
            let split = rest
                .char_indices()
                .filter(|(_, c)| *c == '\n')
                .take_while(|(i, _)| *i <= 3900)
                .last()
                .map(|(i, _)| i)
                .unwrap_or_else(|| {
                    // Hard split at ~3900 chars by byte index of char boundary.
                    rest.char_indices().nth(3900).map(|(i, _)| i).unwrap_or(rest.len())
                });
            let (head, tail) = rest.split_at(split.max(1));
            self.send_message_once(chat_id, head.trim_end()).await?;
            sent_any = true;
            rest = tail.trim_start().to_string();
        }
        if !rest.is_empty() || !sent_any {
            self.send_message_once(chat_id, &rest).await?;
        }
        Ok(())
    }

    async fn send_message_once(&self, chat_id: i64, text: &str) -> Result<()> {
        let body = json!({
            "chat_id": chat_id,
            "text": text,
            "disable_web_page_preview": true,
        });
        self.call_value("sendMessage", &body).await?;
        Ok(())
    }

    pub async fn send_photo(
        &self,
        chat_id: i64,
        photo_bytes: &[u8],
        file_name: &str,
        caption: Option<&str>,
    ) -> Result<i64> {
        if photo_bytes.is_empty() || photo_bytes.len() > 10 * 1024 * 1024 {
            anyhow::bail!("photo size out of range");
        }
        let part = reqwest::multipart::Part::bytes(photo_bytes.to_vec())
            .file_name(file_name.to_string())
            .mime_str("image/jpeg")
            .context("invalid photo mime")?;
        let mut form = reqwest::multipart::Form::new()
            .part("photo", part)
            .text("chat_id", chat_id.to_string());
        if let Some(cap) = caption {
            form = form.text("caption", cap.chars().take(1000).collect::<String>());
        }
        let url = self.api_url("sendPhoto");
        let resp = self
            .client
            .post(url)
            .multipart(form)
            .send()
            .await
            .context("telegram sendPhoto request failed")?;
        let status = resp.status();
        let payload: TgResponse<serde_json::Value> = resp
            .json()
            .await
            .with_context(|| format!("telegram sendPhoto invalid json (status {status})"))?;
        if !payload.ok {
            anyhow::bail!(
                "telegram sendPhoto failed: {}",
                payload.description.unwrap_or_else(|| "unknown error".to_string())
            );
        }
        let message_id = payload
            .result
            .as_ref()
            .and_then(|r| r.get("message_id"))
            .and_then(|m| m.as_i64())
            .unwrap_or(0);
        Ok(message_id)
    }

    /// Replace the photo in an existing message (pseudo-live feed: edit the
    /// same message with a fresh camera frame every few seconds).
    pub async fn edit_message_media_photo(
        &self,
        chat_id: i64,
        message_id: i64,
        photo_bytes: &[u8],
        file_name: &str,
    ) -> Result<()> {
        if photo_bytes.is_empty() || photo_bytes.len() > 10 * 1024 * 1024 {
            anyhow::bail!("photo size out of range");
        }
        let part = reqwest::multipart::Part::bytes(photo_bytes.to_vec())
            .file_name(file_name.to_string())
            .mime_str("image/jpeg")
            .context("invalid photo mime")?;
        let media_json = serde_json::to_string(&json!({
            "type": "photo",
            "media": "attach://photo"
        }))
        .context("media json")?;
        let form = reqwest::multipart::Form::new()
            .part("photo", part)
            .text("chat_id", chat_id.to_string())
            .text("message_id", message_id.to_string())
            .text("media", media_json);
        let url = self.api_url("editMessageMedia");
        let resp = self
            .client
            .post(url)
            .multipart(form)
            .send()
            .await
            .context("telegram editMessageMedia request failed")?;
        let status = resp.status();
        let payload: TgResponse<serde_json::Value> = resp
            .json()
            .await
            .with_context(|| format!("telegram editMessageMedia invalid json (status {status})"))?;
        if !payload.ok {
            anyhow::bail!(
                "telegram editMessageMedia failed: {}",
                payload.description.unwrap_or_else(|| "unknown error".to_string())
            );
        }
        Ok(())
    }

    /// Download a file the user sent (voice/photo/document) via getFile.
    pub async fn download_file(&self, file_id: &str) -> Result<(Vec<u8>, String)> {
        let info = self
            .call_value("getFile", &json!({"file_id": file_id}))
            .await?;
        let file: TgFile = serde_json::from_value(info).context("getFile result malformed")?;
        let url = format!(
            "https://api.telegram.org/file/bot{}/{}",
            self.bot_token, file.file_path
        );
        let resp = self
            .client
            .get(&url)
            .send()
            .await
            .context("telegram file download failed")?;
        if !resp.status().is_success() {
            anyhow::bail!("telegram file download status={}", resp.status());
        }
        let bytes = resp.bytes().await.context("reading telegram file failed")?;
        if bytes.len() > 25 * 1024 * 1024 {
            anyhow::bail!("downloaded file too large ({} bytes)", bytes.len());
        }
        Ok((bytes.to_vec(), file.file_path))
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

/// Pick the largest photo variant (Telegram sends several sizes).
pub fn largest_photo<'a>(photos: &'a [TgPhotoSize]) -> Option<&'a TgPhotoSize> {
    photos.iter().max_by_key(|p| p.width.unwrap_or(0) * p.height.unwrap_or(0))
}
