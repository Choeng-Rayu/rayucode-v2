//! Route table for the Claude bridge.

use std::net::IpAddr;
use std::sync::Arc;

use bytes::Bytes;
use hyper::{Method, Request, Response, StatusCode};
use rayucode_core::product::Product;
use rayucode_provider_rayu_runtime::{BridgeCatalog, RayuCatalogModel};

use super::forward;
use super::{Body, Bridge, Mode, anthropic_error, empty_body, full_body, json_response};

/// Anthropic requires a `created_at` for every model row.
const CREATED_AT: &str = "1970-01-01T00:00:00Z";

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
            value
                .strip_prefix("Bearer ")
                .or_else(|| value.strip_prefix("bearer "))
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

/// Desktop's fixed route slots mapped onto usable Rayu models, then every usable
/// Rayu model under its own id.
///
/// Claude Desktop's own discovery hides ids it does not recognize as Claude,
/// so the real-id rows only reach the picker through the profile's
/// `inferenceModels` (with `behavesAs`), which `rayu --claude-app` and the
/// daemon's profile sync build from this list. The slots stay first and keep
/// their tiers: tier aliases and Auto mode's `claude-sonnet-5` check need them.
fn desktop_rows(bridge: &Bridge, catalog: &BridgeCatalog) -> Vec<serde_json::Value> {
    let mapping = bridge.desktop_route_mapping_sync(catalog);
    let mut rows = Vec::new();
    for route in crate::claude_bridge::DESKTOP_ROUTES.iter() {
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
        let mut row = serde_json::json!({
            "id": route.id,
            "type": "model",
            "display_name": model.label.as_deref().unwrap_or(&model.id),
            "created_at": route.created_at,
            "anthropic_family_tier": route.family,
            "is_family_default": route.family_default,
            "rayu_model": model.id,
        });
        if let Some(max_output) = model.max_output_tokens {
            row["max_tokens"] = serde_json::json!(max_output);
        }
        rows.push(row);
    }
    for model in catalog.models.iter().filter(|model| model.usable) {
        let is_route_id = crate::claude_bridge::DESKTOP_ROUTES
            .iter()
            .any(|route| route.id == model.id);
        if !is_route_id {
            rows.push(code_row(model));
        }
    }
    rows
}

// ---------------------------------------------------------------------------
// Route mapping shared by `/v1/models` and the Desktop request rewriter
// ---------------------------------------------------------------------------

impl Bridge {
    /// Route id -> Rayu model id for `catalog`.
    ///
    /// Explicit `[claude_bridge].desktop_routes` entries win. Otherwise the
    /// family slots follow the catalog's own picks: Sonnet from the default
    /// model, Opus from the `capable` tier, Haiku from the `fast` tier. A slot
    /// with no matching usable model is simply not advertised, so Desktop never
    /// offers a name that cannot be served.
    pub(super) fn desktop_route_mapping_sync(
        &self,
        catalog: &BridgeCatalog,
    ) -> std::collections::BTreeMap<String, String> {
        let mut mapping = self.desktop_routes().clone();
        let defaults = [
            ("claude-sonnet-5", catalog.default_model.clone()),
            ("claude-opus-5", catalog.tiers.opus.clone()),
            ("claude-haiku-4-5-20251001", catalog.tiers.haiku.clone()),
        ];
        for (route, model) in defaults {
            if let Some(model) = model.filter(|model| !model.is_empty()) {
                mapping.entry(route.to_string()).or_insert(model);
            }
        }
        mapping
    }

    /// Route mapping for an inbound request. Desktop only; the catalog is read
    /// through the shared cache, so this does not add a fetch when it is fresh.
    pub(super) async fn desktop_route_mapping(
        &self,
    ) -> Option<std::collections::BTreeMap<String, String>> {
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
}
