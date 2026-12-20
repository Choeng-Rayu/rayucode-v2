//! Upstream forwarding for the Claude bridge.
//!
//! Claude speaks Anthropic's wire format, and the Rayu gateway already serves it
//! at `/anthropic/*`. The bridge therefore relays bytes rather than translating:
//! the request body reaches the gateway exactly as Claude wrote it (Desktop
//! rewrites only the `model` field), and the gateway's response streams back
//! chunk by chunk so SSE pings and early tokens are never buffered.

use std::time::Duration;

use anyhow::{Context, Result, bail};
use bytes::Bytes;
use futures::StreamExt;
use http_body_util::BodyExt;
use hyper::header::{HeaderMap, HeaderName, HeaderValue};
use hyper::{Request, Response, StatusCode};
use rayucode_core::product::Product;

use super::{Body, Bridge, Mode, anthropic_error, empty_body};

/// Header Claude Code uses to correlate a session; the gateway logs and pins
/// provider keys on `x-rayu-session-id`.
const CLAUDE_SESSION_HEADER: &str = "x-claude-code-session-id";
const RAYU_SESSION_HEADER: &str = "x-rayu-session-id";

/// Request headers that never cross to the gateway.
///
/// * credentials/context: Claude's placeholder key, cookies, browser origin.
/// * hop-by-hop + framing: recomputed by reqwest for the new request.
/// * `accept-encoding`: the bridge relays raw upstream bytes, so it must never
///   invite a compressed body it cannot decode for the client.
const STRIPPED_REQUEST_HEADERS: &[&str] = &[
    "authorization",
    "x-api-key",
    "cookie",
    "proxy-authorization",
    "host",
    "origin",
    "content-length",
    "transfer-encoding",
    "connection",
    "keep-alive",
    "te",
    "trailer",
    "upgrade",
    "accept-encoding",
];

/// Response headers relayed verbatim. Anything else (content-length, transfer
/// encoding, connection, content-encoding, location, ...) is either recomputed
/// by hyper or meaningless once the body is re-framed.
fn should_forward_response_header(name: &str) -> bool {
    matches!(
        name,
        "content-type"
            | "retry-after"
            | "x-should-retry"
            | "request-id"
            | "x-rayu-limit"
            | "anthropic-ratelimit-requests-limit"
            | "anthropic-ratelimit-requests-remaining"
            | "anthropic-ratelimit-tokens-limit"
            | "anthropic-ratelimit-tokens-remaining"
            | "anthropic-ratelimit-input-tokens-limit"
            | "anthropic-ratelimit-input-tokens-remaining"
            | "anthropic-ratelimit-output-tokens-limit"
            | "anthropic-ratelimit-output-tokens-remaining"
    )
}

fn request_id() -> String {
    format!("rv2_{}", uuid::Uuid::new_v4().simple())
}

/// Model named by a request body, if it is a plain string field.
pub(super) fn body_model(body: &[u8]) -> Option<String> {
    let value: serde_json::Value = serde_json::from_slice(body).ok()?;
    value
        .get("model")
        .and_then(|model| model.as_str())
        .map(str::trim)
        .filter(|model| !model.is_empty())
        .map(str::to_string)
}

/// Replace only the `model` field of a JSON body. `system`/`messages` keep
/// their exact shape so `cache_control` breakpoints survive.
fn rewrite_model(body: &[u8], target: &str) -> Result<Vec<u8>> {
    let mut value: serde_json::Value =
        serde_json::from_slice(body).context("decode Claude request body")?;
    let object = value
        .as_object_mut()
        .context("Claude request body must be a JSON object")?;
    object.insert(
        "model".to_string(),
        serde_json::Value::String(target.to_string()),
    );
    serde_json::to_vec(&value).context("encode Claude request body")
}

/// The model actually sent upstream. `None` leaves the body byte-for-byte
/// untouched.
fn code_wire_model(requested: Option<&str>) -> Option<String> {
    requested?
        .strip_prefix("rayu:")
        .filter(|bare| !bare.is_empty())
        .map(str::to_string)
}

/// Resolve a Desktop route id to a Rayu model id.
///
/// Only the fixed route slots are rewritten, using the same mapping (overrides,
/// default rule, sticky cache, and catalog order) that `/v1/models` advertises
/// so the picker label and the routed model always match. Any other id (such as
/// a Claude-named Rayu model) passes through unchanged without a catalog read.
async fn desktop_wire_model(bridge: &Bridge, requested: &str) -> Option<String> {
    if !crate::claude_bridge::DESKTOP_ROUTES
        .iter()
        .any(|route| route.id == requested)
    {
        return None;
    }
    if let Some(mapping) = bridge.desktop_route_mapping().await
        && !mapping.is_empty()
    {
        return mapping
            .get(requested)
            .filter(|target| target.as_str() != requested)
            .cloned();
    }
    // If no live or cached catalog is available yet, still honor an explicit
    // config override or a persisted sticky slot assignment.
    bridge
        .desktop_routes()
        .iter()
        .find(|(slot, _)| slot.trim() == requested)
        .map(|(_, target)| target.trim().to_string())
        .filter(|target| !target.is_empty())
        .or_else(|| bridge.sticky_slot_target(requested))
        .filter(|target| target.as_str() != requested)
}

/// Forward one request to the gateway, replaying once on a JWT 401.
pub(super) async fn forward(
    bridge: &Bridge,
    request: Request<hyper::body::Incoming>,
    path: &str,
) -> Response<Body> {
    let Ok(activity) = crate::runtime_activity::global().try_enter_global() else {
        return anthropic_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "api_error",
            "The Rayu runtime is reloading. Retry the request.",
        );
    };
    let (parts, incoming) = request.into_parts();
    let body = match incoming.collect().await {
        Ok(collected) => collected.to_bytes(),
        Err(error) => {
            return anthropic_error(
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                format!("read request body: {error}"),
            );
        }
    };

    let requested = body_model(&body);
    let wire_model = match bridge.mode() {
        Mode::Code => code_wire_model(requested.as_deref()),
        Mode::Desktop => match requested.as_deref() {
            Some(requested) => desktop_wire_model(bridge, requested).await,
            None => None,
        },
    };
    let outbound_body = match &wire_model {
        Some(model) => match rewrite_model(&body, model) {
            Ok(rewritten) => Bytes::from(rewritten),
            Err(error) => {
                return anthropic_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_request_error",
                    format!("{error}"),
                );
            }
        },
        None => body,
    };

    let url = match build_upstream_url(path, parts.uri.query()) {
        Ok(url) => url,
        Err(error) => {
            return anthropic_error(
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                format!("{error}"),
            );
        }
    };
    if let Err(error) = rayucode_provider_rayu_runtime::ensure_safe_bearer_endpoint(&url) {
        crate::logging::warn(&format!(
            "Claude bridge refused an unsafe gateway endpoint: {error}"
        ));
        return anthropic_error(
            StatusCode::BAD_GATEWAY,
            "api_error",
            "Rayu gateway endpoint is not a safe bearer destination",
        );
    }

    // The bridge is launched by `rayu --claude-code` / `--claude-app`, so the
    // process product is the right credential scope: the daemon already runs as
    // that product and its sign-in file is the one the launcher used.
    let product = Product::current();
    let credential = match crate::rayu::gateway_credential_result_for(product).await {
        Ok(credential) => credential,
        Err(rayucode_base::rayu::GatewayCredentialError::NotConfigured) => {
            return anthropic_error(
                StatusCode::UNAUTHORIZED,
                "authentication_error",
                "Rayu is not signed in. Run `rayu` and use /login, or set RAYU_API_KEY.",
            );
        }
        Err(rayucode_base::rayu::GatewayCredentialError::SessionExpired { detail }) => {
            return anthropic_error(StatusCode::UNAUTHORIZED, "authentication_error", detail);
        }
        Err(err @ rayucode_base::rayu::GatewayCredentialError::TransientRefreshFailed { .. }) => {
            return anthropic_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "overloaded_error",
                err.to_string(),
            );
        }
    };

    // The gateway groups attempts by the logical id; each physical attempt gets
    // its own request id, exactly like the provider runtime.
    let logical_request_id = request_id();
    let intended_model = requested.clone().unwrap_or_else(|| {
        wire_model
            .clone()
            .unwrap_or_else(|| String::from("claude-unknown"))
    });
    let resolved_model = wire_model.clone().unwrap_or_else(|| intended_model.clone());

    let attempt = Attempt {
        url: &url,
        parts: &parts,
        body: &outbound_body,
        logical_request_id: &logical_request_id,
        intended_model: &intended_model,
        resolved_model: &resolved_model,
    };

    let response = match send(bridge, attempt, &credential).await {
        Ok(response) => response,
        Err(error) => {
            crate::logging::warn(&format!(
                "Claude bridge upstream request failed (endpoint={url}, request_id={logical_request_id}): {error:#}"
            ));
            return anthropic_error(
                StatusCode::BAD_GATEWAY,
                "api_error",
                format!("Rayu gateway is unreachable: {}", first_line(&error)),
            );
        }
    };

    // A 401 status arrives before any body byte, so a single JWT refresh and
    // replay cannot duplicate model output. API keys cannot be renewed.
    let response = if response.status() == reqwest::StatusCode::UNAUTHORIZED
        && rayucode_base::rayu::RayuAuthKind::from_credential(&credential)
            == rayucode_base::rayu::RayuAuthKind::AccountJwt
        && rayucode_base::rayu::has_usable_session_for(product)
    {
        match crate::rayu::refresh_access_token_result_for(product, Some(&credential)).await {
            Ok(fresh) => match send(bridge, attempt, &fresh).await {
                Ok(replayed) => replayed,
                Err(error) => {
                    return anthropic_error(
                        StatusCode::BAD_GATEWAY,
                        "api_error",
                        format!("Rayu gateway is unreachable: {}", first_line(&error)),
                    );
                }
            },
            Err(
                err @ rayucode_base::rayu::GatewayCredentialError::TransientRefreshFailed { .. },
            ) => {
                return anthropic_error(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "overloaded_error",
                    err.to_string(),
                );
            }
            Err(_) => response,
        }
    } else {
        response
    };

    bridge.record_routed();
    relay(response, activity)
}

fn first_line(error: &anyhow::Error) -> String {
    error
        .to_string()
        .lines()
        .next()
        .unwrap_or("transport error")
        .to_string()
}

/// `{gateway_base()}/anthropic{path}?{query}`.
fn build_upstream_url(path: &str, query: Option<&str>) -> Result<String> {
    let base = rayucode_base::rayu::gateway_base();
    let mut url = format!("{}/anthropic{}", base.trim_end_matches('/'), path);
    if let Some(query) = query.filter(|query| !query.is_empty()) {
        url.push('?');
        url.push_str(query);
    }
    // The query is client-controlled; a raw CR/LF would let it forge a request
    // line. reqwest's URL parser would reject those anyway, but the check runs
    // before the endpoint validation so the error is unambiguous.
    if url.contains('\n') || url.contains('\r') {
        bail!("invalid bridge request target");
    }
    Ok(url)
}

/// One physical attempt's inputs. Borrowed only, so a 401 replay can reuse the
/// exact same request without rebuilding it.
#[derive(Clone, Copy)]
struct Attempt<'a> {
    url: &'a str,
    parts: &'a hyper::http::request::Parts,
    body: &'a Bytes,
    logical_request_id: &'a str,
    intended_model: &'a str,
    resolved_model: &'a str,
}

async fn send(
    bridge: &Bridge,
    attempt: Attempt<'_>,
    credential: &str,
) -> Result<reqwest::Response> {
    let product = Product::current();
    let mut request = bridge
        .client()
        .post(attempt.url)
        .headers(forwarded_headers(attempt.parts))
        .body(attempt.body.clone());

    // The client's `anthropic-version` wins, but is set exactly once: reqwest
    // appends on repeated `header`, so a default plus an override would send two.
    let anthropic_version = attempt
        .parts
        .headers
        .get("anthropic-version")
        .and_then(|value| value.to_str().ok())
        .filter(|value| !value.trim().is_empty())
        .unwrap_or(rayucode_base::provider_catalog::ANTHROPIC_VERSION_HEADER_VALUE);

    // Rayu headers are authoritative: a local Claude client cannot influence
    // gateway routing or attribution by sending them itself.
    request = request
        .header("anthropic-version", anthropic_version)
        .header("x-rayu-client", crate::rayu::client_product_for(product))
        .header("x-rayu-client-app-version", env!("CARGO_PKG_VERSION"))
        .header("x-rayu-request-id", request_id())
        .header("x-rayu-logical-request-id", attempt.logical_request_id)
        .header("x-rayu-query-source", "claude_bridge");

    if !attempt.intended_model.is_empty() {
        request = request.header("x-rayu-intended-model", attempt.intended_model);
    }
    if !attempt.resolved_model.is_empty() {
        request = request.header("x-rayu-resolved-model", attempt.resolved_model);
    }
    if let Some(session) = attempt
        .parts
        .headers
        .get(CLAUDE_SESSION_HEADER)
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        request = request.header(RAYU_SESSION_HEADER, session);
    }

    let request = request.bearer_auth(credential);

    rayucode_provider_core::transport::send_with_initial_response_timeout(
        request,
        Duration::from_secs(300),
    )
    .await
}

/// Client headers worth forwarding, minus credentials, framing, routing, and
/// the mapped session id.
fn forwarded_headers(parts: &hyper::http::request::Parts) -> HeaderMap {
    let mut headers = HeaderMap::new();
    for (name, value) in parts.headers.iter() {
        let name_str = name.as_str();
        if STRIPPED_REQUEST_HEADERS.contains(&name_str) || name_str == CLAUDE_SESSION_HEADER {
            continue;
        }
        if name_str.starts_with("x-rayu-") {
            continue;
        }
        // `anthropic-version` is re-applied explicitly by the caller.
        if name_str == "anthropic-version" {
            continue;
        }
        if let (Ok(name), Ok(value)) = (
            HeaderName::from_bytes(name_str.as_bytes()),
            HeaderValue::from_bytes(value.as_bytes()),
        ) {
            headers.append(name, value);
        }
    }
    headers
}

/// Relay the upstream response, streaming the body chunk by chunk.
fn relay(
    response: reqwest::Response,
    activity: crate::runtime_activity::ActivityReservation,
) -> Response<Body> {
    let status =
        StatusCode::from_u16(response.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    let mut builder = Response::builder().status(status);
    for (name, value) in response.headers().iter() {
        if !should_forward_response_header(name.as_str()) {
            continue;
        }
        if let (Ok(name), Ok(value)) = (
            HeaderName::from_bytes(name.as_str().as_bytes()),
            HeaderValue::from_bytes(value.as_bytes()),
        ) {
            builder = builder.header(name, value);
        }
    }

    let stream = response.bytes_stream().map(move |chunk| {
        // Protect streaming responses until the body finishes or is dropped.
        let _activity = &activity;
        chunk
            .map(hyper::body::Frame::data)
            .map_err(std::io::Error::other)
    });
    builder
        .body(http_body_util::StreamBody::new(stream).boxed_unsync())
        .unwrap_or_else(|_| Response::new(empty_body()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forwarded_headers_preserve_multiple_anthropic_beta_values() {
        let request = Request::builder()
            .header("anthropic-beta", "prompt-caching-2024-07-31")
            .header("anthropic-beta", "interleaved-thinking-2025-05-14")
            .header("authorization", "Bearer secret")
            .header("x-rayu-client", "spoofed")
            .body(())
            .unwrap();
        let (parts, _) = request.into_parts();
        let forwarded = forwarded_headers(&parts);
        let betas: Vec<&str> = forwarded
            .get_all("anthropic-beta")
            .iter()
            .filter_map(|v| v.to_str().ok())
            .collect();
        assert_eq!(
            betas,
            vec![
                "prompt-caching-2024-07-31",
                "interleaved-thinking-2025-05-14"
            ]
        );
        assert!(forwarded.get("authorization").is_none());
        assert!(forwarded.get("x-rayu-client").is_none());
    }
}
