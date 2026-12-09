pub mod remote;

use crate::logging;
use serde::Deserialize;

const API_BASE: &str = "https://api.telegram.org/bot";

#[derive(Debug, Deserialize)]
struct TelegramResponse<T> {
    ok: bool,
    #[serde(default)]
    description: Option<String>,
    result: Option<T>,
}

#[derive(Debug, Deserialize)]
pub struct Update {
    pub update_id: i64,
    pub message: Option<TelegramMessage>,
}

#[derive(Debug, Deserialize)]
pub struct TelegramMessage {
    pub text: Option<String>,
    pub chat: Chat,
    #[serde(default)]
    pub from: Option<TelegramUser>,
    #[serde(rename = "date")]
    pub _date: i64,
}

#[derive(Debug, Deserialize)]
pub struct Chat {
    pub id: i64,
    #[serde(rename = "type", default)]
    pub kind: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct TelegramUser {
    pub id: i64,
    #[serde(default)]
    pub is_bot: bool,
}

async fn post_send_message(
    client: &reqwest::Client,
    url: &str,
    payload: &serde_json::Value,
) -> anyhow::Result<(reqwest::StatusCode, TelegramResponse<serde_json::Value>)> {
    // Never propagate raw reqwest::Error — its Display impl includes the full
    // request URL, which contains `/bot<TOKEN>/...`.
    let resp = client
        .post(url)
        .json(payload)
        .send()
        .await
        .map_err(|_| anyhow::anyhow!("Telegram API sendMessage request failed"))?;
    let status = resp.status();
    let body: TelegramResponse<serde_json::Value> = resp.json().await.map_err(|_| {
        anyhow::anyhow!("Telegram API sendMessage returned invalid JSON ({status})")
    })?;
    Ok((status, body))
}

pub async fn send_message(
    client: &reqwest::Client,
    bot_token: &str,
    chat_id: &str,
    text: &str,
) -> anyhow::Result<()> {
    let url = format!("{}{}/sendMessage", API_BASE, bot_token);
    let markdown_payload = serde_json::json!({
        "chat_id": chat_id,
        "text": text,
        "parse_mode": "Markdown",
        "disable_web_page_preview": true,
    });
    let (status, body) = post_send_message(client, &url, &markdown_payload).await?;

    if !body.ok {
        // Legacy Telegram Markdown rejects unescaped `_`, `*`, `` ` ``, `[` in
        // session IDs or file paths. Fall back to plain text on 400 parse errors
        // so notifications and acknowledgements are never silently dropped.
        let desc = body.description.unwrap_or_default();
        if status == reqwest::StatusCode::BAD_REQUEST
            && desc.to_ascii_lowercase().contains("can't parse entities")
        {
            let plain_payload = serde_json::json!({
                "chat_id": chat_id,
                "text": text,
                "disable_web_page_preview": true,
            });
            let (plain_status, plain_body) =
                post_send_message(client, &url, &plain_payload).await?;
            if !plain_body.ok {
                anyhow::bail!(
                    "Telegram API error ({}): {}",
                    plain_status,
                    plain_body.description.unwrap_or_default()
                );
            }
            logging::info("Telegram notification sent");
            return Ok(());
        }
        anyhow::bail!("Telegram API error ({}): {}", status, desc);
    }

    logging::info("Telegram notification sent");
    Ok(())
}

pub async fn get_updates(
    client: &reqwest::Client,
    bot_token: &str,
    offset: Option<i64>,
    timeout_secs: u64,
) -> anyhow::Result<Vec<Update>> {
    let url = format!("{}{}/getUpdates", API_BASE, bot_token);
    let mut params = serde_json::json!({
        "timeout": timeout_secs,
        "allowed_updates": ["message"],
    });

    if let Some(off) = offset {
        params["offset"] = serde_json::json!(off);
    }

    let resp = client
        .post(&url)
        .json(&params)
        .timeout(std::time::Duration::from_secs(timeout_secs + 5))
        .send()
        .await
        .map_err(|_| anyhow::anyhow!("Telegram API getUpdates request failed"))?;

    let status = resp.status();
    let body: TelegramResponse<Vec<Update>> = resp
        .json()
        .await
        .map_err(|_| anyhow::anyhow!("Telegram API getUpdates returned invalid JSON ({status})"))?;

    if !body.ok {
        anyhow::bail!(
            "Telegram getUpdates error ({}): {}",
            status,
            body.description.unwrap_or_default()
        );
    }

    Ok(body.result.unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_update() {
        let json = r#"{
            "update_id": 123,
            "message": {
                "text": "hello",
                "chat": {"id": 456, "type": "private"},
                "from": {"id": 456, "is_bot": false},
                "date": 1700000000
            }
        }"#;
        let update: Update = serde_json::from_str(json).unwrap();
        assert_eq!(update.update_id, 123);
        let msg = update.message.unwrap();
        assert_eq!(msg.text.unwrap(), "hello");
        assert_eq!(msg.chat.kind.as_deref(), Some("private"));
        let from = msg.from.unwrap();
        assert_eq!(from.id, 456);
        assert!(!from.is_bot);
    }

    #[test]
    fn test_parse_response() {
        let json = r#"{"ok": true, "result": []}"#;
        let resp: TelegramResponse<Vec<Update>> = serde_json::from_str(json).unwrap();
        assert!(resp.ok);
        assert!(resp.result.unwrap().is_empty());
    }
}
