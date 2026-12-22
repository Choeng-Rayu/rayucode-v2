//! Authenticated transports for interactive Telegram remote control.

use std::time::Duration;

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};

use crate::rayu;

const TELEGRAM: &str = "https://api.telegram.org";
const MAX_IMAGE: usize = 10 * 1024 * 1024;

#[derive(Clone, Deserialize, Serialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum Mode {
    Hosted {
        account: i64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        auth_product: Option<String>,
    },
    BotFather {
        token: String,
        bot_id: i64,
    },
}

/// Canonical session ID validation shared by Telegram session selection and
/// remote bridge eligibility checks.
pub fn is_valid_session_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
}

pub struct Transport {
    pub mode: Mode,
    client: reqwest::Client,
    bot_origin: String,
}

#[derive(Deserialize)]
pub struct Bot {
    pub id: i64,
    pub username: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostedBot {
    #[serde(default)]
    pub configured: bool,
    #[serde(default, alias = "bot_username")]
    pub username: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Pairing {
    pub code: String,
    #[serde(default, alias = "bot_username")]
    pub bot_username: Option<String>,
    #[serde(default, alias = "deep_link")]
    pub deep_link: Option<String>,
    #[serde(default, alias = "expires_at")]
    pub expires_at: Option<String>,
}

fn deserialize_opt_chat_id<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Option<String>, D::Error> {
    let raw = Option::<Value>::deserialize(deserializer)?;
    match raw {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            Ok((!trimmed.is_empty()).then(|| trimmed.to_owned()))
        }
        Some(Value::Number(n)) => Ok(Some(n.to_string())),
        Some(_) => Err(serde::de::Error::custom(
            "expected chatId as string or integer",
        )),
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Link {
    pub linked: bool,
    #[serde(
        default,
        alias = "chat_id",
        deserialize_with = "deserialize_opt_chat_id"
    )]
    pub chat_id: Option<String>,
    #[serde(default)]
    pub username: Option<String>,
    #[serde(default, alias = "bot_username")]
    pub bot_username: Option<String>,
}

impl Link {
    /// Positive private Telegram chat ID when the backend reports `linked: true`.
    pub fn owner_chat_id(&self) -> Option<i64> {
        if !self.linked {
            return None;
        }
        self.chat_id
            .as_deref()
            .and_then(|id| match id.trim().parse::<i64>() {
                Ok(parsed) if parsed > 0 => Some(parsed),
                _ => None,
            })
    }
}

#[derive(Deserialize)]
struct HostedBatch {
    linked: bool,
    updates: Vec<Delivery>,
}

#[derive(Deserialize)]
pub struct Delivery {
    pub id: i64,
    #[serde(deserialize_with = "decode_update")]
    pub update: Option<Update>,
}

fn decode_update<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Option<Update>, D::Error> {
    let payload = Value::deserialize(deserializer)?;
    Ok(serde_json::from_value(payload).ok())
}

#[derive(Deserialize)]
pub struct Update {
    pub message: Option<Message>,
    pub callback_query: Option<Callback>,
}

#[derive(Deserialize)]
pub struct Message {
    pub message_id: i64,
    pub text: Option<String>,
    pub caption: Option<String>,
    pub chat: Chat,
    pub from: Option<User>,
    pub media_group_id: Option<String>,
    #[serde(default)]
    pub photo: Vec<Photo>,
    pub document: Option<Photo>,
}

#[derive(Deserialize)]
pub struct Photo {
    pub file_id: String,
    pub file_size: Option<usize>,
    pub mime_type: Option<String>,
}

#[derive(Deserialize)]
pub struct Chat {
    pub id: i64,
    #[serde(rename = "type")]
    pub kind: Option<String>,
}

#[derive(Deserialize)]
pub struct User {
    pub id: i64,
    #[serde(default)]
    pub is_bot: bool,
}

#[derive(Deserialize)]
pub struct Callback {
    pub id: String,
    pub from: User,
    pub message: Option<Message>,
    pub data: Option<String>,
}

impl Chat {
    pub fn admits(&self, user: Option<&User>, owner: i64) -> bool {
        self.kind.as_deref() == Some("private")
            && self.id > 0
            && self.id == owner
            && user.is_some_and(|user| !user.is_bot && user.id == owner)
    }
}

#[derive(Debug)]
pub struct PollFailure {
    pub status: u16,
    pub retry_after: Option<u64>,
    pub description: Option<String>,
}

impl PollFailure {
    pub fn is_message_not_modified(&self) -> bool {
        self.status == 400
            && self
                .description
                .as_deref()
                .is_some_and(|d| d.to_ascii_lowercase().contains("message is not modified"))
    }
}

impl std::fmt::Display for PollFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if let Some(desc) = self.description.as_deref().filter(|d| !d.trim().is_empty()) {
            write!(
                f,
                "Telegram request failed (HTTP {}): {}",
                self.status, desc
            )
        } else {
            write!(f, "Telegram request failed (HTTP {})", self.status)
        }
    }
}

impl std::error::Error for PollFailure {}

#[derive(Deserialize)]
struct Envelope<T> {
    result: Option<T>,
    #[serde(default)]
    ok: Option<bool>,
    #[serde(default)]
    parameters: Option<RetryParameters>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    message: Option<String>,
    #[serde(rename = "retryAfter", default)]
    retry_after: Option<u64>,
}

#[derive(Deserialize)]
struct ErrorBody {
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    message: Option<String>,
    #[serde(rename = "retryAfter", default)]
    retry_after: Option<u64>,
    #[serde(default)]
    parameters: Option<RetryParameters>,
}

#[derive(Deserialize)]
struct RetryParameters {
    retry_after: Option<u64>,
}

fn header_retry_after(response: &reqwest::Response) -> Option<u64> {
    response
        .headers()
        .get("retry-after")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse::<u64>().ok())
}

pub fn bot_id(token: &str) -> Option<i64> {
    let (id, secret) = token.split_once(':')?;
    let id = id.parse::<i64>().ok()?;
    (id > 0
        && (20..=128).contains(&secret.len())
        && secret
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-'))
    .then_some(id)
}

pub fn pairing_url(username: &str, code: &str) -> Result<String> {
    fn safe(value: &str) -> bool {
        !value.is_empty()
            && value.len() <= 64
            && value
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
    }
    if !safe(username) || !safe(code) {
        bail!("Invalid Telegram pairing link");
    }
    Ok(format!("https://t.me/{username}?start={code}"))
}

impl Transport {
    pub fn new(mode: Mode) -> Result<Self> {
        if let Mode::BotFather {
            token,
            bot_id: expected,
        } = &mode
            && bot_id(token) != Some(*expected)
        {
            bail!("Invalid BotFather token");
        }
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(8))
            .timeout(Duration::from_secs(35))
            .redirect(reqwest::redirect::Policy::none())
            .build()?;
        Ok(Self {
            mode,
            client,
            bot_origin: TELEGRAM.into(),
        })
    }

    async fn hosted(
        &self,
        method: reqwest::Method,
        path: &str,
        configure: impl Fn(reqwest::RequestBuilder) -> reqwest::RequestBuilder,
    ) -> Result<reqwest::Response> {
        let Mode::Hosted {
            account,
            auth_product,
        } = &self.mode
        else {
            bail!("Rayu account link required");
        };
        let account = *account;
        let preferred = auth_product
            .as_deref()
            .and_then(rayucode_core::product::Product::parse);
        let url = format!("{}{path}", rayu::api_base().trim_end_matches('/'));
        let (product, token) = rayu::telegram_access_token_result(account, preferred, None)
            .await
            .map_err(|err| match err {
                rayu::GatewayCredentialError::TransientRefreshFailed { .. } => {
                    anyhow::anyhow!("{err}")
                }
                rayu::GatewayCredentialError::NotConfigured
                | rayu::GatewayCredentialError::SessionExpired { .. } => {
                    anyhow::anyhow!("Sign in with the linked Rayu account using rayu login rayu")
                }
            })?;
        let send = |client_product: rayucode_core::product::Product, token: &str| {
            Self::request(
                configure(self.client.request(method.clone(), &url))
                    .header("x-rayu-client", rayu::client_product_for(client_product))
                    .bearer_auth(token),
            )
        };
        let response = send(product, &token).await?;
        if response.status() == reqwest::StatusCode::UNAUTHORIZED {
            match rayu::telegram_access_token_result(account, Some(product), Some(&token)).await {
                Ok((renewed_product, renewed_token)) => {
                    return send(renewed_product, &renewed_token).await;
                }
                Err(err @ rayu::GatewayCredentialError::TransientRefreshFailed { .. }) => {
                    return Err(anyhow::anyhow!("{err}"));
                }
                Err(_) => {}
            }
        }
        Ok(response)
    }

    fn bot(&self, method: &str) -> Result<reqwest::RequestBuilder> {
        let Mode::BotFather { token, .. } = &self.mode else {
            bail!("BotFather link required");
        };
        Ok(self
            .client
            .post(format!("{}/bot{token}/{method}", self.bot_origin)))
    }

    async fn request(request: reqwest::RequestBuilder) -> Result<reqwest::Response> {
        // Strip the URL from reqwest errors because BotFather URLs contain the bot token,
        // while preserving the underlying transport failure (DNS, TLS, timeout, refused).
        request
            .send()
            .await
            .map_err(|err| anyhow::anyhow!("Telegram connection failed: {}", err.without_url()))
    }

    async fn read_body_bytes(mut response: reqwest::Response) -> Result<Vec<u8>> {
        const MAX_BODY: usize = 16 * 1024 * 1024;
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|err| {
            anyhow::anyhow!("Telegram response was interrupted: {}", err.without_url())
        })? {
            if body.len() + chunk.len() > MAX_BODY {
                bail!("Telegram response exceeded its size limit");
            }
            body.extend_from_slice(&chunk);
        }
        Ok(body)
    }

    async fn read_json<T: DeserializeOwned>(response: reqwest::Response) -> Result<T> {
        let body = Self::read_body_bytes(response).await?;
        serde_json::from_slice(&body)
            .map_err(|err| anyhow::anyhow!("Invalid Telegram response: {err}"))
    }

    async fn response_error(response: reqwest::Response) -> PollFailure {
        let status = response.status().as_u16();
        let retry_header = header_retry_after(&response);
        let parsed = match Self::read_json::<ErrorBody>(response).await {
            Ok(body) => Some(body),
            Err(error) => {
                crate::logging::debug(&format!(
                    "Could not decode Telegram error response (HTTP {status}): {error}"
                ));
                None
            }
        };
        let retry_after = retry_header.or_else(|| {
            parsed.as_ref().and_then(|body| {
                body.retry_after
                    .or_else(|| body.parameters.as_ref().and_then(|p| p.retry_after))
            })
        });
        let description = parsed.and_then(|body| body.description.or(body.message));
        PollFailure {
            status,
            retry_after,
            description,
        }
    }

    async fn plain<T: DeserializeOwned>(response: reqwest::Response) -> Result<T> {
        if !response.status().is_success() {
            return Err(Self::response_error(response).await.into());
        }
        Self::read_json(response).await
    }

    async fn plain_empty_ok(response: reqwest::Response) -> Result<()> {
        if !response.status().is_success() {
            return Err(Self::response_error(response).await.into());
        }
        if response.status() == reqwest::StatusCode::NO_CONTENT {
            return Ok(());
        }
        let body = Self::read_body_bytes(response).await?;
        if body.iter().all(u8::is_ascii_whitespace) {
            return Ok(());
        }
        let _: Value = serde_json::from_slice(&body)
            .map_err(|err| anyhow::anyhow!("Invalid Telegram response: {err}"))?;
        Ok(())
    }

    async fn envelope<T: DeserializeOwned>(request: reqwest::RequestBuilder) -> Result<T> {
        Self::decode_envelope(Self::request(request).await?).await
    }

    async fn decode_envelope<T: DeserializeOwned>(response: reqwest::Response) -> Result<T> {
        let status = response.status().as_u16();
        let retry_header = header_retry_after(&response);
        let data: Envelope<T> = Self::read_json(response).await.map_err(|_| PollFailure {
            status,
            retry_after: retry_header,
            description: None,
        })?;
        if (200..300).contains(&status)
            && data.ok == Some(true)
            && let Some(result) = data.result
        {
            return Ok(result);
        }
        Err(PollFailure {
            status,
            retry_after: retry_header
                .or(data.retry_after)
                .or_else(|| data.parameters.and_then(|p| p.retry_after)),
            description: data.description.or(data.message),
        }
        .into())
    }

    async fn decode_hosted_relay(response: reqwest::Response) -> Result<Value> {
        let status = response.status().as_u16();
        let retry_header = header_retry_after(&response);
        let body = Self::read_body_bytes(response).await?;
        if (200..300).contains(&status) && body.iter().all(u8::is_ascii_whitespace) {
            return Ok(Value::Null);
        }
        let data: Envelope<Value> = serde_json::from_slice(&body).map_err(|_| PollFailure {
            status,
            retry_after: retry_header,
            description: None,
        })?;
        if (200..300).contains(&status) && data.ok != Some(false) {
            return Ok(data.result.unwrap_or(Value::Null));
        }
        Err(PollFailure {
            status,
            retry_after: retry_header
                .or(data.retry_after)
                .or_else(|| data.parameters.and_then(|p| p.retry_after)),
            description: data.description.or(data.message),
        }
        .into())
    }

    pub async fn get_bot(&self) -> Result<Bot> {
        Self::envelope(self.bot("getMe")?).await
    }

    pub async fn check_polling(&self) -> Result<()> {
        #[derive(Deserialize)]
        struct Webhook {
            url: String,
        }
        let webhook: Webhook = Self::envelope(self.bot("getWebhookInfo")?).await?;
        if !webhook.url.is_empty() {
            bail!("This bot has a webhook. Use a dedicated BotFather bot for Rayu.");
        }
        Ok(())
    }

    pub async fn register_commands(&self) -> Result<()> {
        let commands = [
            ("sessions", "Choose a Rayu session"),
            ("switch", "Switch Rayu sessions"),
            ("status", "Show the linked Rayu session"),
            ("model", "Choose a configured model"),
            ("provider", "Browse configured providers"),
            ("connect", "Set up a provider on the host"),
            ("interrupt", "Cancel the current Telegram turn"),
            ("disconnect", "Disconnect the Telegram chat"),
        ]
        .map(|(command, description)| json!({"command": command, "description": description}));
        let _: bool = Self::envelope(
            self.bot("setMyCommands")?
                .json(&json!({"commands": commands})),
        )
        .await?;
        Ok(())
    }

    pub async fn hosted_bot(&self) -> Result<HostedBot> {
        Self::plain(
            self.hosted(reqwest::Method::GET, "/telegram/bot", |req| req)
                .await?,
        )
        .await
    }

    pub async fn pair(&self) -> Result<Pairing> {
        Self::plain(
            self.hosted(reqwest::Method::POST, "/telegram/pair", |req| req)
                .await?,
        )
        .await
    }

    pub async fn link(&self) -> Result<Link> {
        Self::plain(
            self.hosted(reqwest::Method::GET, "/telegram/link", |req| req)
                .await?,
        )
        .await
    }

    pub async fn unlink(&self) -> Result<()> {
        let response = self
            .hosted(reqwest::Method::DELETE, "/telegram/link", |req| req)
            .await?;
        if response.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(());
        }
        Self::plain_empty_ok(response).await
    }

    pub async fn updates(&self, after: i64, wait: u64) -> Result<(bool, Vec<Delivery>)> {
        match &self.mode {
            Mode::Hosted { .. } => {
                let batch: HostedBatch = Self::plain(
                    self.hosted(reqwest::Method::GET, "/telegram/updates", |req| {
                        req.query(&[("after", after)])
                            .timeout(Duration::from_secs(55))
                    })
                    .await?,
                )
                .await?;
                Ok((batch.linked, batch.updates))
            }
            Mode::BotFather { .. } => {
                let poll_wait = wait.min(25);
                let updates: Vec<Value> = Self::envelope(
                    self.bot("getUpdates")?
                        .timeout(Duration::from_secs(poll_wait + 15))
                        .json(&json!({
                            "offset": after.saturating_add(1),
                            "limit": 50,
                            "timeout": poll_wait,
                            "allowed_updates": ["message", "callback_query"],
                        })),
                )
                .await?;
                Ok((
                    true,
                    updates
                        .into_iter()
                        .filter_map(|payload| {
                            let id = payload.get("update_id")?.as_i64()?;
                            Some(Delivery {
                                id,
                                update: serde_json::from_value(payload).ok(),
                            })
                        })
                        .collect(),
                ))
            }
        }
    }

    async fn relay(&self, method: &str, params: Value) -> Result<Value> {
        match &self.mode {
            Mode::Hosted { .. } => {
                let body = json!({ "method": method, "params": params });
                Self::decode_hosted_relay(
                    self.hosted(reqwest::Method::POST, "/telegram/send", |req| {
                        req.json(&body)
                    })
                    .await?,
                )
                .await
            }
            Mode::BotFather { .. } => Self::envelope(self.bot(method)?.json(&params)).await,
        }
    }

    pub async fn send(&self, chat: i64, text: &str, buttons: Option<Value>) -> Result<i64> {
        let mut params = json!({"chat_id": chat.to_string(), "text": text});
        if let Some(buttons) = buttons {
            params["reply_markup"] = json!({"inline_keyboard": buttons});
        }
        let result = self.relay("sendMessage", params).await?;
        result
            .get("message_id")
            .and_then(Value::as_i64)
            .ok_or_else(|| anyhow::anyhow!("Telegram did not return a message ID"))
    }

    pub async fn edit(&self, chat: i64, message: i64, text: &str) -> Result<()> {
        self.edit_with_buttons(chat, message, text, json!([])).await
    }

    pub async fn edit_with_buttons(
        &self,
        chat: i64,
        message: i64,
        text: &str,
        buttons: Value,
    ) -> Result<()> {
        self.relay(
            "editMessageText",
            json!({
                "chat_id": chat.to_string(),
                "message_id": message,
                "text": text,
                "reply_markup": {"inline_keyboard": buttons},
            }),
        )
        .await?;
        Ok(())
    }

    pub async fn answer(&self, id: &str) -> Result<()> {
        self.relay("answerCallbackQuery", json!({"callback_query_id": id}))
            .await?;
        Ok(())
    }

    pub async fn typing(&self, chat: i64) -> Result<()> {
        self.relay(
            "sendChatAction",
            json!({"chat_id": chat.to_string(), "action": "typing"}),
        )
        .await?;
        Ok(())
    }

    pub async fn device(&self, name: &str, device: &str, version: &str) -> Result<()> {
        let body = json!({
            "deviceName": name,
            "deviceId": device,
            "platform": std::env::consts::OS,
            "arch": std::env::consts::ARCH,
            "version": version,
        });
        Self::plain_empty_ok(
            self.hosted(reqwest::Method::POST, "/devices", |req| req.json(&body))
                .await?,
        )
        .await
    }

    pub async fn snapshot(&self, device: &str, sessions: Vec<Value>) -> Result<()> {
        let body = json!({"sessions": sessions});
        Self::plain_empty_ok(
            self.hosted(
                reqwest::Method::POST,
                &format!("/devices/{device}/snapshot"),
                |req| req.json(&body),
            )
            .await?,
        )
        .await
    }

    pub async fn upload(
        &self,
        chat: i64,
        bytes: Vec<u8>,
        filename: &str,
        video: bool,
    ) -> Result<()> {
        let (method, field) = if video {
            ("sendVideo", "video")
        } else {
            ("sendPhoto", "photo")
        };
        let form = reqwest::multipart::Form::new()
            .text("chat_id", chat.to_string())
            .part(
                field,
                reqwest::multipart::Part::bytes(bytes).file_name(filename.to_owned()),
            );
        let _: Value = Self::envelope(self.bot(method)?.multipart(form)).await?;
        Ok(())
    }

    pub async fn image(&self, photo: &Photo) -> Result<(String, String)> {
        use base64::Engine;
        let engine = base64::engine::general_purpose::STANDARD;
        if photo.file_size.is_some_and(|size| size > MAX_IMAGE) {
            bail!("Telegram image exceeds 10 MiB");
        }
        let bytes = match &self.mode {
            Mode::Hosted { .. } => {
                #[derive(Deserialize)]
                struct File {
                    base64: String,
                }
                let file: File = Self::plain(
                    self.hosted(reqwest::Method::GET, "/telegram/file", |req| {
                        req.query(&[("file_id", &photo.file_id)])
                    })
                    .await?,
                )
                .await?;
                if file.base64.len() > MAX_IMAGE.div_ceil(3) * 4 {
                    bail!("Telegram image exceeds 10 MiB");
                }
                engine.decode(file.base64)?
            }
            Mode::BotFather { token, .. } => {
                #[derive(Deserialize)]
                struct File {
                    file_path: String,
                }
                let file: File = Self::envelope(
                    self.bot("getFile")?
                        .json(&json!({"file_id": photo.file_id})),
                )
                .await?;
                if !file.file_path.split('/').all(|part| {
                    !part.is_empty()
                        && !matches!(part, "." | "..")
                        && part
                            .bytes()
                            .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
                }) {
                    bail!("Invalid Telegram media path");
                }
                let mut response = Self::request(self.client.get(format!(
                    "{}/file/bot{token}/{}",
                    self.bot_origin, file.file_path
                )))
                .await?;
                if !response.status().is_success() {
                    bail!("Telegram image download failed");
                }
                let mut bytes = Vec::new();
                while let Some(chunk) = response
                    .chunk()
                    .await
                    .map_err(|_| anyhow::anyhow!("Telegram image download failed"))?
                {
                    if bytes.len() + chunk.len() > MAX_IMAGE {
                        bail!("Telegram image exceeds 10 MiB");
                    }
                    bytes.extend_from_slice(&chunk);
                }
                bytes
            }
        };
        if bytes.len() > MAX_IMAGE {
            bail!("Telegram image exceeds 10 MiB");
        }
        let mime = if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
            "image/png"
        } else if bytes.starts_with(b"\xff\xd8\xff") {
            "image/jpeg"
        } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
            "image/gif"
        } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
            "image/webp"
        } else {
            bail!("Unsupported Telegram image");
        };
        Ok((mime.into(), engine.encode(bytes)))
    }
}

#[cfg(test)]
#[path = "remote_tests.rs"]
mod remote_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_route_components_and_never_formats_a_token_in_errors() {
        assert_eq!(bot_id("123:abcdefghijklmnopqrstuvwxyz"), Some(123));
        assert_eq!(bot_id("123:abcdefghijklmnopqrstuvwxyz/secret"), None);
        assert!(pairing_url("rayu_bot", "code_123").is_ok());
        assert!(pairing_url("rayu_bot@evil.test", "code").is_err());
    }

    #[test]
    fn admits_only_the_linked_private_sender() {
        let chat = Chat {
            id: 10,
            kind: Some("private".into()),
        };
        let mut user = User {
            id: 10,
            is_bot: false,
        };
        assert!(chat.admits(Some(&user), 10));
        assert!(!chat.admits(Some(&user), 11));
        assert!(!chat.admits(None, 10));
        user.is_bot = true;
        assert!(!chat.admits(Some(&user), 10));
        let missing = Chat { id: 10, kind: None };
        assert!(!missing.admits(Some(&user), 10));
    }
    #[tokio::test]
    async fn botfather_polls_private_updates_and_reports_conflicts() -> Result<()> {
        use std::io::{BufRead, Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
        let address = listener.local_addr()?;
        let server = std::thread::spawn(move || -> Result<()> {
            let examples = [
                (
                    "getMe",
                    "200 OK",
                    json!({"ok":true,"result":{"id":123,"username":"fixture_bot"}}),
                ),
                (
                    "getWebhookInfo",
                    "200 OK",
                    json!({"ok":true,"result":{"url":""}}),
                ),
                (
                    "getUpdates",
                    "200 OK",
                    json!({"ok":true,"result":[{
                        "update_id":10, "message":{"message_id":20,"text":"hello","chat":{"id":42,"type":"private"},"from":{"id":42,"is_bot":false}}
                    }]}),
                ),
                (
                    "getUpdates",
                    "409 Conflict",
                    json!({"ok":false,"description":"conflicting poller"}),
                ),
            ];
            for (method, status, payload) in examples {
                let (mut stream, _) = listener.accept()?;
                stream.set_read_timeout(Some(Duration::from_secs(4)))?;
                let mut reader = std::io::BufReader::new(&mut stream);
                let mut line = String::new();
                reader.read_line(&mut line)?;
                assert!(line.starts_with(&format!(
                    "POST /bot123:abcdefghijklmnopqrstuvwxyz/{method} "
                )));
                let mut size = 0;
                loop {
                    line.clear();
                    if reader.read_line(&mut line)? == 0 || line == "\r\n" {
                        break;
                    }
                    if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                        size = value.trim().parse()?;
                    }
                }
                let mut body = vec![0; size];
                reader.read_exact(&mut body)?;
                if method == "getUpdates" {
                    let request: Value = serde_json::from_slice(&body)?;
                    assert_eq!(request["offset"], 10);
                }
                let body = payload.to_string();
                write!(
                    stream,
                    "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                )?;
            }
            Ok(())
        });
        let mut transport = Transport::new(Mode::BotFather {
            token: "123:abcdefghijklmnopqrstuvwxyz".into(),
            bot_id: 123,
        })?;
        transport.bot_origin = format!("http://{address}");
        assert_eq!(transport.get_bot().await?.username, "fixture_bot");
        transport.check_polling().await?;
        let (linked, updates) = transport.updates(9, 0).await?;
        assert!(linked);
        assert_eq!(updates[0].id, 10);
        let message = updates[0]
            .update
            .as_ref()
            .unwrap()
            .message
            .as_ref()
            .unwrap();
        assert!(message.chat.admits(message.from.as_ref(), 42));
        let Err(error) = transport.updates(9, 0).await else {
            panic!("Expected conflict")
        };
        assert_eq!(error.downcast_ref::<PollFailure>().unwrap().status, 409);
        assert!(!error.to_string().contains("abcdefghijklmnopqrstuvwxyz"));
        server.join().unwrap()
    }

    #[test]
    fn poll_failure_detects_message_not_modified() {
        let not_modified = PollFailure {
            status: 400,
            retry_after: None,
            description: Some("Bad Request: message is not modified".into()),
        };
        assert!(not_modified.is_message_not_modified());

        let other_400 = PollFailure {
            status: 400,
            retry_after: None,
            description: Some("Bad Request: message to edit not found".into()),
        };
        assert!(!other_400.is_message_not_modified());
    }

    #[tokio::test]
    async fn transport_connection_error_preserves_cause_without_leaking_bot_token() -> Result<()> {
        let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
        let unused_addr = listener.local_addr()?;
        drop(listener);

        let secret_token = "123456:SuperSecretBotFatherToken987654321";
        let mut transport = Transport::new(Mode::BotFather {
            token: secret_token.into(),
            bot_id: 123456,
        })?;
        transport.bot_origin = format!("http://{unused_addr}");

        let Err(err) = transport.get_bot().await else {
            panic!("closed port must fail");
        };
        let message = err.to_string();
        assert!(
            !message.contains("SuperSecretBotFatherToken987654321"),
            "error must never leak bot token: {message}"
        );
        assert!(
            message.contains("Telegram connection failed:"),
            "error should include underlying transport cause for diagnostics, got: {message}"
        );
        Ok(())
    }
}
