//! System Admin Pop Messages (`GET {api}/pop-messages/active?product=cli`)
//! and per-product local seen persistence (`~/.rayu/pop-messages-seen-cli.json`).

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::api::gateway_credential;
use super::http_client;
use super::urls::{api_base, config_dir, web_base};

const MAX_SEEN_IDS: usize = 200;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(4);
const SEEN_FILE_NAME: &str = "pop-messages-seen-cli.json";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RayuPopMessage {
    pub id: u64,
    #[serde(default)]
    pub title: Option<String>,
    pub body: String,
    #[serde(default = "default_tone")]
    pub tone: String,
    #[serde(default)]
    pub cta_label: Option<String>,
    #[serde(default)]
    pub cta_url: Option<String>,
    #[serde(default)]
    pub image_url: Option<String>,
    #[serde(default)]
    pub updated_at: Option<String>,
}

fn default_tone() -> String {
    "info".to_string()
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawPopMessage {
    id: i64,
    #[serde(default)]
    title: Option<String>,
    body: String,
    #[serde(default)]
    tone: Option<String>,
    #[serde(default)]
    cta_label: Option<String>,
    #[serde(default)]
    cta_url: Option<String>,
    #[serde(default)]
    image_url: Option<String>,
    #[serde(default)]
    updated_at: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SeenPopMessagesFile {
    seen_ids: Vec<u64>,
    #[serde(default)]
    updated_at: Option<String>,
}

/// Strict URL policy matching `rayu-backend/src/pop-messages/pop-message-url.ts`:
/// allows only `https://...` with a non-empty host or a site-relative path
/// starting with a single `/`. Rejects backslashes, whitespace/control chars,
/// protocol-relative `//`, `http:`, `javascript:`, `data:`, etc.
pub fn is_safe_pop_message_url(raw: &str) -> bool {
    let candidate = raw.trim();
    if candidate.is_empty() || candidate.contains('\\') {
        return false;
    }
    if candidate.bytes().any(|b| b <= 0x20 || b == 0x7f) {
        return false;
    }
    if candidate.starts_with("//") {
        return false;
    }
    if candidate.starts_with('/') {
        return true;
    }
    let Ok(parsed) = url::Url::parse(candidate) else {
        return false;
    };
    parsed.scheme().eq_ignore_ascii_case("https")
        && parsed.host_str().is_some()
        && parsed.username().is_empty()
        && parsed.password().is_none()
}

fn is_safe_base_url(raw: &str) -> bool {
    let Ok(parsed) = url::Url::parse(raw.trim()) else {
        return false;
    };
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return false;
    }
    match parsed.scheme() {
        "https" => parsed.host_str().is_some(),
        "http" => parsed.host_str().is_some_and(is_loopback),
        _ => false,
    }
}

fn pop_messages_http_client() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap_or_else(|_| http_client().clone())
    })
}

/// Validate and resolve a pop-message URL against `web_base` when site-relative.
pub fn resolve_pop_message_url(raw: &str, web_base_url: &str) -> Option<String> {
    if !is_safe_pop_message_url(raw) {
        return None;
    }
    let candidate = raw.trim();
    if candidate.starts_with('/') {
        let base = format!("{}/", web_base_url.trim().trim_end_matches('/'));
        let base_parsed = url::Url::parse(&base).ok()?;
        let joined = base_parsed.join(candidate).ok()?;
        let scheme = joined.scheme();
        if scheme == "https" || (scheme == "http" && joined.host_str().is_some_and(is_loopback)) {
            return Some(joined.to_string());
        }
        return None;
    }
    Some(candidate.to_string())
}

fn is_loopback(host: &str) -> bool {
    let h = host.trim_start_matches('[').trim_end_matches(']');
    h.eq_ignore_ascii_case("localhost") || h == "127.0.0.1" || h == "::1"
}

fn normalize_tone(raw: Option<&str>) -> String {
    match raw.map(str::trim).unwrap_or("info") {
        "info" => "info".to_string(),
        "success" => "success".to_string(),
        "warning" => "warning".to_string(),
        "danger" => "danger".to_string(),
        _ => "info".to_string(),
    }
}

fn parse_raw_item(raw: RawPopMessage, web_base_url: &str) -> Option<RayuPopMessage> {
    if raw.id <= 0 {
        return None;
    }
    let body = raw.body.trim().to_string();
    if body.is_empty() {
        return None;
    }
    let title = raw
        .title
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let raw_cta_label = raw
        .cta_label
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let resolved_cta_url = raw
        .cta_url
        .as_deref()
        .and_then(|u| resolve_pop_message_url(u, web_base_url));
    let (cta_label, cta_url) = match (raw_cta_label, resolved_cta_url) {
        (Some(label), Some(url)) => (Some(label), Some(url)),
        _ => (None, None),
    };
    let image_url = raw
        .image_url
        .as_deref()
        .and_then(|u| resolve_pop_message_url(u, web_base_url));
    let updated_at = raw
        .updated_at
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    Some(RayuPopMessage {
        id: raw.id as u64,
        title,
        body,
        tone: normalize_tone(raw.tone.as_deref()),
        cta_label,
        cta_url,
        image_url,
        updated_at,
    })
}

pub fn seen_pop_messages_path() -> PathBuf {
    config_dir().join(SEEN_FILE_NAME)
}

fn normalize_seen_ids(ids: impl IntoIterator<Item = u64>) -> Vec<u64> {
    let mut ordered: Vec<u64> = Vec::new();
    for id in ids {
        if id == 0 {
            continue;
        }
        if let Some(pos) = ordered.iter().position(|&existing| existing == id) {
            ordered.remove(pos);
        }
        ordered.push(id);
    }
    if ordered.len() > MAX_SEEN_IDS {
        let drop_count = ordered.len() - MAX_SEEN_IDS;
        ordered.drain(0..drop_count);
    }
    ordered
}

pub fn read_seen_pop_message_ids_from(path: &Path) -> Vec<u64> {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    if let Ok(parsed) = serde_json::from_str::<SeenPopMessagesFile>(&raw) {
        return normalize_seen_ids(parsed.seen_ids);
    }
    if let Ok(ids) = serde_json::from_str::<Vec<u64>>(&raw) {
        return normalize_seen_ids(ids);
    }
    Vec::new()
}

pub fn read_seen_pop_message_ids() -> Vec<u64> {
    read_seen_pop_message_ids_from(&seen_pop_messages_path())
}

pub fn mark_pop_message_ids_seen_at(path: &Path, ids: &[u64]) -> Vec<u64> {
    let mut current = read_seen_pop_message_ids_from(path);
    current.extend_from_slice(ids);
    let merged = normalize_seen_ids(current);

    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
        }
    }

    let payload = SeenPopMessagesFile {
        seen_ids: merged.clone(),
        updated_at: Some(chrono::Utc::now().to_rfc3339()),
    };
    if let Ok(json) = serde_json::to_string_pretty(&payload) {
        let tmp = path.with_extension(format!("json.{}.tmp", std::process::id()));
        if std::fs::write(&tmp, format!("{json}\n")).is_ok() {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
            }
            if std::fs::rename(&tmp, path).is_ok() {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
                }
            } else {
                let _ = std::fs::remove_file(&tmp);
            }
        }
    }

    merged
}

pub fn mark_pop_message_id_seen(id: u64) -> Vec<u64> {
    mark_pop_message_ids_seen_at(&seen_pop_messages_path(), &[id])
}

pub fn filter_unseen_pop_messages(
    active: &[RayuPopMessage],
    seen_ids: &[u64],
) -> Vec<RayuPopMessage> {
    let seen: HashSet<u64> = seen_ids.iter().copied().collect();
    active
        .iter()
        .filter(|msg| !seen.contains(&msg.id))
        .cloned()
        .collect()
}

/// Fetch active pop messages for `product` (`"cli"`).
/// Uses OAuth JWT or `RAYU_API_KEY` when available, retries anonymously on 401,
/// and returns `None` silently when offline or on any HTTP/parse failure.
pub async fn fetch_active_pop_messages(product: &str) -> Option<Vec<RayuPopMessage>> {
    let token = gateway_credential().await;
    fetch_active_pop_messages_from(&api_base(), &web_base(), product, token.as_deref()).await
}

pub async fn fetch_active_pop_messages_from(
    api_base_url: &str,
    web_base_url: &str,
    product: &str,
    token: Option<&str>,
) -> Option<Vec<RayuPopMessage>> {
    let clean_api_base = api_base_url.trim().trim_end_matches('/');
    if !is_safe_base_url(clean_api_base) {
        return None;
    }
    let endpoint = format!(
        "{clean_api_base}/pop-messages/active?product={}",
        product.trim()
    );

    let send = |bearer: Option<&str>| {
        let mut req = pop_messages_http_client()
            .get(&endpoint)
            .timeout(REQUEST_TIMEOUT)
            .header("Accept", "application/json")
            .header("x-rayu-client", product.trim());
        if let Some(tok) = bearer
            && !tok.trim().is_empty()
        {
            req = req.bearer_auth(tok.trim());
        }
        req.send()
    };

    let mut resp = send(token).await.ok()?;
    if resp.status() == reqwest::StatusCode::UNAUTHORIZED && token.is_some() {
        resp = send(None).await.ok()?;
    }
    if !resp.status().is_success() {
        return None;
    }
    let raw_items: Vec<RawPopMessage> = resp.json().await.ok()?;
    Some(
        raw_items
            .into_iter()
            .filter_map(|item| parse_raw_item(item, web_base_url))
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_validation_and_relative_resolution() {
        assert!(is_safe_pop_message_url("https://rayucode.com/docs"));
        assert!(is_safe_pop_message_url("/changelog"));
        assert!(!is_safe_pop_message_url("http://evil.example"));
        assert!(!is_safe_pop_message_url("javascript:alert(1)"));
        assert!(!is_safe_pop_message_url("//evil.example"));
        assert!(!is_safe_pop_message_url("/\\evil.example"));
        assert!(!is_safe_pop_message_url("https://rayucode.com/a\nb"));
        assert!(!is_safe_pop_message_url(
            "https://user:pass@evil.example/docs"
        ));
        assert!(is_safe_base_url("https://api.rayucode.com/api"));
        assert!(is_safe_base_url("http://127.0.0.1:4000/api"));
        assert!(!is_safe_base_url("http://evil.example/api"));
        assert!(!is_safe_base_url("https://user:pass@api.rayucode.com/api"));

        assert_eq!(
            resolve_pop_message_url("/docs/cli", "https://rayucode.com").as_deref(),
            Some("https://rayucode.com/docs/cli")
        );
        assert_eq!(
            resolve_pop_message_url("https://status.rayucode.com", "https://rayucode.com")
                .as_deref(),
            Some("https://status.rayucode.com")
        );
        assert_eq!(
            resolve_pop_message_url("javascript:alert(1)", "https://rayucode.com"),
            None
        );
    }

    #[test]
    fn seen_persistence_dedupes_and_caps_at_200() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pop-messages-seen-cli.json");
        assert!(read_seen_pop_message_ids_from(&path).is_empty());

        let first = mark_pop_message_ids_seen_at(&path, &[5, 9, 5]);
        assert_eq!(first, vec![9, 5]);
        assert_eq!(read_seen_pop_message_ids_from(&path), vec![9, 5]);

        let many: Vec<u64> = (1..=250).collect();
        let capped = mark_pop_message_ids_seen_at(&path, &many);
        assert_eq!(capped.len(), 200);
        assert_eq!(capped.first(), Some(&51));
        assert_eq!(capped.last(), Some(&250));
    }

    #[test]
    fn parse_raw_item_sanitizes_unsafe_cta_and_resolves_relative() {
        let ok = parse_raw_item(
            RawPopMessage {
                id: 12,
                title: Some("  Heads up  ".into()),
                body: "  Switch mode with Shift+Tab. ".into(),
                tone: Some("warning".into()),
                cta_label: Some("Docs".into()),
                cta_url: Some("/docs".into()),
                image_url: None,
                updated_at: Some("2026-12-07T09:00:00Z".into()),
            },
            "https://rayucode.com",
        )
        .unwrap();
        assert_eq!(ok.id, 12);
        assert_eq!(ok.title.as_deref(), Some("Heads up"));
        assert_eq!(ok.tone, "warning");
        assert_eq!(ok.cta_url.as_deref(), Some("https://rayucode.com/docs"));

        let unsafe_cta = parse_raw_item(
            RawPopMessage {
                id: 13,
                title: None,
                body: "Body".into(),
                tone: Some("unknown".into()),
                cta_label: Some("Bad".into()),
                cta_url: Some("javascript:alert(1)".into()),
                image_url: None,
                updated_at: None,
            },
            "https://rayucode.com",
        )
        .unwrap();
        assert_eq!(unsafe_cta.tone, "info");
        assert_eq!(unsafe_cta.cta_label, None);
        assert_eq!(unsafe_cta.cta_url, None);
    }
}
