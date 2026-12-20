//! Live model catalog for the Rayu provider.
//!
//! Two credential routes, two endpoints, one catalog shape:
//!
//! * JWT session → `GET {api_base()}/me/entitlements` (via
//!   [`rayucode_base::rayu::fetch_entitlements`]). `allowedModels` are USABLE;
//!   `hostedModels` (when present) are VISIBLE to every signed-in user.
//! * API key → `GET {gateway_base()}/v1/models` with the `rayu_sk_live_…` key
//!   as a Bearer credential. OpenAI-style `{"object":"list","data":[…]}`.
//!
//! Discovery rules (AGENTS.md): the arrays below are OFFLINE FALLBACKS, never
//! release allowlists. A model added in the Rayu admin dashboard must appear in
//! the picker on the next prefetch/refresh with no rayu release. Cached
//! prefetch honors a TTL; explicit refresh bypasses fresh caches; network,
//! auth, and malformed-response failures preserve the last good catalog; the
//! persistent cache is scoped to the endpoint (and credential route) that
//! produced it, under the shared `rayu` namespace.

use anyhow::{Context, Result, bail};
use rayucode_core::product::Product;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime};

/// Freshness window for the in-memory and on-disk catalog (5 minutes).
/// Explicit refresh ([`CatalogCache::force_refresh`]) bypasses it entirely.
pub(crate) const CATALOG_TTL_SECS: u64 = 5 * 60;

/// Matches the 15s budget the other provider catalog fetches use.
const CATALOG_TIMEOUT: Duration = Duration::from_secs(15);

/// Which credential produced a catalog. The two routes fetch different
/// endpoints with different usability semantics, so a cache entry is only
/// valid for the route that wrote it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CatalogRoute {
    Jwt,
    ApiKey,
}

/// One catalog row. `usable` is false for a hosted model the signed-in plan
/// can SEE but not USE (JWT route only); API-key rows are always usable.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RayuCatalogModel {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_input_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_output_tokens: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credit_multiplier: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_reasoning: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_image: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_tools: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access_status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requires_policy: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policy_version: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policy_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_url: Option<String>,
    pub usable: bool,
}

/// Rayu's catalog is 100% live and server-managed: never fabricate hardcoded
/// model IDs that may not exist on the user's gateway. When no live or disk-
/// cached catalog exists yet, return an empty list until prefetch completes.
pub(crate) fn fallback_models() -> Vec<RayuCatalogModel> {
    Vec::new()
}

/// Mirror of rayu-cli `sanitizeRemoteModelId`: a catalog response is untrusted
/// input, and an id carrying control characters (notably `\u0000`, which other
/// runtimes use as a provider-routing separator) could spoof routing. Unusable
/// ids are dropped, never repaired.
pub(crate) fn sanitize_model_id(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().count() > 512 {
        return None;
    }
    if trimmed.chars().any(char::is_control) {
        return None;
    }
    if !trimmed
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || "._:/@+-".contains(c))
    {
        return None;
    }
    Some(trimmed.to_string())
}

fn optional_trimmed(value: Option<&serde_json::Value>) -> Option<String> {
    value
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn optional_bool(value: Option<&serde_json::Value>) -> Option<bool> {
    value.and_then(|v| v.as_bool())
}

/// Only a positive, finite window is recorded (mirrors rayu-cli
/// `hostedContextWindows`): a missing/zero/negative value must leave the model
/// on rayu's own default instead of budgeting against a bogus window.
fn optional_window(value: Option<&serde_json::Value>) -> Option<u64> {
    let raw = value.and_then(|v| v.as_f64())?;
    (raw.is_finite() && raw > 0.0).then_some(raw.floor() as u64)
}

fn optional_positive_u32(value: Option<&serde_json::Value>) -> Option<u32> {
    let raw = value.and_then(|v| v.as_f64())?;
    (raw.is_finite() && raw > 0.0 && raw <= f64::from(u32::MAX)).then_some(raw.floor() as u32)
}

fn optional_positive_f64(value: Option<&serde_json::Value>) -> Option<f64> {
    let raw = value.and_then(|v| v.as_f64())?;
    (raw.is_finite() && raw > 0.0).then_some(raw)
}

fn model_from_entry(
    entry: &rayucode_base::rayu::RayuModelEntry,
    id: String,
    usable: bool,
) -> RayuCatalogModel {
    let label = entry
        .label
        .as_deref()
        .map(str::trim)
        .filter(|label| !label.is_empty() && *label != id)
        .map(str::to_string);
    let description = entry
        .description
        .as_deref()
        .map(str::trim)
        .filter(|description| !description.is_empty())
        .map(str::to_string);
    let context_window = entry.context_window.filter(|window| *window > 0);
    let max_input_tokens = entry.max_input_tokens.filter(|tokens| *tokens > 0);
    let max_output_tokens = entry.max_output_tokens.filter(|tokens| *tokens > 0);
    let credit_multiplier = entry
        .credit_multiplier
        .filter(|mult| mult.is_finite() && *mult > 0.0);
    RayuCatalogModel {
        id,
        label,
        description,
        context_window,
        max_input_tokens,
        max_output_tokens,
        credit_multiplier,
        supports_reasoning: entry.supports_reasoning,
        supports_image: entry.supports_image,
        supports_tools: entry.supports_tools,
        access_mode: entry
            .access_mode
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        access_status: entry
            .access_status
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        requires_policy: entry.requires_policy,
        policy_version: entry.policy_version.filter(|v| *v > 0),
        policy_title: entry
            .policy_title
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        request_url: entry
            .request_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        usable,
    }
}

fn access_status_blocks_use(access_status: Option<&str>) -> bool {
    matches!(
        access_status,
        Some(
            "request_required"
                | "request_rejected"
                | "request_pending"
                | "policy_acceptance_required"
                | "identity_verification_required"
                | "permission_required"
                | "denied"
        )
    )
}

/// Map a `/me/entitlements` payload onto catalog rows.
///
/// Visibility mirrors rayu-cli `syncRayuHostedProvider`: `hostedModels` when
/// present, else `allowedModels`. Usability is membership in `allowedModels`
/// and not blocked by an unsatisfied access/policy gate.
/// Order is preserved (admin dashboard order) and ids are deduplicated.
pub(crate) fn catalog_from_entitlements(
    entitlements: &rayucode_base::rayu::RayuEntitlements,
) -> Vec<RayuCatalogModel> {
    let allowed: HashSet<String> = entitlements
        .allowed_models
        .iter()
        .filter_map(|entry| sanitize_model_id(&entry.code))
        .collect();
    let visible = entitlements
        .hosted_models
        .as_deref()
        .unwrap_or(&entitlements.allowed_models);
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for entry in visible {
        let Some(id) = sanitize_model_id(&entry.code) else {
            continue;
        };
        if !seen.insert(id.clone()) {
            continue;
        }
        let status = entry
            .access_status
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let usable = allowed.contains(&id) && !access_status_blocks_use(status);
        out.push(model_from_entry(entry, id, usable));
    }
    out
}

/// Parsed gateway `/v1/models` payload.
pub(crate) struct ParsedGatewayModels {
    pub models: Vec<RayuCatalogModel>,
    pub default_subagent_model: Option<String>,
    pub subagent_tiers: Option<serde_json::Value>,
}

/// Parse the gateway's OpenAI-style `/v1/models` body (API-key route).
///
/// Real schema: `{"object":"list","data":[{"id","object","owned_by","label",
/// "description","contextWindow","supportsReasoning","supportsImage",
/// "supportsTools"}],"defaultSubagentModel":"example-model-b",
/// "subagentTiers":{"fast","balanced","capable"}}`.
/// A malformed body is an ERROR (not an empty catalog) so the caller preserves
/// the last good catalog instead of persisting garbage.
pub(crate) fn parse_gateway_models(body: &str) -> Result<ParsedGatewayModels> {
    let value: serde_json::Value =
        serde_json::from_str(body).context("Rayu /v1/models response is not valid JSON")?;
    let data = value
        .get("data")
        .and_then(|data| data.as_array())
        .context("Rayu /v1/models response has no `data` array")?;
    let default_subagent_model = match value.get("defaultSubagentModel") {
        None | Some(serde_json::Value::Null) => None,
        Some(serde_json::Value::String(code)) => Some(code.clone()),
        Some(_) => bail!("Rayu /v1/models `defaultSubagentModel` must be a string or null"),
    };
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for item in data {
        let Some(raw_id) = item.get("id").and_then(|id| id.as_str()) else {
            continue;
        };
        let Some(id) = sanitize_model_id(raw_id) else {
            continue;
        };
        if !seen.insert(id.clone()) {
            continue;
        }
        let label = optional_trimmed(item.get("label")).filter(|label| *label != id);
        let access_status = optional_trimmed(item.get("accessStatus"));
        let usable = !access_status_blocks_use(access_status.as_deref());
        out.push(RayuCatalogModel {
            id,
            label,
            description: optional_trimmed(item.get("description")),
            context_window: optional_window(item.get("contextWindow")),
            max_input_tokens: optional_window(item.get("maxInputTokens")),
            max_output_tokens: optional_positive_u32(item.get("maxOutputTokens")),
            credit_multiplier: optional_positive_f64(item.get("creditMultiplier")),
            supports_reasoning: optional_bool(item.get("supportsReasoning")),
            supports_image: optional_bool(item.get("supportsImage")),
            supports_tools: optional_bool(item.get("supportsTools")),
            access_mode: optional_trimmed(item.get("accessMode")),
            access_status,
            requires_policy: optional_bool(item.get("requiresPolicy")),
            policy_version: optional_positive_u32(item.get("policyVersion")),
            policy_title: optional_trimmed(item.get("policyTitle")),
            request_url: optional_trimmed(item.get("requestUrl")),
            usable,
        });
    }
    let tiers = value
        .get("subagentTiers")
        .filter(|tiers| tiers.is_object())
        .cloned();
    Ok(ParsedGatewayModels {
        models: out,
        default_subagent_model,
        subagent_tiers: tiers,
    })
}

/// Validate the admin-published `defaultSubagentModel` against the live catalog.
///
/// Only accepts a sanitized public model code that is present in `models`,
/// marked usable for this caller, and tool-capable (`supports_tools != Some(false)`).
/// Never falls back to legacy `subagentTiers`.
pub(crate) fn parse_default_subagent_model(
    raw: Option<&str>,
    models: &[RayuCatalogModel],
) -> Option<String> {
    let code = sanitize_model_id(raw?)?;
    models
        .iter()
        .find(|model| model.id == code && model.usable && model.supports_tools != Some(false))
        .map(|model| model.id.clone())
}

/// Mirror of rayu-cli `parseSubagentTiers`: only the three known tier names,
/// only string values, and only codes present in the catalog.
pub(crate) fn parse_subagent_tiers(
    raw: Option<&serde_json::Value>,
    catalog: &[String],
) -> HashMap<String, String> {
    let mut out = HashMap::new();
    let Some(object) = raw.and_then(|value| value.as_object()) else {
        return out;
    };
    for tier in ["fast", "balanced", "capable"] {
        if let Some(code) = object.get(tier).and_then(|value| value.as_str())
            && catalog.iter().any(|id| id == code)
        {
            out.insert(tier.to_string(), code.to_string());
        }
    }
    out
}

/// Model ids that read as a cheap/fast tier (rayu-cli `SMALL_FAST_PATTERN`).
const SMALL_FAST_MARKERS: &[&str] = &["flash", "mini", "lite", "small", "haiku", "air", "nano"];

pub(crate) fn is_small_fast(id: &str) -> bool {
    let lower = id.to_ascii_lowercase();
    SMALL_FAST_MARKERS
        .iter()
        .any(|marker| lower.contains(marker))
}

/// JWT (hosted) default: first USABLE model (`allowedModels[0]`), else the
/// first visible catalog entry (`hostedModels[0]`). Mirrors rayu-cli
/// `syncRayuHostedProvider`'s `preferredCode`.
pub(crate) fn hosted_default_model(models: &[RayuCatalogModel]) -> Option<String> {
    models
        .iter()
        .find(|model| model.usable)
        .or_else(|| models.first())
        .map(|model| model.id.clone())
}

/// API-key default: first id NOT matching the cheap-tier pattern, else the
/// first id. Mirrors rayu-cli `pickRayuDefaultModels`.
pub(crate) fn api_key_default_model(models: &[RayuCatalogModel]) -> Option<String> {
    models
        .iter()
        .find(|model| !is_small_fast(&model.id))
        .or_else(|| models.first())
        .map(|model| model.id.clone())
}

pub(crate) fn default_model_for(
    route: CatalogRoute,
    models: &[RayuCatalogModel],
) -> Option<String> {
    match route {
        CatalogRoute::Jwt => hosted_default_model(models),
        CatalogRoute::ApiKey => api_key_default_model(models),
    }
}

/// Small-fast companion default: first cheap-tier id, else the primary default
/// (rayu-cli `pickRayuDefaultModels` reuses the primary when nothing matches).
/// Exposed for side-query/subagent routing surfaces; the chat default itself
/// is [`default_model_for`].
pub fn small_fast_model_for(route: CatalogRoute, models: &[RayuCatalogModel]) -> Option<String> {
    models
        .iter()
        .find(|model| is_small_fast(&model.id))
        .map(|model| model.id.clone())
        .or_else(|| default_model_for(route, models))
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

fn cache_dir() -> PathBuf {
    if let Ok(path) = std::env::var("RAYU_HOME") {
        return PathBuf::from(path).join("cache");
    }
    dirs::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".rayu")
        .join("cache")
}

/// Endpoint- and credential-scoped cache path under the shared `rayu`
/// namespace. The endpoint, credential route, AND credential scope (user ID for
/// JWT or key fingerprint for API key) are hashed into the file name and
/// re-validated from the file body on load, so switching endpoints, accounts,
/// or restricted API keys never serves a foreign catalog.
pub(crate) fn cache_path(endpoint: &str, route: CatalogRoute, credential_scope: &str) -> PathBuf {
    let scope = format!(
        "{}|{}|{}",
        route_tag(route),
        endpoint.trim_end_matches('/'),
        credential_scope
    );
    cache_dir().join(format!(
        "{}_models_{:016x}.json",
        rayucode_base::rayu::RAYU_CACHE_NAMESPACE,
        rayucode_provider_core::stable_hash_str(&scope)
    ))
}

fn route_tag(route: CatalogRoute) -> &'static str {
    match route {
        CatalogRoute::Jwt => "jwt",
        CatalogRoute::ApiKey => "apikey",
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct DiskCatalog {
    cached_at: u64,
    source_endpoint: String,
    route: CatalogRoute,
    #[serde(default)]
    credential_scope: String,
    models: Vec<RayuCatalogModel>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    default_subagent_model: Option<String>,
    #[serde(default)]
    subagent_tiers: HashMap<String, String>,
}

impl DiskCatalog {
    fn into_cached(self, disk_modified_at: Option<SystemTime>) -> CachedCatalog {
        let default_subagent_model =
            parse_default_subagent_model(self.default_subagent_model.as_deref(), &self.models);
        CachedCatalog {
            models: self.models,
            route: self.route,
            endpoint: self.source_endpoint,
            credential_scope: self.credential_scope,
            fetched_at: self.cached_at,
            stale: false,
            disk_modified_at,
            default_subagent_model,
            subagent_tiers: self.subagent_tiers,
        }
    }
}

type DiskMemo = Mutex<HashMap<PathBuf, (Option<SystemTime>, Option<DiskCatalog>)>>;

fn disk_memo() -> &'static DiskMemo {
    static MEMO: OnceLock<DiskMemo> = OnceLock::new();
    MEMO.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Load the persistent catalog and filesystem mtime for EXACTLY this endpoint,
/// route, and credential scope, regardless of age (freshness is decided by the
/// caller; stale entries are still the last-good catalog on failure).
fn load_disk_with_mtime(
    endpoint: &str,
    route: CatalogRoute,
    credential_scope: &str,
) -> Option<(Option<SystemTime>, DiskCatalog)> {
    let path = cache_path(endpoint, route, credential_scope);
    let endpoint = endpoint.trim_end_matches('/');
    let modified_at = std::fs::metadata(&path).ok()?.modified().ok();
    if let Ok(memo) = disk_memo().lock()
        && let Some((memo_modified, cache)) = memo.get(&path)
        && *memo_modified == modified_at
    {
        return cache.clone().map(|disk| (modified_at, disk));
    }
    let loaded = std::fs::read_to_string(&path)
        .ok()
        .and_then(|content| serde_json::from_str::<DiskCatalog>(&content).ok())
        .filter(|cache| {
            cache.source_endpoint == endpoint
                && cache.route == route
                && cache.credential_scope == credential_scope
                && !cache.models.is_empty()
        });
    if let Ok(mut memo) = disk_memo().lock() {
        memo.insert(path, (modified_at, loaded.clone()));
    }
    loaded.map(|disk| (modified_at, disk))
}

pub(crate) fn save_disk(
    endpoint: &str,
    route: CatalogRoute,
    credential_scope: &str,
    models: &[RayuCatalogModel],
    default_subagent_model: Option<&str>,
    subagent_tiers: &HashMap<String, String>,
) -> Option<SystemTime> {
    let path = cache_path(endpoint, route, credential_scope);
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let cache = DiskCatalog {
        cached_at: now_secs(),
        source_endpoint: endpoint.trim_end_matches('/').to_string(),
        route,
        credential_scope: credential_scope.to_string(),
        models: models.to_vec(),
        default_subagent_model: default_subagent_model.map(str::to_string),
        subagent_tiers: subagent_tiers.clone(),
    };
    if let Ok(content) = serde_json::to_string(&cache)
        && std::fs::write(&path, content).is_ok()
    {
        // Owner-only even though the cache holds no credentials.
        let _ = rayucode_base::platform::set_permissions_owner_only(&path);
    }
    let modified_at = std::fs::metadata(&path)
        .ok()
        .and_then(|m| m.modified().ok());
    if let Ok(mut memo) = disk_memo().lock() {
        memo.insert(path, (modified_at, Some(cache)));
    }
    modified_at
}

pub(crate) fn remove_disk(endpoint: &str, route: CatalogRoute, credential_scope: &str) {
    let path = cache_path(endpoint, route, credential_scope);
    let _ = std::fs::remove_file(&path);
    if let Ok(mut memo) = disk_memo().lock() {
        memo.remove(&path);
    }
}

/// The in-memory catalog snapshot, tagged with the endpoint/route/credential
/// scope that produced it so a credential or endpoint switch never serves a
/// foreign cache.
#[derive(Debug, Clone)]
pub(crate) struct CachedCatalog {
    pub models: Vec<RayuCatalogModel>,
    pub route: CatalogRoute,
    pub endpoint: String,
    pub credential_scope: String,
    pub fetched_at: u64,
    /// Marked stale by an auth change notification while still signed in:
    /// `best_known_for` continues serving the last-good models (e.g. if the
    /// next refresh hits HTTP 429), while `prefetch_for` fetches live.
    pub stale: bool,
    /// Filesystem modification time of the disk cache snapshot that populated
    /// this memory entry (when backed by disk). Allows long-lived client
    /// processes to detect cross-process daemon refreshes with a single `stat()`.
    pub disk_modified_at: Option<SystemTime>,
    /// Admin-configured `defaultSubagentModel` validated against this catalog
    /// (enabled, tool-capable, usable). `None` when unset, restricted, or on
    /// legacy endpoints.
    pub default_subagent_model: Option<String>,
    /// Legacy gateway `subagentTiers` (`fast`/`balanced`/`capable`) resolved
    /// against this catalog. Used only for legacy Claude bridge compatibility;
    /// Rayu worker routing ignores this field.
    pub subagent_tiers: HashMap<String, String>,
}

impl CachedCatalog {
    fn is_fresh(&self) -> bool {
        !self.stale && now_secs().saturating_sub(self.fetched_at) < CATALOG_TTL_SECS
    }

    fn matches(&self, route: CatalogRoute, endpoint: &str, credential_scope: &str) -> bool {
        self.route == route
            && self.endpoint == endpoint.trim_end_matches('/')
            && self.credential_scope == credential_scope
    }
}

/// Maximum distinct `(route, endpoint, credential_scope)` entries held in memory
/// concurrently across products/accounts on a shared daemon (`SEC-6`).
const MAX_MEMORY_ENTRIES: usize = 16;

fn memory_key(route: CatalogRoute, endpoint: &str, credential_scope: &str) -> String {
    format!(
        "{}|{}|{}",
        route_tag(route),
        endpoint.trim_end_matches('/'),
        credential_scope
    )
}

/// Which catalog route applies right now for `product`, the endpoint it fetches
/// from, and the non-reversible credential scope for cache isolation.
/// JWT wins over the API key, exactly like the chat credential.
pub(crate) fn current_route_for(product: Product) -> Option<(CatalogRoute, String, String)> {
    if rayucode_base::rayu::has_usable_session_for(product) {
        let user_id = rayucode_base::rayu::read_session_for(product)
            .map(|session| session.user.id)
            .unwrap_or(0);
        return Some((
            CatalogRoute::Jwt,
            rayucode_base::rayu::api_base(),
            format!("user:{user_id}"),
        ));
    }
    if let Some(key) = rayucode_base::rayu::configured_api_key() {
        let key_hash = rayucode_provider_core::stable_hash_str(&key);
        return Some((
            CatalogRoute::ApiKey,
            rayucode_base::rayu::gateway_base(),
            format!("key:{key_hash:016x}"),
        ));
    }
    None
}

/// Memory → disk → API catalog cache with TTL, endpoint+credential scoping,
/// forced refresh, and last-good preservation on failure.
///
/// Stores a bounded map keyed by `route|endpoint|credential_scope` so concurrent
/// Desktop (User A), VS Code (User B), and CLI instances sharing `Arc<CatalogCache>`
/// never thrash or leak catalogs across accounts (`SEC-6`).
#[derive(Default)]
pub(crate) struct CatalogCache {
    memory: Mutex<HashMap<String, CachedCatalog>>,
    /// Serializes live fetches so concurrent prefetches don't storm the API.
    fetch_gate: tokio::sync::Mutex<()>,
    /// Monotonic completion instant of the most recent successful live fetch
    /// per `(route, endpoint, credential_scope)` key, used to coalesce
    /// concurrent queued `force_refresh_for` callers into one live request.
    last_fetch_completed: Mutex<HashMap<String, std::time::Instant>>,
}

/// The process-wide catalog cache.
///
/// Every `RayuProvider::new()` used to own its own cache, so a Desktop, VS Code,
/// CLI, and side-question runtime in one daemon each fetched the same catalog.
/// Sharing one `Arc` makes the TTL actually global: a fresh prefetch by any
/// consumer satisfies every other consumer. Entries stay keyed by
/// route|endpoint|credential, so sharing never leaks a catalog across accounts.
pub(crate) fn shared() -> std::sync::Arc<CatalogCache> {
    static SHARED: std::sync::OnceLock<std::sync::Arc<CatalogCache>> = std::sync::OnceLock::new();
    SHARED
        .get_or_init(|| std::sync::Arc::new(CatalogCache::default()))
        .clone()
}

impl CatalogCache {
    fn store_memory(&self, catalog: CachedCatalog) {
        let key = memory_key(catalog.route, &catalog.endpoint, &catalog.credential_scope);
        let mut guard = self
            .memory
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !guard.contains_key(&key)
            && guard.len() >= MAX_MEMORY_ENTRIES
            && let Some(oldest_key) = guard
                .iter()
                .min_by_key(|(_, entry)| entry.fetched_at)
                .map(|(k, _)| k.clone())
        {
            guard.remove(&oldest_key);
        }
        guard.insert(key, catalog);
    }

    fn memory_entry(
        &self,
        route: CatalogRoute,
        endpoint: &str,
        credential_scope: &str,
    ) -> Option<CachedCatalog> {
        let key = memory_key(route, endpoint, credential_scope);
        self.memory
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(&key)
            .cloned()
    }

    /// Mark `product`'s catalog stale on an auth-change notification without
    /// deleting last-good memory/disk entries while `product` remains signed
    /// in. When `product` has signed out (`current_route_for` is `None`),
    /// evicts entries not belonging to any other active product.
    pub(crate) fn mark_stale_for(&self, product: Product) {
        if let Some((route, endpoint, scope)) = current_route_for(product) {
            let key = memory_key(route, &endpoint, &scope);
            if let Some(entry) = self
                .memory
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .get_mut(&key)
            {
                entry.stale = true;
            }
        } else {
            self.clear_cache_for(product);
        }
    }

    pub(crate) fn clear_cache_for(&self, product: Product) {
        if let Some((route, endpoint, scope)) = current_route_for(product) {
            let key = memory_key(route, &endpoint, &scope);
            self.memory
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .remove(&key);
            remove_disk(&endpoint, route, &scope);
        } else {
            // If the product just signed out, we no longer know which user id
            // was previously active; evict entries not matching any currently
            // active product route so stale signed-out entries cannot linger
            // while keeping other active products warm.
            let active_keys: HashSet<String> = Product::ALL
                .into_iter()
                .filter_map(current_route_for)
                .map(|(route, endpoint, scope)| memory_key(route, &endpoint, &scope))
                .collect();
            self.memory
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .retain(|k, _| active_keys.contains(k));
        }
    }

    /// Synchronous best-known catalog for `product`: matching memory
    /// (reloaded whenever another process writes a newer disk snapshot for the
    /// same endpoint+credential) → disk → empty list (never hardcoded fake
    /// models). Never performs a network fetch.
    pub(crate) fn best_known_for(&self, product: Product) -> CachedCatalog {
        if let Some((route, endpoint, scope)) = current_route_for(product) {
            let disk = load_disk_with_mtime(&endpoint, route, &scope);
            if let Some(memory) = self.memory_entry(route, &endpoint, &scope)
                && memory.matches(route, &endpoint, &scope)
            {
                if let Some((disk_mtime, disk_catalog)) = disk
                    && (disk_catalog.cached_at > memory.fetched_at
                        || (disk_catalog.cached_at >= memory.fetched_at
                            && disk_mtime.is_some()
                            && disk_mtime != memory.disk_modified_at))
                {
                    let cached = disk_catalog.into_cached(disk_mtime);
                    self.store_memory(cached.clone());
                    return cached;
                }
                return memory;
            }
            if let Some((disk_mtime, disk_catalog)) = disk {
                let cached = disk_catalog.into_cached(disk_mtime);
                self.store_memory(cached.clone());
                return cached;
            }
            return CachedCatalog {
                models: fallback_models(),
                route,
                endpoint: endpoint.trim_end_matches('/').to_string(),
                credential_scope: scope,
                fetched_at: 0,
                stale: false,
                disk_modified_at: None,
                default_subagent_model: None,
                subagent_tiers: HashMap::new(),
            };
        }
        CachedCatalog {
            models: fallback_models(),
            route: CatalogRoute::ApiKey,
            endpoint: String::new(),
            credential_scope: String::new(),
            fetched_at: 0,
            stale: false,
            disk_modified_at: None,
            default_subagent_model: None,
            subagent_tiers: HashMap::new(),
        }
    }

    /// Synchronous status of the admin-configured default subagent model for
    /// `product`'s active endpoint and credential scope. Never fetches.
    pub(crate) fn default_subagent_model_for(
        &self,
        product: Product,
    ) -> rayucode_provider_core::HostedDefaultSubagentModel {
        if current_route_for(product).is_none() {
            return rayucode_provider_core::HostedDefaultSubagentModel::NotApplicable;
        }
        let known = self.best_known_for(product);
        if known.fetched_at == 0 {
            return rayucode_provider_core::HostedDefaultSubagentModel::CatalogCold;
        }
        match parse_default_subagent_model(known.default_subagent_model.as_deref(), &known.models) {
            Some(code) => rayucode_provider_core::HostedDefaultSubagentModel::Configured(code),
            None => rayucode_provider_core::HostedDefaultSubagentModel::Unset,
        }
    }

    /// Cached prefetch for `product`: fresh memory → fresh disk → live fetch.
    /// Without credentials there is nothing to fetch.
    pub(crate) async fn prefetch_for(&self, product: Product) -> Result<()> {
        let Some((route, endpoint, scope)) = current_route_for(product) else {
            let _ = self.best_known_for(product);
            return Ok(());
        };
        let memory_entry = self.memory_entry(route, &endpoint, &scope);
        if memory_entry
            .as_ref()
            .is_some_and(|cache| cache.matches(route, &endpoint, &scope) && cache.is_fresh())
        {
            return Ok(());
        }
        let memory_marked_stale = memory_entry.as_ref().is_some_and(|cache| cache.stale);
        if !memory_marked_stale
            && let Some((disk_mtime, disk)) = load_disk_with_mtime(&endpoint, route, &scope)
            && now_secs().saturating_sub(disk.cached_at) < CATALOG_TTL_SECS
        {
            self.store_memory(disk.into_cached(disk_mtime));
            return Ok(());
        }
        self.fetch_and_store(product, route, &endpoint, &scope)
            .await
    }

    /// Explicit refresh for `product`: fetches live, bypassing fresh memory
    /// and disk caches, while coalescing concurrent queued callers behind the
    /// fetch gate into a single live request. On failure the last good catalog
    /// is preserved and the error is surfaced to the caller.
    pub(crate) async fn force_refresh_for(&self, product: Product) -> Result<()> {
        let (route, endpoint, scope) = current_route_for(product)
            .context("No Rayu credentials: sign in with /login or set RAYU_API_KEY")?;
        self.fetch_and_store(product, route, &endpoint, &scope)
            .await
    }

    async fn fetch_and_store(
        &self,
        product: Product,
        route: CatalogRoute,
        endpoint: &str,
        credential_scope: &str,
    ) -> Result<()> {
        let requested_at = std::time::Instant::now();
        let key = memory_key(route, endpoint, credential_scope);
        let _gate = self.fetch_gate.lock().await;
        if self
            .last_fetch_completed
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(&key)
            .is_some_and(|completed| *completed >= requested_at)
        {
            return Ok(());
        }
        let fetched = tokio::time::timeout(
            Duration::from_secs(25),
            fetch_live(product, route, endpoint),
        )
        .await
        .map_err(|_| anyhow::anyhow!("Rayu model catalog refresh timed out after 25s"))
        .and_then(|res| res);
        match fetched {
            Ok((models, default_subagent_model, subagent_tiers)) => {
                let disk_modified_at = save_disk(
                    endpoint,
                    route,
                    credential_scope,
                    &models,
                    default_subagent_model.as_deref(),
                    &subagent_tiers,
                );
                self.store_memory(CachedCatalog {
                    models,
                    route,
                    endpoint: endpoint.trim_end_matches('/').to_string(),
                    credential_scope: credential_scope.to_string(),
                    fetched_at: now_secs(),
                    stale: false,
                    disk_modified_at,
                    default_subagent_model,
                    subagent_tiers,
                });
                self.last_fetch_completed
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .insert(key, std::time::Instant::now());
                Ok(())
            }
            Err(error) => {
                // Last-good on network/auth/malformed failure: keep whatever
                // memory/disk already provides for display.
                let _ = self.best_known_for(product);
                Err(error)
            }
        }
    }
}

/// Synchronous lookup of the admin-configured default subagent model from the
/// shared Rayu catalog cache for `product`, without performing network I/O.
pub fn default_subagent_model_for(
    product: Product,
) -> rayucode_provider_core::HostedDefaultSubagentModel {
    shared().default_subagent_model_for(product)
}

/// Anthropic family tiers exposed by the Claude bridge's `/v1/models`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BridgeTiers {
    pub opus: Option<String>,
    pub sonnet: Option<String>,
    pub haiku: Option<String>,
}

/// The Rayu catalog as the Claude bridge presents it.
#[derive(Debug, Clone, Default)]
pub struct BridgeCatalog {
    pub models: Vec<RayuCatalogModel>,
    pub default_model: Option<String>,
    /// Admin-configured default subagent model eligible for this caller, if set.
    pub default_subagent_model: Option<String>,
    pub tiers: BridgeTiers,
}

/// Resolve the gateway's `subagentTiers` onto Claude's three Anthropic families.
///
/// The gateway names its tiers by capability/cost (`capable`, `balanced`,
/// `fast`), which maps one-to-one onto Opus/Sonnet/Haiku — the same three-way
/// split Claude clients understand, from strongest to cheapest.
///
/// During the mixed-version compatibility rollout, newer gateways/backends
/// publish `defaultSubagentModel` and mirror that single worker model into all
/// three legacy `subagentTiers` keys for old consumers. Do not map all three
/// main Claude family aliases onto the worker default in that case; leave
/// family tiers unset so Claude clients preserve their main model selection.
fn bridge_tiers(
    raw: &HashMap<String, String>,
    default_subagent_model: Option<&str>,
) -> BridgeTiers {
    let tiers = BridgeTiers {
        opus: raw.get("capable").cloned(),
        sonnet: raw.get("balanced").cloned(),
        haiku: raw.get("fast").cloned(),
    };
    if let Some(worker_default) = default_subagent_model {
        let non_empty: Vec<&str> = [
            tiers.opus.as_deref(),
            tiers.sonnet.as_deref(),
            tiers.haiku.as_deref(),
        ]
        .into_iter()
        .flatten()
        .collect();
        if !non_empty.is_empty() && non_empty.iter().all(|id| *id == worker_default) {
            return BridgeTiers::default();
        }
    }
    tiers
}

/// Best-known Rayu catalog for `product`, prefetching only when the shared
/// cache is stale.
///
/// This is the Claude bridge's catalog source: it must never add a network
/// round trip of its own, which is why it goes through the shared TTL cache
/// rather than fetching eagerly. Only "no credentials at all" is an error;
/// an unreachable gateway leaves the last good catalog in place.
pub async fn bridge_catalog(product: Product) -> Result<BridgeCatalog> {
    let cache = shared();
    // A stale cache is refreshed, but a failed refresh must not deny service:
    // the bridge keeps advertising the last good catalog, exactly like the
    // provider's own picker. Only a total absence of credentials is an error.
    if let Err(error) = cache.prefetch_for(product).await {
        rayucode_base::logging::warn(&format!(
            "Claude bridge catalog refresh failed; serving the last good catalog: {error}"
        ));
    }
    let known = cache.best_known_for(product);
    if known.models.is_empty() && current_route_for(product).is_none() {
        bail!("No Rayu credentials: sign in with /login or set RAYU_API_KEY");
    }
    let default_model = default_model_for(known.route, &known.models);
    let default_subagent_model =
        parse_default_subagent_model(known.default_subagent_model.as_deref(), &known.models);
    Ok(BridgeCatalog {
        tiers: bridge_tiers(&known.subagent_tiers, default_subagent_model.as_deref()),
        default_subagent_model,
        models: known.models,
        default_model,
    })
}

async fn fetch_gateway_models_with_bearer(
    product: Product,
    gateway_base: &str,
    bearer: &str,
) -> Result<ParsedGatewayModels> {
    let url = format!("{}/v1/models", gateway_base.trim_end_matches('/'));
    crate::ensure_safe_bearer_endpoint(&url)?;
    let auth_kind = rayucode_base::rayu::RayuAuthKind::from_credential(bearer);
    let client_header = rayucode_base::rayu::client_product_for(product);
    let mut response = crate::catalog_http_client()
        .get(&url)
        .bearer_auth(bearer)
        .header("x-rayu-client", client_header)
        .timeout(CATALOG_TIMEOUT)
        .send()
        .await
        .with_context(|| format!("Failed to send Rayu model catalog request\n  endpoint: {url}"))?;
    if response.status() == reqwest::StatusCode::UNAUTHORIZED
        && auth_kind == rayucode_base::rayu::RayuAuthKind::AccountJwt
        && rayucode_base::rayu::has_usable_session_for(product)
        && let Some(fresh) =
            rayucode_base::rayu::refresh_access_token_for(product, Some(bearer)).await
    {
        response = crate::catalog_http_client()
            .get(&url)
            .bearer_auth(&fresh)
            .header("x-rayu-client", client_header)
            .timeout(CATALOG_TIMEOUT)
            .send()
            .await
            .with_context(|| {
                format!("Failed to send Rayu model catalog request\n  endpoint: {url}")
            })?;
    }
    let status = response.status();
    if !status.is_success() {
        let limit_header = rayucode_base::rayu::extract_rayu_limit_header(response.headers());
        let retry_after_secs = response
            .headers()
            .get(reqwest::header::RETRY_AFTER)
            .and_then(|v| match v.to_str() {
                Ok(s) => match s.trim().parse::<i64>() {
                    Ok(secs) if secs > 0 => Some(secs),
                    _ => None,
                },
                Err(err) => {
                    rayucode_base::logging::debug(&format!(
                        "Rayu catalog Retry-After header non-UTF-8: {err}"
                    ));
                    None
                }
            });
        let body = rayucode_provider_core::http_error_body(response, "Rayu catalog").await;
        rayucode_base::logging::warn(&format!(
            "Rayu model catalog request failed (HTTP {status}, endpoint={url}): {}",
            rayucode_base::util::truncate_str(body.trim(), 400)
        ));
        return Err(rayucode_base::rayu::RayuGatewayError::from_http_response(
            status.as_u16(),
            &body,
            limit_header.as_deref(),
            retry_after_secs,
            rayucode_base::rayu::RayuErrorContext {
                auth: auth_kind,
                model: None,
                request_id: None,
            },
        )
        .into());
    }
    let body = response
        .text()
        .await
        .context("Failed to read Rayu model catalog response body")?;
    parse_gateway_models(&body)
}

async fn fetch_live(
    product: Product,
    route: CatalogRoute,
    endpoint: &str,
) -> Result<(
    Vec<RayuCatalogModel>,
    Option<String>,
    HashMap<String, String>,
)> {
    let (models, default_subagent_raw, tiers_raw) = match route {
        CatalogRoute::Jwt => match rayucode_base::rayu::fetch_entitlements_for(product).await {
            Ok(entitlements) => {
                let models = catalog_from_entitlements(&entitlements);
                (
                    models,
                    entitlements.default_subagent_model.clone(),
                    entitlements.subagent_tiers.clone(),
                )
            }
            Err(entitlements_err) => {
                // Fallback to the gateway's own /v1/models endpoint (which also
                // accepts account JWTs and returns the exact plan/team/PAYG
                // usable catalog) when the backend entitlements endpoint is
                // unavailable and the gateway is distinct.
                let gateway = rayucode_base::rayu::gateway_base();
                let same_origin = gateway.trim_end_matches('/') == endpoint.trim_end_matches('/');
                if !same_origin
                    && let Some(token) = rayucode_base::rayu::access_token_for(product).await
                    && let Ok(parsed) =
                        fetch_gateway_models_with_bearer(product, &gateway, &token).await
                {
                    (
                        parsed.models,
                        parsed.default_subagent_model,
                        parsed.subagent_tiers,
                    )
                } else {
                    return Err(entitlements_err.context("Rayu entitlements request failed"));
                }
            }
        },
        CatalogRoute::ApiKey => {
            let key = rayucode_base::rayu::configured_api_key()
                .context("RAYU_API_KEY is not configured")?;
            let parsed = fetch_gateway_models_with_bearer(product, endpoint, &key).await?;
            (
                parsed.models,
                parsed.default_subagent_model,
                parsed.subagent_tiers,
            )
        }
    };
    let default_subagent_model =
        parse_default_subagent_model(default_subagent_raw.as_deref(), &models);
    let ids: Vec<String> = models.iter().map(|model| model.id.clone()).collect();
    let tiers = parse_subagent_tiers(tiers_raw.as_ref(), &ids);
    Ok((models, default_subagent_model, tiers))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn entry(code: &str) -> rayucode_base::rayu::RayuModelEntry {
        rayucode_base::rayu::RayuModelEntry {
            code: code.to_string(),
            label: None,
            description: None,
            context_window: None,
            max_input_tokens: None,
            max_output_tokens: None,
            supports_reasoning: None,
            supports_image: None,
            supports_tools: None,
            credit_multiplier: None,
            access_mode: None,
            access_status: None,
            requires_policy: None,
            policy_version: None,
            policy_title: None,
            request_url: None,
        }
    }

    #[test]
    fn sanitizes_untrusted_model_ids() {
        assert_eq!(
            sanitize_model_id(" deepseek-v3 "),
            Some("deepseek-v3".into())
        );
        assert_eq!(
            sanitize_model_id("vendor/model:tag@pin+ext"),
            Some("vendor/model:tag@pin+ext".into())
        );
        assert_eq!(sanitize_model_id(""), None);
        assert_eq!(sanitize_model_id("   "), None);
        assert_eq!(sanitize_model_id("evil\u{0}id"), None);
        assert_eq!(sanitize_model_id("evil\nid"), None);
        assert_eq!(sanitize_model_id("bad id with spaces"), None);
        assert_eq!(sanitize_model_id(&"x".repeat(513)), None);
    }

    #[test]
    fn entitlements_separate_usable_from_visible() {
        let mut allowed = entry("rayu-usable");
        allowed.label = Some("Usable Model".into());
        allowed.context_window = Some(200_000);
        allowed.max_input_tokens = Some(180_000);
        allowed.max_output_tokens = Some(64_000);
        allowed.supports_image = Some(true);
        let mut preview = entry("rayu-preview");
        preview.label = Some("rayu-preview".into()); // label == id is dropped
        preview.context_window = Some(0); // bogus window is dropped
        let entitlements = rayucode_base::rayu::RayuEntitlements {
            allowed_models: vec![allowed.clone()],
            hosted_models: Some(vec![allowed, preview]),
            default_subagent_model: Some("rayu-usable".into()),
            subagent_tiers: Some(
                json!({"fast": "rayu-preview", "balanced": "rayu-usable", "capable": "not-in-catalog"}),
            ),
        };
        let models = catalog_from_entitlements(&entitlements);
        assert_eq!(models.len(), 2);
        assert!(models[0].usable);
        assert_eq!(models[0].label.as_deref(), Some("Usable Model"));
        assert_eq!(models[0].context_window, Some(200_000));
        assert_eq!(models[0].max_input_tokens, Some(180_000));
        assert_eq!(models[0].max_output_tokens, Some(64_000));
        assert_eq!(models[0].supports_image, Some(true));
        assert!(!models[1].usable);
        assert_eq!(models[1].label, None);
        assert_eq!(models[1].context_window, None);
        assert_eq!(
            hosted_default_model(&models).as_deref(),
            Some("rayu-usable")
        );

        let ids: Vec<String> = models.iter().map(|m| m.id.clone()).collect();
        let tiers = parse_subagent_tiers(entitlements.subagent_tiers.as_ref(), &ids);
        assert_eq!(tiers.get("fast").map(String::as_str), Some("rayu-preview"));
        assert_eq!(
            tiers.get("balanced").map(String::as_str),
            Some("rayu-usable")
        );
        assert!(!tiers.contains_key("capable"));
    }

    #[test]
    fn entitlements_without_hosted_models_fall_back_to_allowed() {
        let entitlements = rayucode_base::rayu::RayuEntitlements {
            allowed_models: vec![entry("rayu-only-allowed")],
            hosted_models: None,
            default_subagent_model: None,
            subagent_tiers: None,
        };
        let models = catalog_from_entitlements(&entitlements);
        assert_eq!(models.len(), 1);
        assert!(models[0].usable);
        assert_eq!(
            hosted_default_model(&models).as_deref(),
            Some("rayu-only-allowed")
        );
    }

    #[test]
    fn hosted_default_prefers_usable_then_first_visible() {
        let row = |id: &str, usable: bool| RayuCatalogModel {
            id: id.to_string(),
            label: None,
            description: None,
            context_window: None,
            max_input_tokens: None,
            max_output_tokens: None,
            credit_multiplier: None,
            supports_reasoning: None,
            supports_image: None,
            supports_tools: None,
            access_mode: None,
            access_status: None,
            requires_policy: None,
            policy_version: None,
            policy_title: None,
            request_url: None,
            usable,
        };
        let preview = row("rayu-preview", false);
        let usable = row("rayu-usable", true);
        // Visible order puts the preview first; the default must still be usable.
        let models = vec![preview.clone(), usable];
        assert_eq!(
            hosted_default_model(&models).as_deref(),
            Some("rayu-usable")
        );
        let visible_only = vec![preview];
        assert_eq!(
            hosted_default_model(&visible_only).as_deref(),
            Some("rayu-preview")
        );
    }

    #[test]
    fn parses_real_gateway_models_schema() {
        let body = r#"{
            "object": "list",
            "data": [
                {"id": "rayu-future-model-9", "object": "model", "owned_by": "rayu",
                 "label": "Future Model 9", "description": "Released after this binary",
                 "contextWindow": 400000, "maxInputTokens": 272000, "maxOutputTokens": 128000, "supportsReasoning": true,
                 "supportsImage": false, "supportsTools": true},
                {"id": "rayu-flash-mini", "object": "model", "owned_by": "rayu",
                 "contextWindow": 131072},
                {"id": "rayu-future-model-9", "object": "model", "owned_by": "rayu"},
                {"id": "bad\u0000id"},
                {"object": "model"}
            ],
            "defaultSubagentModel": "rayu-flash-mini",
            "subagentTiers": {"fast": "rayu-flash-mini", "balanced": "rayu-future-model-9", "capable": "rayu-future-model-9"}
        }"#;
        let parsed = parse_gateway_models(body).unwrap();
        let models = parsed.models;
        assert_eq!(
            parse_default_subagent_model(parsed.default_subagent_model.as_deref(), &models)
                .as_deref(),
            Some("rayu-flash-mini")
        );
        assert_eq!(models.len(), 2);
        assert_eq!(models[0].id, "rayu-future-model-9");
        assert_eq!(models[0].label.as_deref(), Some("Future Model 9"));
        assert_eq!(models[0].context_window, Some(400_000));
        assert_eq!(models[0].max_input_tokens, Some(272_000));
        assert_eq!(models[0].max_output_tokens, Some(128_000));
        assert_eq!(models[0].supports_reasoning, Some(true));
        assert_eq!(models[0].supports_image, Some(false));
        assert_eq!(models[0].supports_tools, Some(true));
        assert!(models.iter().all(|model| model.usable));
        // API-key default skips the cheap tier; small-fast picks it.
        assert_eq!(
            api_key_default_model(&models).as_deref(),
            Some("rayu-future-model-9")
        );
        assert_eq!(
            small_fast_model_for(CatalogRoute::ApiKey, &models).as_deref(),
            Some("rayu-flash-mini")
        );
        let ids: Vec<String> = models.iter().map(|m| m.id.clone()).collect();
        let tiers = parse_subagent_tiers(parsed.subagent_tiers.as_ref(), &ids);
        assert_eq!(tiers.len(), 3);
    }

    #[test]
    fn malformed_gateway_bodies_are_errors_not_empty_catalogs() {
        assert!(parse_gateway_models("not json").is_err());
        assert!(parse_gateway_models(r#"{"object":"list"}"#).is_err());
        assert!(parse_gateway_models(r#"{"data":{"id":"x"}}"#).is_err());
        assert!(parse_gateway_models("[]").is_err());
        assert!(
            parse_gateway_models(r#"{"object":"list","data":[],"defaultSubagentModel":123}"#)
                .is_err()
        );
        // A valid but empty list is a legitimate (if unusual) response.
        let parsed = parse_gateway_models(r#"{"object":"list","data":[]}"#).unwrap();
        assert!(parsed.models.is_empty());
        assert_eq!(parsed.default_subagent_model, None);
    }

    #[test]
    fn default_subagent_model_requires_usable_tool_capable_catalog_member() {
        let mut usable = RayuCatalogModel {
            id: "rayu-future-worker-99".into(),
            label: None,
            description: None,
            context_window: None,
            max_input_tokens: None,
            max_output_tokens: None,
            credit_multiplier: None,
            supports_reasoning: None,
            supports_image: None,
            supports_tools: Some(true),
            access_mode: None,
            access_status: None,
            requires_policy: None,
            policy_version: None,
            policy_title: None,
            request_url: None,
            usable: true,
        };
        let mut no_tools = usable.clone();
        no_tools.id = "rayu-no-tools".into();
        no_tools.supports_tools = Some(false);
        let mut locked = usable.clone();
        locked.id = "rayu-locked".into();
        locked.usable = false;
        usable.supports_tools = None; // omitted supportsTools still allowed
        let models = vec![usable, no_tools, locked];

        assert_eq!(
            parse_default_subagent_model(Some("rayu-future-worker-99"), &models).as_deref(),
            Some("rayu-future-worker-99")
        );
        assert_eq!(
            parse_default_subagent_model(Some("rayu-no-tools"), &models),
            None
        );
        assert_eq!(
            parse_default_subagent_model(Some("rayu-locked"), &models),
            None
        );
        assert_eq!(
            parse_default_subagent_model(Some("unknown-model"), &models),
            None
        );
        assert_eq!(
            parse_default_subagent_model(Some("bad\u{0}id"), &models),
            None
        );
    }

    #[test]
    fn api_key_defaults_follow_the_cheap_tier_pattern() {
        let models: Vec<RayuCatalogModel> = ["glm-4.5-air", "kimi-k2", "deepseek-v3"]
            .iter()
            .map(|id| RayuCatalogModel {
                id: (*id).to_string(),
                label: None,
                description: None,
                context_window: None,
                max_input_tokens: None,
                max_output_tokens: None,
                credit_multiplier: None,
                supports_reasoning: None,
                supports_image: None,
                supports_tools: None,
                access_mode: None,
                access_status: None,
                requires_policy: None,
                policy_version: None,
                policy_title: None,
                request_url: None,
                usable: true,
            })
            .collect();
        assert_eq!(api_key_default_model(&models).as_deref(), Some("kimi-k2"));
        assert_eq!(
            small_fast_model_for(CatalogRoute::ApiKey, &models).as_deref(),
            Some("glm-4.5-air")
        );
        let all_cheap: Vec<RayuCatalogModel> = models
            .iter()
            .filter(|m| is_small_fast(&m.id))
            .cloned()
            .collect();
        assert_eq!(
            api_key_default_model(&all_cheap).as_deref(),
            Some("glm-4.5-air")
        );
        assert_eq!(
            small_fast_model_for(CatalogRoute::ApiKey, &all_cheap).as_deref(),
            Some("glm-4.5-air")
        );
        assert_eq!(api_key_default_model(&[]), None);
    }

    #[test]
    fn no_hardcoded_fallback_models_are_fabricated() {
        assert!(fallback_models().is_empty());
    }

    #[test]
    fn gateway_models_mark_access_restricted_models_unusable() {
        let body = r#"{
            "object": "list",
            "data": [
                {"id": "rayu-restricted", "accessStatus": "request_required", "requestUrl": "https://rayu.ai/dashboard/models/request/rayu-restricted"},
                {"id": "rayu-policy-gated", "accessStatus": "policy_acceptance_required"},
                {"id": "rayu-open", "accessStatus": "approved"}
            ]
        }"#;
        let parsed = parse_gateway_models(body).unwrap();
        let models = parsed.models;
        assert_eq!(models.len(), 3);
        assert!(!models[0].usable);
        assert!(!models[1].usable);
        assert!(models[2].usable);
    }
}
