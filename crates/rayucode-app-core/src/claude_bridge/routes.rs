//! Route table for the Claude bridge.

use std::collections::{BTreeMap, HashSet};
use std::io::Write;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result};
use bytes::Bytes;
use hyper::{Method, Request, Response, StatusCode};
use rayucode_core::product::Product;
use rayucode_provider_rayu_runtime::{BridgeCatalog, RayuCatalogModel};
use serde::{Deserialize, Serialize};

use super::forward;
use super::{Body, Bridge, Mode, anthropic_error, empty_body, full_body, json_response};

/// Anthropic requires a `created_at` for every model row.
const CREATED_AT: &str = "1970-01-01T00:00:00Z";

/// Slot reserved for the account default (and Auto mode's built-in probe).
const DEFAULT_SLOT_ID: &str = "claude-sonnet-5";

/// Sticky slot-assignment file stored alongside `claude-bridge.token`.
const DESKTOP_ROUTES_FILE: &str = "claude-desktop-routes.json";
const DESKTOP_ROUTES_VERSION: u32 = 1;

pub(super) async fn handle(
    bridge: Arc<Bridge>,
    request: Request<hyper::body::Incoming>,
) -> Response<Body> {
    if let Some(response) = reject_foreign_host(&bridge, &request) {
        return response;
    }
    // Claude Desktop / Claude Code use native HTTP clients: any Origin means a
    // browser, and a browser must never borrow the bridge token.
    if request.headers().contains_key(hyper::header::ORIGIN) {
        return plain(StatusCode::FORBIDDEN, "forbidden");
    }

    let path = request.uri().path().to_string();
    let method = request.method().clone();

    // Unauthenticated probes. A launcher uses `health` to tell our listener
    // apart from a stranger on the same port; Claude Code uses HEAD /api/hello
    // as a cheap connectivity test before it starts a session.
    if path == crate::claude_bridge::HEALTH_PATH {
        return if method == Method::GET {
            Response::builder()
                .status(StatusCode::NO_CONTENT)
                .header(crate::claude_bridge::HEALTH_HEADER, "1")
                .header(
                    crate::claude_bridge::HEALTH_PRODUCT_HEADER,
                    Product::current().as_str(),
                )
                .body(empty_body())
                .unwrap_or_else(|_| Response::new(empty_body()))
        } else {
            Response::builder()
                .status(StatusCode::METHOD_NOT_ALLOWED)
                .header(hyper::header::ALLOW, "GET")
                .body(full_body(Bytes::from_static(b"method not allowed\n")))
                .unwrap_or_else(|_| Response::new(empty_body()))
        };
    }
    if path == "/api/hello" && method == Method::HEAD {
        return Response::builder()
            .status(StatusCode::OK)
            .body(empty_body())
            .unwrap_or_else(|_| Response::new(empty_body()));
    }

    if !authorized(&bridge, &request) {
        return anthropic_error(
            StatusCode::UNAUTHORIZED,
            "authentication_error",
            "invalid x-api-key",
        );
    }

    match (method, path.as_str()) {
        (Method::GET, "/v1/models") => serve_models(&bridge).await,
        (Method::POST, "/v1/messages") => forward::forward(&bridge, request, "/v1/messages").await,
        (Method::POST, "/v1/messages/count_tokens") => {
            forward::forward(&bridge, request, "/v1/messages/count_tokens").await
        }
        _ => plain(StatusCode::NOT_FOUND, "not found"),
    }
}

fn plain(status: StatusCode, message: &'static str) -> Response<Body> {
    let mut body = String::from(message);
    body.push('\n');
    Response::builder()
        .status(status)
        .body(full_body(Bytes::from(body)))
        .unwrap_or_else(|_| Response::new(empty_body()))
}

/// Reject a request whose `Host` is not this listener on loopback.
///
/// DNS rebinding is the attack this closes: a page on `evil.example` can be
/// rebound to 127.0.0.1, but its requests still carry `Host: evil.example`.
fn reject_foreign_host(
    bridge: &Bridge,
    request: &Request<hyper::body::Incoming>,
) -> Option<Response<Body>> {
    // A missing Host is not a localhost request: only hyper's own tests omit it,
    // and every real Claude/HTTP client sends one.
    let host = request
        .headers()
        .get(hyper::header::HOST)
        .and_then(|value| value.to_str().ok());
    match host {
        Some(host) if host_matches_listener(host, bridge.port()) => None,
        _ => Some(plain(StatusCode::FORBIDDEN, "forbidden")),
    }
}

/// Whether `host:port` names one of the loopback hostnames on `port`.
fn host_matches_listener(host: &str, port: u16) -> bool {
    let Some((host, host_port)) = split_host_port(host) else {
        return false;
    };
    if host_port != port {
        return false;
    }
    let host = host.trim_start_matches('[').trim_end_matches(']');
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

fn split_host_port(authority: &str) -> Option<(&str, u16)> {
    // IPv6 literals are bracketed: `[::1]:7644`.
    if let Some(rest) = authority.strip_prefix('[') {
        let (host, tail) = rest.split_once(']')?;
        let port = tail.strip_prefix(':')?.parse::<u16>().ok()?;
        return Some((host, port));
    }
    let (host, port) = authority.rsplit_once(':')?;
    Some((host, port.parse::<u16>().ok()?))
}

/// Constant-time comparison of a candidate against the bridge token.
fn token_matches(expected: &str, candidate: &str) -> bool {
    let expected = expected.as_bytes();
    let candidate = candidate.as_bytes();
    // Length differences leak through timing regardless; fold them into the
    // result instead of returning early.
    let mut diff = expected.len() ^ candidate.len();
    for (index, byte) in expected.iter().enumerate() {
        let other = candidate.get(index).copied().unwrap_or(0);
        diff |= usize::from(byte ^ other);
    }
    diff == 0
}

fn bearer_token(headers: &hyper::HeaderMap) -> Option<&str> {
    headers
        .get(hyper::header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| {
            let (scheme, rest) = value.split_once(' ')?;
            scheme.eq_ignore_ascii_case("bearer").then_some(rest)
        })
        .map(str::trim)
        .filter(|token| !token.is_empty())
}

fn authorized(bridge: &Bridge, request: &Request<hyper::body::Incoming>) -> bool {
    let headers = request.headers();
    let candidate = bearer_token(headers).or_else(|| {
        headers
            .get("x-api-key")
            .and_then(|value| value.to_str().ok())
            .map(str::trim)
            .filter(|token| !token.is_empty())
    });
    candidate.is_some_and(|candidate| token_matches(bridge.token(), candidate))
}

async fn serve_models(bridge: &Bridge) -> Response<Body> {
    let catalog = match rayucode_provider_rayu_runtime::bridge_catalog(Product::current()).await {
        Ok(catalog) => catalog,
        Err(error) => {
            let message = error.to_string();
            return anthropic_error(
                StatusCode::UNAUTHORIZED,
                "authentication_error",
                format!(
                    "Rayu catalog unavailable: {}",
                    message.lines().next().unwrap_or_default()
                ),
            );
        }
    };

    let rows = match bridge.mode() {
        Mode::Code => code_rows(&catalog),
        Mode::Desktop => desktop_rows(bridge, &catalog),
    };

    let id_of = |index: Option<usize>| {
        index
            .and_then(|index| rows.get(index))
            .and_then(|row| row.get("id"))
            .and_then(|id| id.as_str())
            .unwrap_or_default()
            .to_string()
    };
    let first_id = id_of((!rows.is_empty()).then_some(0));
    let last_id = id_of(rows.len().checked_sub(1));

    json_response(
        StatusCode::OK,
        serde_json::json!({
            "data": rows,
            "has_more": false,
            "first_id": first_id,
            "last_id": last_id,
            "rayu_default_model": catalog.default_model,
            "rayu_default_subagent_model": catalog.default_subagent_model,
            "rayu_tiers": {
                "opus": catalog.tiers.opus,
                "sonnet": catalog.tiers.sonnet,
                "haiku": catalog.tiers.haiku,
            },
        }),
    )
}

/// One `model` row for a Rayu catalog entry, Code flavour (ids are Rayu ids).
fn code_row(model: &RayuCatalogModel) -> serde_json::Value {
    let mut row = serde_json::json!({
        "id": model.id,
        "type": "model",
        "display_name": model.label.as_deref().unwrap_or(&model.id),
        "created_at": CREATED_AT,
    });
    if let Some(max_input) = model.max_input_tokens.or(model.context_window) {
        row["max_input_tokens"] = serde_json::json!(max_input);
    }
    if let Some(max_output) = model.max_output_tokens {
        row["max_tokens"] = serde_json::json!(max_output);
    }
    row
}

fn code_rows(catalog: &BridgeCatalog) -> Vec<serde_json::Value> {
    catalog
        .models
        .iter()
        .filter(|model| model.usable)
        .map(code_row)
        .collect()
}

/// Desktop's fixed route slots mapped onto usable Rayu models, followed by
/// Claude-named Rayu models under their own ids.
///
/// Claude Desktop validates every model id as an Anthropic model even when
/// `behavesAs` is set, so non-Claude Rayu models sit behind the five fixed
/// route slots (labelled with their real Rayu display names) and are never
/// listed under raw non-Claude ids. `claude-sonnet-5` comes first because
/// Desktop starts on the first entry and Auto mode's built-in check calls it.
fn desktop_rows(bridge: &Bridge, catalog: &BridgeCatalog) -> Vec<serde_json::Value> {
    let mapping = bridge.desktop_route_mapping_sync(catalog);
    let mut rows = Vec::new();
    let mut slot_targets = HashSet::new();

    let ordered_routes = crate::claude_bridge::DESKTOP_ROUTES
        .iter()
        .filter(|route| route.id == DEFAULT_SLOT_ID)
        .chain(
            crate::claude_bridge::DESKTOP_ROUTES
                .iter()
                .filter(|route| route.id != DEFAULT_SLOT_ID),
        );

    for route in ordered_routes {
        let Some(target) = mapping.get(route.id) else {
            continue;
        };
        let Some(model) = catalog
            .models
            .iter()
            .find(|model| model.id == *target && model.usable)
        else {
            continue;
        };
        slot_targets.insert(model.id.as_str());
        let mut row = serde_json::json!({
            "id": route.id,
            "type": "model",
            "display_name": model.label.as_deref().unwrap_or(&model.id),
            "created_at": route.created_at,
            "anthropic_family_tier": route.family,
            "is_family_default": route.family_default,
            "rayu_model": model.id,
        });
        if let Some(max_input) = model.max_input_tokens.or(model.context_window) {
            row["max_input_tokens"] = serde_json::json!(max_input);
        }
        if let Some(max_output) = model.max_output_tokens {
            row["max_tokens"] = serde_json::json!(max_output);
        }
        rows.push(row);
    }
    let mut emitted_passthrough = HashSet::new();
    for model in catalog.models.iter().filter(|model| model.usable) {
        if crate::claude_bridge::desktop_accepts_model_id(&model.id)
            && !slot_targets.contains(model.id.as_str())
            && !mapping.contains_key(&model.id)
            && emitted_passthrough.insert(model.id.as_str())
        {
            rows.push(code_row(model));
        }
    }
    rows
}

// ---------------------------------------------------------------------------
// Route mapping shared by `/v1/models` and the Desktop request rewriter
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PersistedDesktopRoutes {
    version: u32,
    #[serde(default)]
    routes: BTreeMap<String, String>,
}

fn is_desktop_route_id(id: &str) -> bool {
    crate::claude_bridge::DESKTOP_ROUTES
        .iter()
        .any(|route| route.id == id)
}

/// Persistence path for sticky Desktop slot assignments.
///
/// In test builds, only persist when `RAYU_CONFIG_DIR` points inside the temp
/// directory (as the bridge's `test_env` sets it), so unit tests can never read
/// or overwrite a developer's real `~/.rayu/claude-desktop-routes.json`.
pub(super) fn sticky_routes_path() -> Option<PathBuf> {
    let dir = rayucode_base::rayu::config_dir();
    #[cfg(test)]
    {
        let explicit = std::env::var_os("RAYU_CONFIG_DIR")?;
        let explicit_path = PathBuf::from(&explicit);
        if !explicit_path.starts_with(std::env::temp_dir()) || dir != explicit_path {
            return None;
        }
    }
    Some(dir.join(DESKTOP_ROUTES_FILE))
}

pub(super) fn load_sticky_routes(path: &Path) -> BTreeMap<String, String> {
    let raw = match std::fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return BTreeMap::new(),
        Err(error) => {
            crate::logging::warn(&format!(
                "Could not read Claude Desktop slot mapping {}: {error}",
                path.display()
            ));
            return BTreeMap::new();
        }
    };
    let parsed: PersistedDesktopRoutes = match serde_json::from_str(&raw) {
        Ok(parsed) => parsed,
        Err(error) => {
            crate::logging::warn(&format!(
                "Ignoring malformed Claude Desktop slot mapping {}: {error}",
                path.display()
            ));
            return BTreeMap::new();
        }
    };
    if parsed.version != DESKTOP_ROUTES_VERSION {
        crate::logging::warn(&format!(
            "Ignoring unsupported Claude Desktop slot mapping version {} in {}",
            parsed.version,
            path.display()
        ));
        return BTreeMap::new();
    }
    parsed
        .routes
        .into_iter()
        .filter_map(|(slot, target)| {
            let slot = slot.trim();
            let target = target.trim();
            (is_desktop_route_id(slot) && slot != DEFAULT_SLOT_ID && !target.is_empty())
                .then(|| (slot.to_string(), target.to_string()))
        })
        .collect()
}

fn save_sticky_routes(path: &Path, routes: &BTreeMap<String, String>) -> Result<()> {
    let parent = path
        .parent()
        .context("Claude Desktop slot mapping path has no parent directory")?;
    std::fs::create_dir_all(parent).with_context(|| {
        format!(
            "create Claude Desktop slot mapping dir {}",
            parent.display()
        )
    })?;
    let payload = PersistedDesktopRoutes {
        version: DESKTOP_ROUTES_VERSION,
        routes: routes.clone(),
    };
    let mut encoded =
        serde_json::to_string_pretty(&payload).context("serialize Claude Desktop slot mapping")?;
    encoded.push('\n');

    let nonce: u64 = rand::random();
    let temp = parent.join(format!(
        ".{DESKTOP_ROUTES_FILE}.{}.{nonce:016x}.tmp",
        std::process::id()
    ));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let write_result = (|| -> Result<()> {
        let mut file = options
            .open(&temp)
            .with_context(|| format!("create temp slot mapping {}", temp.display()))?;
        file.write_all(encoded.as_bytes())?;
        file.sync_all()?;
        drop(file);
        rayucode_base::platform::set_permissions_owner_only(&temp)?;
        std::fs::rename(&temp, path)
            .with_context(|| format!("install Claude Desktop slot mapping {}", path.display()))?;
        Ok(())
    })();
    if write_result.is_err()
        && let Err(remove_error) = std::fs::remove_file(&temp)
    {
        crate::logging::debug(&format!(
            "Could not clean up temp slot mapping {}: {remove_error}",
            temp.display()
        ));
    }
    write_result
}

impl Bridge {
    /// Route id -> Rayu model id for `catalog`.
    ///
    /// Rules in order:
    /// 1. Explicit `[claude_bridge].desktop_routes` overrides (valid slot keys
    ///    pointing to usable catalog ids).
    /// 2. `claude-sonnet-5` takes `catalog.default_model` when free and usable
    ///    (never loaded from sticky state).
    /// 3. Cached sticky assignments whose target is still a usable, non-Claude
    ///    model not already claimed by an override or the default rule.
    /// 4. Remaining free slots in `DESKTOP_ROUTES` order filled from unused,
    ///    usable non-Claude models in catalog order (up to the 5-slot cap).
    ///    Claude-named models pass through under their own ids and never take a
    ///    slot automatically.
    pub(super) fn desktop_route_mapping_sync(
        &self,
        catalog: &BridgeCatalog,
    ) -> BTreeMap<String, String> {
        let usable: Vec<&RayuCatalogModel> =
            catalog.models.iter().filter(|model| model.usable).collect();
        if usable.is_empty() {
            // A transient cold-start catalog failure returns an empty list;
            // never wipe the persisted sticky slots on an empty catalog.
            return BTreeMap::new();
        }
        let usable_ids: HashSet<&str> = usable.iter().map(|model| model.id.as_str()).collect();

        let mut mapping = BTreeMap::new();
        let mut override_slots = HashSet::new();
        let mut used_targets = HashSet::new();

        for (slot, target) in self.desktop_routes() {
            let slot = slot.trim();
            let target = target.trim();
            if is_desktop_route_id(slot) && usable_ids.contains(target) {
                mapping.insert(slot.to_string(), target.to_string());
                override_slots.insert(slot.to_string());
                used_targets.insert(target.to_string());
            }
        }

        if !mapping.contains_key(DEFAULT_SLOT_ID)
            && let Some(default) = catalog.default_model.as_deref()
            && usable_ids.contains(default)
        {
            mapping.insert(DEFAULT_SLOT_ID.to_string(), default.to_string());
            used_targets.insert(default.to_string());
        }

        let mut sticky = self
            .desktop_slots()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        for route in crate::claude_bridge::DESKTOP_ROUTES.iter() {
            if route.id == DEFAULT_SLOT_ID || mapping.contains_key(route.id) {
                continue;
            }
            let Some(saved_target) = sticky.get(route.id) else {
                continue;
            };
            if usable_ids.contains(saved_target.as_str())
                && !crate::claude_bridge::desktop_accepts_model_id(saved_target)
                && !used_targets.contains(saved_target.as_str())
            {
                mapping.insert(route.id.to_string(), saved_target.clone());
                used_targets.insert(saved_target.clone());
            }
        }

        for route in crate::claude_bridge::DESKTOP_ROUTES.iter() {
            if mapping.contains_key(route.id) {
                continue;
            }
            let Some(candidate) = usable.iter().map(|model| model.id.as_str()).find(|id| {
                !used_targets.contains(*id) && !crate::claude_bridge::desktop_accepts_model_id(id)
            }) else {
                break;
            };
            mapping.insert(route.id.to_string(), candidate.to_string());
            used_targets.insert(candidate.to_string());
        }

        let next_sticky: BTreeMap<String, String> = mapping
            .iter()
            .filter(|(slot, target)| {
                slot.as_str() != DEFAULT_SLOT_ID
                    && !override_slots.contains(slot.as_str())
                    && !crate::claude_bridge::desktop_accepts_model_id(target)
            })
            .map(|(slot, target)| (slot.clone(), target.clone()))
            .collect();
        if *sticky != next_sticky {
            *sticky = next_sticky;
            if let Some(path) = self.desktop_slots_path()
                && let Err(error) = save_sticky_routes(path, &sticky)
            {
                crate::logging::warn(&format!(
                    "Could not persist Claude Desktop slot mapping to {}: {error:#}",
                    path.display()
                ));
            }
        }

        mapping
    }

    /// Route mapping for an inbound request. Desktop only; the catalog is read
    /// through the shared cache, so this does not add a fetch when it is fresh.
    pub(super) async fn desktop_route_mapping(&self) -> Option<BTreeMap<String, String>> {
        if self.mode() != Mode::Desktop {
            return None;
        }
        let catalog = rayucode_provider_rayu_runtime::bridge_catalog(Product::current())
            .await
            .ok()?;
        Some(self.desktop_route_mapping_sync(&catalog))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_validation_requires_loopback_and_the_listener_port() {
        assert!(host_matches_listener("127.0.0.1:7644", 7644));
        assert!(host_matches_listener("localhost:7644", 7644));
        assert!(host_matches_listener("[::1]:7644", 7644));
        assert!(!host_matches_listener("127.0.0.1:7645", 7644));
        assert!(!host_matches_listener("evil.example:7644", 7644));
        assert!(!host_matches_listener("example.com:7644", 7644));
        assert!(!host_matches_listener("127.0.0.1", 7644));
        assert!(!host_matches_listener("", 7644));
    }

    #[test]
    fn token_comparison_is_length_and_content_sensitive() {
        assert!(token_matches("abc123", "abc123"));
        assert!(!token_matches("abc123", "abc124"));
        assert!(!token_matches("abc123", "abc1234"));
        assert!(!token_matches("abc123", ""));
    }

    #[test]
    fn bearer_token_matches_scheme_case_insensitively() {
        for raw in ["Bearer tok-123", "bearer tok-123", "BEARER tok-123"] {
            let mut headers = hyper::HeaderMap::new();
            headers.insert(
                hyper::header::AUTHORIZATION,
                hyper::header::HeaderValue::from_str(raw).unwrap(),
            );
            assert_eq!(bearer_token(&headers), Some("tok-123"), "raw={raw}");
        }
        let mut basic = hyper::HeaderMap::new();
        basic.insert(
            hyper::header::AUTHORIZATION,
            hyper::header::HeaderValue::from_static("Basic dXNlcjpwYXNz"),
        );
        assert_eq!(bearer_token(&basic), None);
    }
}
