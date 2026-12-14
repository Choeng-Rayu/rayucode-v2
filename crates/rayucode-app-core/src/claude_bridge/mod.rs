//! Loopback Anthropic-compatible bridge for Claude Code and Claude Desktop.
//!
//! The bridge runs inside the rayu daemon so every Claude request is forwarded
//! to the Rayu gateway with the daemon's own credential, and the advertised
//! model list comes from the daemon's already-cached Rayu catalog.
//!
//! Security posture (mirrors Ollama's Claude gateway):
//! * loopback bind only (`127.0.0.1`),
//! * `Host` must name this listener on localhost/loopback,
//! * any `Origin` header is rejected (native clients never send one),
//! * everything except the health/hello probes needs the shared bridge token.

pub mod forward;
pub mod routes;

#[cfg(test)]
mod tests;

// Re-export the shared contract from `rayucode-base` so both the CLI launcher
// and the server-side bridge reach one definition of the token, health route,
// and Desktop route slots through `crate::claude_bridge`.
pub use rayucode_base::claude_bridge::{
    DEFAULT_DESKTOP_PORT, DESKTOP_PROFILE_ID, DESKTOP_PROFILE_NAME, DESKTOP_ROUTES, DesktopOs,
    DesktopRoute, DesktopTargets, DesktopThirdParty, HEALTH_HEADER, HEALTH_PATH,
    HEALTH_PRODUCT_HEADER, code_base_url, desktop_accepts_model_id, desktop_base_url,
    desktop_targets_for, desktop_targets_use_bridge, is_windows_msix_claude_family,
    load_or_create_token, local_app_data, loopback_port, probe, probe_for_product, strip_utf8_bom,
    token_path,
};

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result};
use bytes::Bytes;
use http_body_util::BodyExt;
use http_body_util::combinators::UnsyncBoxBody;
use hyper::body::Incoming;
use hyper::service::service_fn;
use hyper::{Request, Response};

/// Response body shared by every route: either a buffered JSON error/models
/// payload or a live upstream stream.
///
/// Unsync: reqwest's byte stream is `Send` but not `Sync`, and buffered bodies
/// must land in the same concrete type. hyper only needs `Send`.
pub type Body = UnsyncBoxBody<Bytes, std::io::Error>;

/// Which Claude client this listener serves.
///
/// The two differ in their model catalog (`/v1/models`) and in whether a
/// request's `model` is a Rayu id (Code) or a fixed Desktop route id that must
/// be rewritten before forwarding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Code,
    Desktop,
}

impl Mode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Code => "code",
            Self::Desktop => "desktop",
        }
    }
}

/// Shared bridge state for one listener.
pub struct Bridge {
    mode: Mode,
    /// Actual bound port; `Host` validation compares against it.
    port: u16,
    token: String,
    /// Explicit Claude Desktop route overrides (`route id -> rayu model id`).
    desktop_routes: BTreeMap<String, String>,
    /// Cached sticky Desktop slot assignments (`route id -> rayu model id`),
    /// persisted to [`Self::desktop_slots_path`] when non-default slots change.
    desktop_slots: Mutex<BTreeMap<String, String>>,
    /// Persistence path for [`Self::desktop_slots`] (`Mode::Desktop` only).
    desktop_slots_path: Option<PathBuf>,
    client: reqwest::Client,
    routed: AtomicU64,
}

impl Bridge {
    pub fn new(
        mode: Mode,
        port: u16,
        token: String,
        desktop_routes: BTreeMap<String, String>,
    ) -> Result<Arc<Self>> {
        let builder = reqwest::Client::builder()
            .user_agent(rayucode_provider_core::RAYU_USER_AGENT)
            .connect_timeout(Duration::from_secs(15))
            .tcp_keepalive(Some(Duration::from_secs(30)))
            .http2_keep_alive_interval(Some(Duration::from_secs(30)))
            .http2_keep_alive_timeout(Duration::from_secs(15))
            .http2_keep_alive_while_idle(true)
            .pool_idle_timeout(Duration::from_secs(90))
            // A 3xx from the gateway must reach the client as a 3xx: following
            // it could move the Bearer credential to a host we never vetted.
            .redirect(reqwest::redirect::Policy::none());
        // Unit tests point the bridge at a mock localhost gateway and must not
        // send loopback test traffic through an ambient developer HTTP_PROXY.
        // Production traffic targets the external Rayu gateway and respects
        // corporate/VPN proxy settings, matching `rayucode-provider-rayu-runtime`.
        #[cfg(test)]
        let builder = builder.no_proxy();
        let client = builder.build().context("build Claude bridge HTTP client")?;
        let desktop_slots_path = match mode {
            Mode::Desktop => routes::sticky_routes_path(),
            Mode::Code => None,
        };
        let initial_slots = match desktop_slots_path.as_deref() {
            Some(path) => routes::load_sticky_routes(path),
            None => BTreeMap::new(),
        };
        Ok(Arc::new(Self {
            mode,
            port,
            token,
            desktop_routes,
            desktop_slots: Mutex::new(initial_slots),
            desktop_slots_path,
            client,
            routed: AtomicU64::new(0),
        }))
    }

    pub fn mode(&self) -> Mode {
        self.mode
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    fn token(&self) -> &str {
        &self.token
    }

    fn desktop_routes(&self) -> &BTreeMap<String, String> {
        &self.desktop_routes
    }

    fn desktop_slots(&self) -> &Mutex<BTreeMap<String, String>> {
        &self.desktop_slots
    }

    pub(super) fn sticky_slot_target(&self, slot: &str) -> Option<String> {
        self.desktop_slots
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(slot)
            .cloned()
    }

    fn desktop_slots_path(&self) -> Option<&Path> {
        self.desktop_slots_path.as_deref()
    }

    fn client(&self) -> &reqwest::Client {
        &self.client
    }

    fn record_routed(&self) {
        self.routed.fetch_add(1, Ordering::Relaxed);
    }

    /// Number of requests forwarded upstream since the listener started.
    pub fn routed(&self) -> u64 {
        self.routed.load(Ordering::Relaxed)
    }
}

/// Serve `bridge` until the listener fails.
pub async fn serve(bridge: Arc<Bridge>, listener: tokio::net::TcpListener) -> Result<()> {
    loop {
        let (stream, peer) = match listener.accept().await {
            Ok(accepted) => accepted,
            Err(error) => {
                crate::logging::warn(&format!("Claude bridge accept error: {error}"));
                tokio::time::sleep(Duration::from_millis(50)).await;
                continue;
            }
        };
        let bridge = Arc::clone(&bridge);
        tokio::spawn(async move {
            let service = service_fn(move |request: Request<Incoming>| {
                let bridge = Arc::clone(&bridge);
                async move { Ok::<_, Infallible>(routes::handle(bridge, request).await) }
            });
            if let Err(error) = hyper::server::conn::http1::Builder::new()
                .serve_connection(hyper_util::rt::TokioIo::new(stream), service)
                .await
            {
                crate::logging::debug(&format!(
                    "Claude bridge connection from {peer} ended: {error}"
                ));
            }
        });
    }
}

/// Bind the loopback listener for `port`.
pub fn bind(port: u16) -> Result<tokio::net::TcpListener> {
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);
    // `std::net::TcpListener::bind` so callers can report the bound port
    // before the async runtime owns the socket.
    let listener = std::net::TcpListener::bind(addr)
        .with_context(|| format!("bind Claude bridge on {addr}"))?;
    listener.set_nonblocking(true)?;
    Ok(tokio::net::TcpListener::from_std(listener)?)
}

/// Empty response body.
pub(crate) fn empty_body() -> Body {
    http_body_util::Empty::<Bytes>::new()
        .map_err(|never| match never {})
        .boxed_unsync()
}

/// Buffered response body.
pub(crate) fn full_body(bytes: Bytes) -> Body {
    http_body_util::Full::new(bytes)
        .map_err(|never| match never {})
        .boxed_unsync()
}

/// JSON response with the given status.
pub(crate) fn json_response(status: hyper::StatusCode, value: serde_json::Value) -> Response<Body> {
    let body = serde_json::to_vec(&value).unwrap_or_else(|_| b"{}".to_vec());
    Response::builder()
        .status(status)
        .header(hyper::header::CONTENT_TYPE, "application/json")
        .body(full_body(Bytes::from(body)))
        .unwrap_or_else(|_| Response::new(empty_body()))
}

/// Anthropic-shaped error payload.
pub(crate) fn anthropic_error(
    status: hyper::StatusCode,
    kind: &str,
    message: impl Into<String>,
) -> Response<Body> {
    json_response(
        status,
        serde_json::json!({
            "type": "error",
            "error": { "type": kind, "message": message.into() },
        }),
    )
}
