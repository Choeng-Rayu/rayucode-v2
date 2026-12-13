//! Disconnected Antigravity compatibility shim.
//!
//! Both `rayucode-provider-antigravity` and `rayucode-provider-antigravity-runtime`
//! have been moved to `crates/un-use-provider/` and disconnected from the Rayu-only
//! build. This module retains the minimal pure metadata/types needed by existing
//! base code while returning a disabled error on live catalog calls.

use anyhow::Result;
use serde::{Deserialize, Serialize};

pub const DEFAULT_FALLBACK_MODEL: &str = "gemini-3-flash";
pub const AVAILABLE_MODELS: &[&str] = &[
    "claude-opus-4-6-thinking",
    "claude-sonnet-4-6",
    "gemini-3.1-pro-high",
    "gemini-3.1-pro-low",
    "gemini-3-flash",
    "gemini-3-flash-agent",
    "gemini-3.5-flash-low",
    "gpt-oss-120b-medium",
];
pub const DEFAULT_ENDPOINT: &str = "https://daily-cloudcode-pa.googleapis.com";
pub const ENDPOINT_ENV: &str = "RAYU_ANTIGRAVITY_ENDPOINT";

#[derive(Debug, Clone, Default, PartialEq)]
pub struct CatalogSnapshot {
    pub models: Vec<CatalogModel>,
    pub default_model_id: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct CatalogModel {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reset_time: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tag_title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_provider: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_output_tokens: Option<u64>,
    #[serde(default)]
    pub recommended: bool,
    #[serde(default)]
    pub available: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remaining_fraction_milli: Option<u16>,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
pub struct PersistedCatalog {
    pub models: Vec<CatalogModel>,
    pub fetched_at_rfc3339: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_model_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
}

pub fn is_known_model(model: &str) -> bool {
    let normalized = model.trim();
    !normalized.is_empty() && AVAILABLE_MODELS.contains(&normalized)
}

fn is_valid_endpoint_base(value: &str) -> bool {
    let Some(rest) = value
        .strip_prefix("https://")
        .or_else(|| value.strip_prefix("http://"))
    else {
        return false;
    };
    !rest.is_empty() && !value.contains(['?', '#'])
}

pub fn antigravity_endpoint() -> String {
    match std::env::var(ENDPOINT_ENV) {
        Ok(value) => {
            let trimmed = value.trim().trim_end_matches('/');
            if !trimmed.is_empty() && is_valid_endpoint_base(trimmed) {
                trimmed.to_string()
            } else {
                DEFAULT_ENDPOINT.to_string()
            }
        }
        Err(_) => DEFAULT_ENDPOINT.to_string(),
    }
}

pub fn persisted_catalog_path() -> Result<std::path::PathBuf> {
    Ok(crate::storage::app_config_dir()?.join("antigravity_models_cache.json"))
}

pub fn load_persisted_catalog() -> Option<PersistedCatalog> {
    None
}

pub fn persist_catalog(_snapshot: &CatalogSnapshot) {}

pub async fn fetch_catalog_snapshot(_client: &reqwest::Client) -> Result<CatalogSnapshot> {
    anyhow::bail!("{}", crate::rayu::other_providers_disabled_message())
}
