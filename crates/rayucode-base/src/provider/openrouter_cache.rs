//! Pure OpenRouter catalog cache & pricing types retained in `rayucode-base` so
//! `rayucode-provider-openrouter` and `rayucode-provider-openrouter-runtime` can
//! live disconnected in `crates/un-use-provider/`.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::SystemTime;

const CACHE_TTL_SECS: u64 = 24 * 60 * 60;
const DEFAULT_CACHE_NAMESPACE: &str = "openrouter";

const KNOWN_PROVIDERS: &[&str] = &[
    "Moonshot AI",
    "OpenAI",
    "Anthropic",
    "Fireworks",
    "Together",
    "DeepInfra",
];

const PROVIDER_ALIASES: &[(&str, &str)] = &[
    ("moonshot", "Moonshot AI"),
    ("moonshotai", "Moonshot AI"),
    ("openai", "OpenAI"),
    ("anthropic", "Anthropic"),
    ("fireworks", "Fireworks"),
    ("together", "Together"),
    ("deepinfra", "DeepInfra"),
];

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ModelInfo {
    pub id: String,
    #[serde(default)]
    pub name: String,
    pub context_length: Option<u64>,
    #[serde(default)]
    pub pricing: ModelPricing,
    #[serde(default)]
    pub created: Option<u64>,
    #[serde(default)]
    pub input: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ModelPricing {
    #[serde(default, deserialize_with = "deserialize_optional_string_or_number")]
    pub prompt: Option<String>,
    #[serde(default, deserialize_with = "deserialize_optional_string_or_number")]
    pub completion: Option<String>,
    #[serde(
        default,
        rename = "input_cache_read",
        deserialize_with = "deserialize_optional_string_or_number"
    )]
    pub input_cache_read: Option<String>,
    #[serde(
        default,
        rename = "input_cache_write",
        deserialize_with = "deserialize_optional_string_or_number"
    )]
    pub input_cache_write: Option<String>,
}

fn deserialize_optional_string_or_number<'de, D>(
    deserializer: D,
) -> Result<Option<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = Option::<serde_json::Value>::deserialize(deserializer)?;
    Ok(match value {
        Some(serde_json::Value::String(value)) => Some(value),
        Some(serde_json::Value::Number(value)) => Some(value.to_string()),
        Some(serde_json::Value::Null) | None => None,
        Some(other) => {
            return Err(serde::de::Error::custom(format!(
                "expected string, number, or null for pricing value, got {other}"
            )));
        }
    })
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EndpointInfo {
    pub provider_name: String,
    #[serde(default)]
    pub tag: Option<String>,
    #[serde(default)]
    pub pricing: ModelPricing,
    #[serde(default)]
    pub context_length: Option<u64>,
    #[serde(default)]
    pub max_completion_tokens: Option<u64>,
    #[serde(default)]
    pub quantization: Option<String>,
    #[serde(default)]
    pub uptime_last_30m: Option<f64>,
    #[serde(default)]
    pub latency_last_30m: Option<serde_json::Value>,
    #[serde(default)]
    pub throughput_last_30m: Option<serde_json::Value>,
    #[serde(default)]
    pub supports_implicit_caching: Option<bool>,
    #[serde(default)]
    pub status: Option<i32>,
}

impl EndpointInfo {
    fn extract_p50(value: &serde_json::Value) -> Option<f64> {
        match value {
            serde_json::Value::Number(n) => n.as_f64(),
            serde_json::Value::Object(map) => map.get("p50").and_then(|v| v.as_f64()),
            _ => None,
        }
    }

    pub fn detail_string(&self) -> String {
        let mut parts = Vec::new();
        if let Some(ref prompt) = self.pricing.prompt
            && let Ok(p) = prompt.parse::<f64>()
        {
            parts.push(format!("in ${:.2}/M", p * 1e6));
        }
        if let Some(ref completion) = self.pricing.completion
            && let Ok(c) = completion.parse::<f64>()
        {
            parts.push(format!("out ${:.2}/M", c * 1e6));
        }
        if let Some(ref cache_write) = self.pricing.input_cache_write
            && let Ok(cw) = cache_write.parse::<f64>()
            && cw > 0.0
        {
            parts.push(format!("cache write ${:.2}/M", cw * 1e6));
        }
        if let Some(ref cache_read) = self.pricing.input_cache_read
            && let Ok(cr) = cache_read.parse::<f64>()
            && cr > 0.0
        {
            parts.push(format!("cache read ${:.2}/M", cr * 1e6));
        }
        if let Some(uptime) = self.uptime_last_30m {
            parts.push(format!("{:.0}%", uptime));
        }
        if let Some(ref latency) = self.latency_last_30m
            && let Some(l) = Self::extract_p50(latency)
            && l > 0.0
        {
            parts.push(format!("{:.0}ms p50", l));
        }
        if let Some(ref tps) = self.throughput_last_30m
            && let Some(t) = Self::extract_p50(tps)
            && t > 0.0
        {
            parts.push(format!("{:.0}tps", t));
        }
        if let Some(cache) = self.supports_implicit_caching {
            parts.push(if cache { "cache on" } else { "cache off" }.to_string());
        }
        if let Some(ref q) = self.quantization
            && q != "unknown"
        {
            parts.push(q.clone());
        }
        parts.join(", ")
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiskCache {
    pub cached_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_api_base: Option<String>,
    pub models: Vec<ModelInfo>,
}

#[derive(Debug, Clone)]
struct DiskCacheMemoEntry {
    modified_at: Option<SystemTime>,
    cache: Option<DiskCache>,
}

static DISK_CACHE_MEMO: LazyLock<Mutex<HashMap<PathBuf, DiskCacheMemoEntry>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

#[derive(Debug, Clone, Serialize, Deserialize)]
struct EndpointsDiskCache {
    cached_at: u64,
    endpoints: Vec<EndpointInfo>,
}

#[derive(Debug, Clone)]
struct EndpointsDiskCacheMemoEntry {
    modified_at: Option<SystemTime>,
    cache: Option<EndpointsDiskCache>,
}

static ENDPOINTS_DISK_CACHE_MEMO: LazyLock<Mutex<HashMap<PathBuf, EndpointsDiskCacheMemoEntry>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

#[derive(Debug, Clone)]
pub struct ParsedProvider {
    pub name: String,
    pub allow_fallbacks: bool,
}

#[derive(Debug, Clone)]
pub struct ProviderRouting {
    pub order: Option<Vec<String>>,
    pub allow_fallbacks: bool,
    pub sort: Option<String>,
    pub preferred_min_throughput: Option<u32>,
    pub preferred_max_latency: Option<u32>,
    pub max_price: Option<f64>,
    pub require_parameters: Option<bool>,
}

impl Default for ProviderRouting {
    fn default() -> Self {
        Self {
            order: None,
            allow_fallbacks: true,
            sort: None,
            preferred_min_throughput: None,
            preferred_max_latency: None,
            max_price: None,
            require_parameters: None,
        }
    }
}

fn normalize_provider_name(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let lower = trimmed.to_lowercase();
    for (alias, canonical) in PROVIDER_ALIASES {
        if lower == *alias {
            return (*canonical).to_string();
        }
    }
    for known in KNOWN_PROVIDERS {
        if known.eq_ignore_ascii_case(trimmed) {
            return (*known).to_string();
        }
    }
    let simplified: String = lower
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect();
    for known in KNOWN_PROVIDERS {
        let known_simple: String = known
            .to_lowercase()
            .chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .collect();
        if known_simple == simplified {
            return (*known).to_string();
        }
    }
    trimmed.to_string()
}

pub fn parse_model_spec(raw: &str) -> (String, Option<ParsedProvider>) {
    let trimmed = raw.trim();
    if let Some((model, provider)) = trimmed.rsplit_once('@') {
        let model = model.trim();
        let provider = provider.trim();
        if model.is_empty() {
            return (trimmed.to_string(), None);
        }
        if provider.is_empty() {
            return (model.to_string(), None);
        }
        let provider = provider.trim_end_matches('!').trim();
        if provider.is_empty() || provider.eq_ignore_ascii_case("auto") {
            return (model.to_string(), None);
        }
        let provider = normalize_provider_name(provider);
        return (
            model.to_string(),
            Some(ParsedProvider {
                name: provider,
                allow_fallbacks: false,
            }),
        );
    }
    (trimmed.to_string(), None)
}

pub fn current_unix_secs() -> Option<u64> {
    match std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) {
        Ok(d) => Some(d.as_secs()),
        Err(_) => None,
    }
}

fn sanitize_cache_namespace(raw: &str) -> String {
    let sanitized: String = raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .collect();
    if sanitized.is_empty() {
        DEFAULT_CACHE_NAMESPACE.to_string()
    } else {
        sanitized
    }
}

fn configured_cache_namespace() -> String {
    let raw = match std::env::var("RAYU_OPENROUTER_CACHE_NAMESPACE") {
        Ok(v) if !v.trim().is_empty() => v.trim().to_string(),
        _ => DEFAULT_CACHE_NAMESPACE.to_string(),
    };
    sanitize_cache_namespace(&raw)
}

fn cache_path_for_namespace(namespace: &str) -> PathBuf {
    let namespace = sanitize_cache_namespace(namespace);
    if let Ok(path) = std::env::var("RAYU_HOME") {
        return PathBuf::from(path)
            .join("cache")
            .join(format!("{namespace}_models.json"));
    }
    dirs::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".rayu")
        .join("cache")
        .join(format!("{namespace}_models.json"))
}

fn cache_path() -> PathBuf {
    cache_path_for_namespace(&configured_cache_namespace())
}

fn disk_cache_modified_at(path: &Path) -> Option<SystemTime> {
    let meta = match std::fs::metadata(path) {
        Ok(m) => m,
        Err(_) => return None,
    };
    match meta.modified() {
        Ok(time) => Some(time),
        Err(_) => None,
    }
}

fn fresh_disk_cache(cache: Option<DiskCache>) -> Option<DiskCache> {
    let now = current_unix_secs()?;
    let cache = cache?;
    (now.saturating_sub(cache.cached_at) < CACHE_TTL_SECS).then_some(cache)
}

fn load_disk_cache_entry_from_path(path: PathBuf) -> Option<DiskCache> {
    let modified_at = disk_cache_modified_at(&path);
    if let Ok(memo) = DISK_CACHE_MEMO.lock()
        && let Some(entry) = memo.get(&path)
        && entry.modified_at == modified_at
    {
        return fresh_disk_cache(entry.cache.clone());
    }
    let loaded = match std::fs::read_to_string(&path) {
        Ok(content) => match serde_json::from_str::<DiskCache>(&content) {
            Ok(parsed) => Some(parsed),
            Err(_) => None,
        },
        Err(_) => None,
    };
    if let Ok(mut memo) = DISK_CACHE_MEMO.lock() {
        memo.insert(
            path,
            DiskCacheMemoEntry {
                modified_at,
                cache: loaded.clone(),
            },
        );
    }
    fresh_disk_cache(loaded)
}

pub fn load_disk_cache_entry() -> Option<DiskCache> {
    load_disk_cache_entry_from_path(cache_path())
}

pub fn load_disk_cache_entry_for_namespace(namespace: &str) -> Option<DiskCache> {
    load_disk_cache_entry_from_path(cache_path_for_namespace(namespace))
}

pub fn load_model_pricing_disk_cache_public(model_id: &str) -> Option<ModelPricing> {
    load_disk_cache_entry()?
        .models
        .into_iter()
        .find(|model| model.id == model_id)
        .map(|model| model.pricing)
}

pub type ModelTimestampIndex = HashMap<String, u64>;

pub fn model_created_timestamp(model_id: &str) -> Option<u64> {
    let timestamps = load_model_timestamp_index();
    model_created_timestamp_from_index(model_id, &timestamps)
}

pub fn model_created_timestamp_from_index(
    model_id: &str,
    timestamps: &ModelTimestampIndex,
) -> Option<u64> {
    if let Some(ts) = timestamps.get(model_id).copied() {
        return Some(ts);
    }
    for candidate in openrouter_id_candidates(model_id) {
        if let Some(ts) = timestamps.get(&candidate).copied() {
            return Some(ts);
        }
    }
    None
}

fn openrouter_id_candidates(model: &str) -> Vec<String> {
    let mut candidates = Vec::new();
    if model.starts_with("claude-") || model.starts_with("claude_") {
        candidates.push(format!("anthropic/{model}"));
        if let Some(pos) = model.rfind('-') {
            let mut dotted = model.to_string();
            dotted.replace_range(pos..pos + 1, ".");
            candidates.push(format!("anthropic/{dotted}"));
        }
    } else if model.starts_with("gpt-")
        || model.starts_with("codex-")
        || model.starts_with("o1")
        || model.starts_with("o3")
        || model.starts_with("o4")
    {
        candidates.push(format!("openai/{model}"));
    }
    candidates
}

pub fn load_model_timestamp_index() -> ModelTimestampIndex {
    all_model_timestamps().into_iter().collect()
}

pub fn all_model_timestamps() -> Vec<(String, u64)> {
    load_disk_cache_entry()
        .into_iter()
        .flat_map(|cache| cache.models)
        .filter_map(|m| normalize_model_created_timestamp(m.created).map(|t| (m.id, t)))
        .collect()
}

fn normalize_model_created_timestamp(created: Option<u64>) -> Option<u64> {
    let ts = created?;
    const FIRST_PLAUSIBLE_MODEL_RELEASE_SECS: u64 = 1_577_836_800;
    const ONE_YEAR_SECS: u64 = 365 * 24 * 60 * 60;
    let now_plus_slack = match current_unix_secs() {
        Some(now) => now.saturating_add(ONE_YEAR_SECS),
        None => u64::MAX,
    };
    (FIRST_PLAUSIBLE_MODEL_RELEASE_SECS..=now_plus_slack)
        .contains(&ts)
        .then_some(ts)
}

pub fn save_disk_cache_with_source_for_namespace(
    namespace: &str,
    models: &[ModelInfo],
    source_api_base: Option<&str>,
) {
    let path = cache_path_for_namespace(namespace);
    if let Some(parent) = path.parent()
        && let Err(err) = std::fs::create_dir_all(parent)
    {
        crate::logging::debug(&format!(
            "Failed to create model cache dir {}: {err}",
            parent.display()
        ));
    }
    let now = current_unix_secs().unwrap_or(0);
    let cache = DiskCache {
        cached_at: now,
        source_api_base: source_api_base.map(ToString::to_string),
        models: models.to_vec(),
    };
    if let Ok(content) = serde_json::to_string(&cache)
        && let Err(err) = std::fs::write(&path, content)
    {
        crate::logging::debug(&format!(
            "Failed to write model cache {}: {err}",
            path.display()
        ));
    }
    if let Ok(mut memo) = DISK_CACHE_MEMO.lock() {
        memo.insert(
            path.clone(),
            DiskCacheMemoEntry {
                modified_at: disk_cache_modified_at(&path),
                cache: Some(cache),
            },
        );
    }
}

fn endpoints_cache_path(model: &str) -> PathBuf {
    let safe_name = model.replace('/', "__");
    let namespace = configured_cache_namespace();
    let filename = format!("{namespace}_endpoints_{safe_name}.json");
    if let Ok(path) = std::env::var("RAYU_HOME") {
        return PathBuf::from(path).join("cache").join(filename);
    }
    dirs::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".rayu")
        .join("cache")
        .join(filename)
}

pub fn load_endpoints_disk_cache_public(model: &str) -> Option<(Vec<EndpointInfo>, u64)> {
    let path = endpoints_cache_path(model);
    let modified_at = disk_cache_modified_at(&path);
    let cache = if let Ok(memo) = ENDPOINTS_DISK_CACHE_MEMO.lock()
        && let Some(entry) = memo.get(&path)
        && entry.modified_at == modified_at
    {
        entry.cache.clone()?
    } else {
        let loaded = match std::fs::read_to_string(&path) {
            Ok(content) => match serde_json::from_str::<EndpointsDiskCache>(&content) {
                Ok(parsed) => Some(parsed),
                Err(_) => None,
            },
            Err(_) => None,
        };
        if let Ok(mut memo) = ENDPOINTS_DISK_CACHE_MEMO.lock() {
            memo.insert(
                path.clone(),
                EndpointsDiskCacheMemoEntry {
                    modified_at,
                    cache: loaded.clone(),
                },
            );
        }
        loaded?
    };
    if cache.endpoints.is_empty() {
        return None;
    }
    let now = current_unix_secs()?;
    let age = now.saturating_sub(cache.cached_at);
    Some((cache.endpoints, age))
}

pub fn save_endpoints_disk_cache(model: &str, endpoints: &[EndpointInfo]) {
    let path = endpoints_cache_path(model);
    if let Some(parent) = path.parent()
        && let Err(err) = std::fs::create_dir_all(parent)
    {
        crate::logging::debug(&format!(
            "Failed to create endpoints cache dir {}: {err}",
            parent.display()
        ));
    }
    let now = current_unix_secs().unwrap_or(0);
    let cache = EndpointsDiskCache {
        cached_at: now,
        endpoints: endpoints.to_vec(),
    };
    if let Ok(content) = serde_json::to_string(&cache)
        && let Err(err) = std::fs::write(&path, content)
    {
        crate::logging::debug(&format!(
            "Failed to write endpoints cache {}: {err}",
            path.display()
        ));
    }
    if let Ok(mut memo) = ENDPOINTS_DISK_CACHE_MEMO.lock() {
        memo.insert(
            path.clone(),
            EndpointsDiskCacheMemoEntry {
                modified_at: disk_cache_modified_at(&path),
                cache: Some(cache),
            },
        );
    }
}
