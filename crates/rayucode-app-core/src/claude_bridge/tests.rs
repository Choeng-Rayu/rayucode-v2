//! End-to-end tests for the loopback Claude bridge.
//!
//! Every test drives the real hyper listener against a scripted mock gateway
//! (`RAYU_GATEWAY_URL` + `RAYU_API_KEY`), so request shaping, streaming, and
//! catalog caching are exercised through the same code paths production uses.

#![cfg_attr(test, allow(clippy::await_holding_lock))]

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::Value;

use super::{Bridge, Mode};

const ENV_KEYS: &[&str] = &[
    "RAYU_API_KEY",
    "RAYU_GATEWAY_URL",
    "RAYU_API_URL",
    "RAYU_AUTH_CONFIG_DIR",
    "RAYU_CONFIG_DIR",
    "RAYU_HOME",
    "RAYU_PRODUCT",
    "RAYU_CLIENT_PRODUCT",
];

struct EnvGuard {
    saved: Vec<(&'static str, Option<std::ffi::OsString>)>,
}

impl EnvGuard {
    fn new() -> Self {
        Self {
            saved: ENV_KEYS
                .iter()
                .map(|key| (*key, std::env::var_os(key)))
                .collect(),
        }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        for (key, value) in &self.saved {
            // SAFETY: test-only env mutation, serialized by ENV_LOCK.
            unsafe {
                match value {
                    Some(value) => std::env::set_var(key, value),
                    None => std::env::remove_var(key),
                }
            }
        }
    }
}

/// Hermetic environment: isolated Rayu home + config dir, API-key credential,
/// gateway pointed at `gateway`. The lock guard is declared last so it drops
/// after the env is restored.
#[allow(dead_code)] // Guards must stay alive; their fields are never read.
struct TestEnv {
    _env: EnvGuard,
    _config: tempfile::TempDir,
    _home: tempfile::TempDir,
    _lock: std::sync::MutexGuard<'static, ()>,
}

fn test_env(gateway: &str) -> TestEnv {
    // The crate-wide lock: other app-core tests also mutate RAYU_HOME and the
    // gateway endpoint, and the cache/credential code reads process env.
    let lock = crate::storage::lock_test_env();
    let env = EnvGuard::new();
    let config = tempfile::tempdir().expect("config tempdir");
    let home = tempfile::tempdir().expect("home tempdir");
    // SAFETY: test-only env mutation, serialized by ENV_LOCK.
    unsafe {
        std::env::set_var("RAYU_AUTH_CONFIG_DIR", config.path());
        std::env::set_var("RAYU_CONFIG_DIR", config.path());
        std::env::set_var("RAYU_HOME", home.path());
        std::env::set_var("RAYU_API_KEY", "rayu_sk_live_bridge_test_key");
        std::env::set_var("RAYU_GATEWAY_URL", gateway);
        std::env::remove_var("RAYU_API_URL");
        std::env::remove_var("RAYU_PRODUCT");
        std::env::remove_var("RAYU_CLIENT_PRODUCT");
    }
    TestEnv {
        _env: env,
        _config: config,
        _home: home,
        _lock: lock,
    }
}

#[derive(Debug, Clone)]
struct CapturedRequest {
    line: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl CapturedRequest {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(header, _)| header.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    fn body_json(&self) -> Value {
        serde_json::from_slice(&self.body).expect("request body is JSON")
    }
}

/// A scripted upstream. Each accepted connection consumes one scripted
/// response and (for streaming scripts) writes its chunks with the scripted
/// pauses between them.
enum Script {
    Fixed {
        status: &'static str,
        extra_headers: &'static str,
        body: String,
    },
    Chunked {
        status: &'static str,
        headers: &'static str,
        chunks: Vec<(Duration, String)>,
    },
}

fn fixed(status: &'static str, body: impl Into<String>) -> Script {
    Script::Fixed {
        status,
        extra_headers: "",
        body: body.into(),
    }
}

struct MockUpstream {
    addr: std::net::SocketAddr,
    captured: Arc<Mutex<Vec<CapturedRequest>>>,
    handle: std::thread::JoinHandle<()>,
}

fn spawn_upstream(scripts: Vec<Script>) -> MockUpstream {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock upstream");
    let addr = listener.local_addr().expect("mock upstream addr");
    let captured = Arc::new(Mutex::new(Vec::new()));
    let recorded = Arc::clone(&captured);
    let handle = std::thread::spawn(move || {
        for script in scripts {
            let Ok((stream, _)) = listener.accept() else {
                return;
            };
            stream.set_read_timeout(Some(Duration::from_secs(5))).ok();
            let mut stream = stream;
            if let Some(request) = read_request(&mut stream) {
                recorded
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .push(request);
            }
            match script {
                Script::Fixed {
                    status,
                    extra_headers,
                    body,
                } => {
                    let _ = write!(
                        stream,
                        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\n{extra_headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.flush();
                }
                Script::Chunked {
                    status,
                    headers,
                    chunks,
                } => {
                    let _ = write!(
                        stream,
                        "HTTP/1.1 {status}\r\nContent-Type: text/event-stream\r\n{headers}Transfer-Encoding: chunked\r\nConnection: close\r\n\r\n"
                    );
                    let _ = stream.flush();
                    for (pause, chunk) in chunks {
                        std::thread::sleep(pause);
                        let _ = write!(stream, "{:x}\r\n{chunk}\r\n", chunk.len());
                        let _ = stream.flush();
                    }
                    let _ = write!(stream, "0\r\n\r\n");
                    let _ = stream.flush();
                }
            }
        }
    });
    MockUpstream {
        addr,
        captured,
        handle,
    }
}

fn read_request(stream: &mut std::net::TcpStream) -> Option<CapturedRequest> {
    // Read the head, then exactly Content-Length body bytes.
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 4096];
    let head_end = loop {
        let read = stream.read(&mut chunk).ok()?;
        if read == 0 {
            return None;
        }
        buffer.extend_from_slice(&chunk[..read]);
        if let Some(position) = find_subslice(&buffer, b"\r\n\r\n") {
            break position;
        }
        if buffer.len() > 1 << 20 {
            return None;
        }
    };
    let head = String::from_utf8_lossy(&buffer[..head_end]).to_string();
    let mut lines = head.lines();
    let line = lines.next().unwrap_or_default().to_string();
    let mut headers = Vec::new();
    for header in lines {
        if let Some((name, value)) = header.split_once(':') {
            headers.push((name.trim().to_string(), value.trim().to_string()));
        }
    }
    let content_length = headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
        .and_then(|(_, value)| value.parse::<usize>().ok())
        .unwrap_or(0);
    let mut body = buffer[head_end + 4..].to_vec();
    while body.len() < content_length {
        let read = stream.read(&mut chunk).ok()?;
        if read == 0 {
            break;
        }
        body.extend_from_slice(&chunk[..read]);
    }
    body.truncate(content_length);
    Some(CapturedRequest {
        line,
        headers,
        body,
    })
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

impl MockUpstream {
    fn base_url(&self) -> String {
        format!("http://{}", self.addr)
    }

    fn requests(&self) -> Vec<CapturedRequest> {
        self.captured
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    fn join(self) -> Vec<CapturedRequest> {
        // Read the recording before joining: `JoinHandle::join` consumes the
        // handle, so the struct cannot be borrowed afterwards.
        let requests = self.requests();
        self.handle.join().expect("mock upstream thread");
        requests
    }
}

/// Catalog body in the REAL API-key gateway schema, covering more than 5
/// non-Claude models plus real Claude-named models.
fn catalog_body(extra_tiers: &str) -> String {
    format!(
        r#"{{"object":"list","data":[
            {{"id":"rayu-opus-big","object":"model","owned_by":"rayu","label":"Big Opus","contextWindow":500000,"maxInputTokens":400000,"maxOutputTokens":32000,"supportsTools":true}},
            {{"id":"rayu-sonnet-mid","object":"model","owned_by":"rayu","label":"Mid Sonnet","contextWindow":200000,"maxOutputTokens":8192}},
            {{"id":"rayu-haiku-small","object":"model","owned_by":"rayu","contextWindow":100000}},
            {{"id":"claude-sonnet-5.5","object":"model","owned_by":"rayu","label":"Sonnet 5.5","contextWindow":200000,"maxOutputTokens":16000}},
            {{"id":"rayu-extra-four","object":"model","owned_by":"rayu","label":"Extra Four","contextWindow":128000}},
            {{"id":"rayu-extra-five","object":"model","owned_by":"rayu","label":"Extra Five","contextWindow":128000}},
            {{"id":"rayu-extra-six","object":"model","owned_by":"rayu","label":"Extra Six","contextWindow":128000}},
            {{"id":"us.anthropic.claude-opus-4-6","object":"model","owned_by":"rayu","label":"Opus 4.6","contextWindow":200000}}
        ]{extra_tiers}}}"#
    )
}

fn default_tiers() -> &'static str {
    r#","subagentTiers":{"fast":"rayu-haiku-small","balanced":"rayu-sonnet-mid","capable":"rayu-opus-big"}"#
}

struct LiveBridge {
    port: u16,
    token: String,
    handle: tokio::task::JoinHandle<()>,
}

impl LiveBridge {
    fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{}", self.port, path)
    }
}

impl Drop for LiveBridge {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

async fn start_bridge(
    mode: Mode,
    desktop_routes: std::collections::BTreeMap<String, String>,
) -> LiveBridge {
    let listener = crate::claude_bridge::bind(0).expect("bind bridge");
    let port = listener.local_addr().expect("bridge addr").port();
    let token = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef".to_string();
    let bridge = Bridge::new(mode, port, token.clone(), desktop_routes).expect("bridge");
    let handle = tokio::spawn(async move {
        let _ = crate::claude_bridge::serve(bridge, listener).await;
    });
    LiveBridge {
        port,
        token,
        handle,
    }
}

fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(10))
        .build()
        .expect("client")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn health_probe_is_unauthenticated_and_identifies_the_bridge() {
    let _lock = crate::storage::lock_test_env();
    let _env = EnvGuard::new();
    // SAFETY: test-only env mutation, serialized by lock_test_env.
    unsafe {
        std::env::remove_var("RAYU_PRODUCT");
    }
    let bridge = start_bridge(Mode::Code, Default::default()).await;
    let response = client()
        .get(bridge.url(crate::claude_bridge::HEALTH_PATH))
        .header("host", format!("127.0.0.1:{}", bridge.port))
        .send()
        .await
        .expect("health request");
    assert_eq!(response.status(), 204);
    assert_eq!(
        response
            .headers()
            .get(crate::claude_bridge::HEALTH_HEADER)
            .and_then(|value| value.to_str().ok()),
        Some("1")
    );
    assert_eq!(
        response
            .headers()
            .get(crate::claude_bridge::HEALTH_PRODUCT_HEADER)
            .and_then(|value| value.to_str().ok()),
        Some("cli")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn head_api_hello_is_unauthenticated() {
    let bridge = start_bridge(Mode::Code, Default::default()).await;
    let response = client()
        .head(bridge.url("/api/hello"))
        .header("host", format!("127.0.0.1:{}", bridge.port))
        .send()
        .await
        .expect("hello request");
    assert_eq!(response.status(), 200);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn foreign_host_and_any_origin_are_forbidden() {
    let bridge = start_bridge(Mode::Code, Default::default()).await;
    for host in ["evil.example:1234", "example.com:80"] {
        let foreign = client()
            .get(bridge.url(crate::claude_bridge::HEALTH_PATH))
            .header("host", host)
            .send()
            .await
            .expect("foreign host request");
        assert_eq!(
            foreign.status(),
            403,
            "DNS rebinding hosts must be rejected ({host})"
        );
    }

    let origin = client()
        .get(bridge.url(crate::claude_bridge::HEALTH_PATH))
        .header("host", format!("127.0.0.1:{}", bridge.port))
        .header("origin", "https://evil.example")
        .send()
        .await
        .expect("origin request");
    assert_eq!(origin.status(), 403, "browser origins must be rejected");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn missing_or_wrong_token_is_401_with_anthropic_error_body() {
    let upstream = spawn_upstream(vec![fixed("200 OK", catalog_body(default_tiers()))]);
    let _env = test_env(&upstream.base_url());
    let bridge = start_bridge(Mode::Code, Default::default()).await;

    for auth in [None, Some("Bearer wrong-token")] {
        let mut request = client().get(bridge.url("/v1/models"));
        if let Some(auth) = auth {
            request = request.header("authorization", auth);
        }
        let response = request.send().await.expect("models request");
        assert_eq!(response.status(), 401);
        let body: Value = response.json().await.expect("401 body");
        assert_eq!(body["type"], "error");
        assert_eq!(body["error"]["type"], "authentication_error");
    }

    // Nothing reached the gateway.
    drop(bridge);
    assert!(upstream.requests().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn code_models_advertise_only_usable_rows_with_limits_default_and_tiers() {
    let upstream = spawn_upstream(vec![fixed("200 OK", catalog_body(default_tiers()))]);
    let _env = test_env(&upstream.base_url());
    let bridge = start_bridge(Mode::Code, Default::default()).await;

    let response = client()
        .get(bridge.url("/v1/models"))
        .bearer_auth(&bridge.token)
        .send()
        .await
        .expect("models request");
    assert_eq!(response.status(), 200);
    let body: Value = response.json().await.expect("models body");

    let rows = body["data"].as_array().expect("data array");
    let ids: Vec<&str> = rows
        .iter()
        .map(|row| row["id"].as_str().unwrap_or_default())
        .collect();
    assert_eq!(
        ids,
        [
            "rayu-opus-big",
            "rayu-sonnet-mid",
            "rayu-haiku-small",
            "claude-sonnet-5.5",
            "rayu-extra-four",
            "rayu-extra-five",
            "rayu-extra-six",
            "us.anthropic.claude-opus-4-6",
        ],
        "every catalog row is usable on the API-key route"
    );
    for row in rows {
        assert_eq!(row["type"], "model");
        assert_eq!(row["created_at"], "1970-01-01T00:00:00Z");
        assert!(row["display_name"].is_string());
    }
    // max_input_tokens prefers the admin limit over the advertised window.
    assert_eq!(rows[0]["max_input_tokens"], 400_000);
    assert_eq!(rows[0]["max_tokens"], 32_000);
    // With no admin input limit the advertised context window stands in;
    // a missing output cap stays omitted rather than fabricated.
    assert_eq!(rows[2]["max_input_tokens"], 100_000);
    assert!(rows[2].get("max_tokens").is_none());

    assert_eq!(body["has_more"], false);
    assert_eq!(body["first_id"], "rayu-opus-big");
    assert_eq!(body["last_id"], "us.anthropic.claude-opus-4-6");
    // API-key default: first id that is not a cheap tier.
    assert_eq!(body["rayu_default_model"], "rayu-opus-big");
    assert!(body["rayu_default_subagent_model"].is_null());
    assert_eq!(body["rayu_tiers"]["opus"], "rayu-opus-big");
    assert_eq!(body["rayu_tiers"]["sonnet"], "rayu-sonnet-mid");
    assert_eq!(body["rayu_tiers"]["haiku"], "rayu-haiku-small");

    let requests = upstream.join();
    assert_eq!(requests.len(), 1);
    assert!(requests[0].line.starts_with("GET /v1/models "));
    assert_eq!(requests[0].header("x-rayu-client"), Some("cli"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn code_models_expose_worker_default_without_collapsing_main_aliases() {
    let compat_body = serde_json::json!({
        "object": "list",
        "data": [
            {"id": "rayu-opus-big", "label": "Opus Big", "context_window": 200_000, "max_input_tokens": 400_000, "max_output_tokens": 32_000, "tier": "pro"},
            {"id": "rayu-worker-b", "label": "Worker B", "context_window": 128_000, "max_output_tokens": 16_000, "tier": "free"}
        ],
        "defaultSubagentModel": "rayu-worker-b",
        "subagentTiers": {
            "capable": "rayu-worker-b",
            "balanced": "rayu-worker-b",
            "fast": "rayu-worker-b"
        }
    })
    .to_string();
    let upstream = spawn_upstream(vec![fixed("200 OK", compat_body)]);
    let _env = test_env(&upstream.base_url());
    let bridge = start_bridge(Mode::Code, Default::default()).await;

    let body: Value = client()
        .get(bridge.url("/v1/models"))
        .bearer_auth(&bridge.token)
        .send()
        .await
        .expect("models request")
        .json()
        .await
        .expect("models body");

    // Parent main model stays on the catalog's main model.
    assert_eq!(body["rayu_default_model"], "rayu-opus-big");
    // Dedicated worker default carries the admin-selected worker model.
    assert_eq!(body["rayu_default_subagent_model"], "rayu-worker-b");
    // Collapsed Phase 2 compatibility tiers must NOT overwrite all three main
    // Claude family aliases with the worker default.
    assert!(body["rayu_tiers"]["opus"].is_null());
    assert!(body["rayu_tiers"]["sonnet"].is_null());
    assert!(body["rayu_tiers"]["haiku"].is_null());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn desktop_models_use_fixed_route_ids_and_rayu_display_names() {
    let upstream = spawn_upstream(vec![fixed("200 OK", catalog_body(default_tiers()))]);
    let _env = test_env(&upstream.base_url());
    let bridge = start_bridge(Mode::Desktop, Default::default()).await;

    let body: Value = client()
        .get(bridge.url("/v1/models"))
        .bearer_auth(&bridge.token)
        .send()
        .await
        .expect("models request")
        .json()
        .await
        .expect("models body");

    let rows = body["data"].as_array().expect("data array");
    let ids: Vec<&str> = rows
        .iter()
        .map(|row| row["id"].as_str().unwrap_or_default())
        .collect();
    assert_eq!(
        ids,
        [
            "claude-sonnet-5",
            "claude-fable-5",
            "claude-opus-5",
            "claude-haiku-4-5-20251001",
            "claude-sonnet-4-6",
            "claude-sonnet-5.5",
            "us.anthropic.claude-opus-4-6",
        ],
        "claude-sonnet-5 first, then the remaining 4 fixed slots, then Claude-named Rayu ids only"
    );
    for blocked in [
        "rayu-opus-big",
        "rayu-sonnet-mid",
        "rayu-haiku-small",
        "rayu-extra-four",
        "rayu-extra-five",
        "rayu-extra-six",
    ] {
        assert!(
            !ids.contains(&blocked),
            "non-Claude raw id {blocked} must not appear in Desktop /v1/models"
        );
    }

    // Slot 0: default model behind claude-sonnet-5.
    let sonnet = &rows[0];
    assert_eq!(sonnet["display_name"], "Big Opus");
    assert_eq!(sonnet["anthropic_family_tier"], "sonnet");
    assert_eq!(sonnet["is_family_default"], true);
    assert_eq!(sonnet["created_at"], "2026-06-30T00:00:00Z");
    assert_eq!(sonnet["max_input_tokens"], 400_000);
    assert_eq!(sonnet["max_tokens"], 32_000);
    assert_eq!(sonnet["rayu_model"], "rayu-opus-big");

    // Slot 1: first non-default non-Claude model behind claude-fable-5.
    assert_eq!(rows[1]["display_name"], "Mid Sonnet");
    assert_eq!(rows[1]["anthropic_family_tier"], "fable");
    assert_eq!(rows[1]["is_family_default"], true);
    assert_eq!(rows[1]["max_input_tokens"], 200_000);
    assert_eq!(rows[1]["max_tokens"], 8_192);
    assert_eq!(rows[1]["rayu_model"], "rayu-sonnet-mid");

    // Slot 2: fallback label when Rayu catalog omits display label.
    assert_eq!(rows[2]["display_name"], "rayu-haiku-small");
    assert_eq!(rows[2]["rayu_model"], "rayu-haiku-small");
    assert_eq!(rows[2]["max_input_tokens"], 100_000);
    assert!(rows[2].get("max_tokens").is_none());

    // Slot 4: claude-sonnet-4-6 is not a family default.
    assert_eq!(rows[4]["display_name"], "Extra Five");
    assert_eq!(rows[4]["rayu_model"], "rayu-extra-five");
    assert_eq!(rows[4]["is_family_default"], false);

    // Claude-named passthrough rows keep their real ids and no tier fields.
    assert_eq!(rows[5]["display_name"], "Sonnet 5.5");
    assert_eq!(rows[5]["max_input_tokens"], 200_000);
    assert_eq!(rows[5]["max_tokens"], 16_000);
    assert!(rows[5].get("anthropic_family_tier").is_none());
    assert_eq!(rows[6]["display_name"], "Opus 4.6");
    upstream.join();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn code_messages_forward_verbatim_with_rayu_credentials_and_session_mapping() {
    // Byte-for-byte body (cache_control included) + the gateway's SSE reply.
    let request_body = concat!(
        r#"{"model":"rayu-sonnet-mid","max_tokens":64,"stream":true,"#,
        r#""system":[{"type":"text","text":"sys","cache_control":{"type":"ephemeral"}}],"#,
        r#""messages":[{"role":"user","content":[{"type":"text","text":"hi","cache_control":{"type":"ephemeral"}}]}]}"#
    );
    let sse = "event: message_start\ndata: {\"type\":\"message_start\"}\n\n";
    let upstream = spawn_upstream(vec![Script::Fixed {
        status: "200 OK",
        extra_headers: "x-should-retry: false\r\n",
        body: sse.to_string(),
    }]);
    let _env = test_env(&upstream.base_url());
    let bridge = start_bridge(Mode::Code, Default::default()).await;

    let response = client()
        .post(bridge.url("/v1/messages?beta=true"))
        .bearer_auth(&bridge.token)
        .header("anthropic-version", "2023-06-01")
        .header("anthropic-beta", "context-1m-2025-08-07")
        .header("x-claude-code-session-id", "sess-claude-1")
        .header("content-type", "application/json")
        .header("cookie", "should-not-cross")
        .body(request_body)
        .send()
        .await
        .expect("messages request");
    assert_eq!(response.status(), 200);
    assert_eq!(response.text().await.expect("sse body"), sse);

    let requests = upstream.join();
    assert_eq!(requests.len(), 1);
    let request = &requests[0];
    assert!(
        request
            .line
            .starts_with("POST /anthropic/v1/messages?beta=true "),
        "query must be preserved: {}",
        request.line
    );
    assert_eq!(
        request.header("authorization"),
        Some("Bearer rayu_sk_live_bridge_test_key"),
        "the gateway sees the Rayu credential, never the bridge token"
    );
    assert!(request.header("x-api-key").is_none());
    assert!(request.header("cookie").is_none());
    assert_eq!(
        request.header("anthropic-beta"),
        Some("context-1m-2025-08-07")
    );
    assert_eq!(request.header("anthropic-version"), Some("2023-06-01"));
    assert_eq!(request.header("x-rayu-session-id"), Some("sess-claude-1"));
    assert!(request.header("x-claude-code-session-id").is_none());
    assert_eq!(request.header("x-rayu-query-source"), Some("claude_bridge"));
    assert_eq!(
        request.header("x-rayu-resolved-model"),
        Some("rayu-sonnet-mid")
    );
    assert_eq!(
        request.body,
        request_body.as_bytes(),
        "body must be byte-identical"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn code_mode_strips_only_the_rayu_prefix() {
    let request_body = r#"{"model":"rayu:rayu-sonnet-mid","max_tokens":8,"messages":[]}"#;
    let upstream = spawn_upstream(vec![fixed("200 OK", "{}")]);
    let _env = test_env(&upstream.base_url());
    let bridge = start_bridge(Mode::Code, Default::default()).await;

    client()
        .post(bridge.url("/v1/messages"))
        .bearer_auth(&bridge.token)
        .header("content-type", "application/json")
        .body(request_body)
        .send()
        .await
        .expect("messages request");

    let requests = upstream.join();
    let sent = requests[0].body_json();
    assert_eq!(sent["model"], "rayu-sonnet-mid");
    assert_eq!(sent["max_tokens"], 8);
    assert_eq!(sent["messages"], serde_json::json!([]));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn desktop_messages_rewrite_only_the_model_field() {
    let request_body = concat!(
        r#"{"model":"claude-fable-5","max_tokens":32,"stream":false,"#,
        r#""system":[{"type":"text","text":"keep me","cache_control":{"type":"ephemeral"}}],"#,
        r#""messages":[{"role":"user","content":"hello"}]}"#
    );
    let upstream = spawn_upstream(vec![
        fixed("200 OK", catalog_body(default_tiers())),
        fixed("200 OK", "{\"ok\":true}"),
    ]);
    let _env = test_env(&upstream.base_url());
    let bridge = start_bridge(Mode::Desktop, Default::default()).await;

    let response = client()
        .post(bridge.url("/v1/messages"))
        .bearer_auth(&bridge.token)
        .header("content-type", "application/json")
        .body(request_body)
        .send()
        .await
        .expect("desktop messages request");
    assert_eq!(response.status(), 200);

    let requests = upstream.join();
    assert_eq!(requests.len(), 2);
    assert!(requests[0].line.starts_with("GET /v1/models "));
    assert!(requests[1].line.starts_with("POST /anthropic/v1/messages"));
    let sent = requests[1].body_json();
    assert_eq!(
        sent["model"], "rayu-sonnet-mid",
        "claude-fable-5 maps to the first non-default non-Claude catalog model"
    );
    // Everything else survives untouched, including cache_control.
    assert_eq!(sent["max_tokens"], 32);
    assert_eq!(sent["stream"], false);
    assert_eq!(sent["system"][0]["text"], "keep me");
    assert_eq!(sent["system"][0]["cache_control"]["type"], "ephemeral");
    assert_eq!(sent["messages"][0]["content"], "hello");
}

/// A Claude-named real Rayu id is forwarded byte-identical, without a catalog
/// read: the mock gateway scripts exactly one (messages) response.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn desktop_messages_pass_real_rayu_ids_through_untouched() {
    let request_body = r#"{"model":"claude-sonnet-5.5","max_tokens":8,"messages":[]}"#;
    let upstream = spawn_upstream(vec![fixed("200 OK", "{\"ok\":true}")]);
    let _env = test_env(&upstream.base_url());
    let bridge = start_bridge(Mode::Desktop, Default::default()).await;

    let response = client()
        .post(bridge.url("/v1/messages"))
        .bearer_auth(&bridge.token)
        .header("content-type", "application/json")
        .body(request_body)
        .send()
        .await
        .expect("desktop messages request");
    assert_eq!(response.status(), 200);

    let requests = upstream.join();
    assert_eq!(requests.len(), 1);
    assert!(requests[0].line.starts_with("POST /anthropic/v1/messages"));
    assert_eq!(requests[0].body, request_body.as_bytes());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn streaming_relays_the_first_chunk_before_the_upstream_finishes() {
    let first = "event: message_start\ndata: {\"type\":\"message_start\"}\n\n";
    let second = "event: message_delta\ndata: {\"type\":\"message_delta\"}\n\n";
    let upstream = spawn_upstream(vec![Script::Chunked {
        status: "200 OK",
        headers: "",
        chunks: vec![
            (Duration::from_millis(0), first.to_string()),
            (Duration::from_millis(300), second.to_string()),
        ],
    }]);
    let _env = test_env(&upstream.base_url());
    let bridge = start_bridge(Mode::Code, Default::default()).await;

    let started = Instant::now();
    let mut response = client()
        .post(bridge.url("/v1/messages"))
        .bearer_auth(&bridge.token)
        .header("content-type", "application/json")
        .body(r#"{"model":"rayu-sonnet-mid","max_tokens":8,"messages":[],"stream":true}"#)
        .send()
        .await
        .expect("streaming request");
    assert_eq!(response.status(), 200);
    let headers_at = started.elapsed();
    let first_chunk = response
        .chunk()
        .await
        .expect("first chunk")
        .expect("first chunk body");
    let first_chunk_at = started.elapsed();
    assert_eq!(
        String::from_utf8_lossy(&first_chunk),
        first,
        "the first SSE event must arrive unchanged"
    );
    assert!(
        first_chunk_at < headers_at + Duration::from_millis(250),
        "first chunk took {first_chunk_at:?} (headers {headers_at:?}); it must not wait for the 300ms tail"
    );
    assert!(
        crate::runtime_activity::global().try_idle().is_none(),
        "an active Claude stream must defer an idle runtime upgrade"
    );

    let mut rest = Vec::new();
    while let Some(chunk) = response.chunk().await.expect("later chunk") {
        rest.extend_from_slice(&chunk);
    }
    assert!(String::from_utf8_lossy(&rest).contains("message_delta"));
    upstream.join();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn upstream_redirect_is_relayed_not_followed() {
    let upstream = spawn_upstream(vec![Script::Fixed {
        status: "301 Moved Permanently",
        extra_headers: "Location: http://evil.example/steal\r\n",
        body: String::new(),
    }]);
    let _env = test_env(&upstream.base_url());
    let bridge = start_bridge(Mode::Code, Default::default()).await;

    let response = client()
        .post(bridge.url("/v1/messages"))
        .bearer_auth(&bridge.token)
        .header("content-type", "application/json")
        .body(r#"{"model":"rayu-sonnet-mid","max_tokens":8,"messages":[]}"#)
        .send()
        .await
        .expect("redirect request");
    assert_eq!(
        response.status(),
        301,
        "the redirect is surfaced, not followed"
    );
    assert_eq!(
        upstream.join().len(),
        1,
        "no second request to the redirect target"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_catalog_reads_within_the_ttl_hit_the_gateway_once() {
    let upstream = spawn_upstream(vec![fixed("200 OK", catalog_body(default_tiers()))]);
    let _env = test_env(&upstream.base_url());
    let bridge = start_bridge(Mode::Code, Default::default()).await;

    for _ in 0..2 {
        let response = client()
            .get(bridge.url("/v1/models"))
            .bearer_auth(&bridge.token)
            .send()
            .await
            .expect("models request");
        assert_eq!(response.status(), 200);
        let body: Value = response.json().await.expect("models body");
        assert_eq!(body["data"].as_array().map(Vec::len), Some(8));
    }

    let requests = upstream.join();
    assert_eq!(
        requests.len(),
        1,
        "a fresh shared catalog must satisfy the second /v1/models without a fetch"
    );
}

fn catalog_model(id: &str, usable: bool) -> rayucode_provider_rayu_runtime::RayuCatalogModel {
    rayucode_provider_rayu_runtime::RayuCatalogModel {
        id: id.to_string(),
        label: Some(id.to_string()),
        description: None,
        context_window: Some(128_000),
        max_input_tokens: None,
        max_output_tokens: Some(8_192),
        price_step_tokens: None,
        credit_multiplier: None,
        discount_percent: None,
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
    }
}

fn make_catalog(
    ids: &[(&str, bool)],
    default_model: Option<&str>,
) -> rayucode_provider_rayu_runtime::BridgeCatalog {
    rayucode_provider_rayu_runtime::BridgeCatalog {
        models: ids
            .iter()
            .map(|(id, usable)| catalog_model(id, *usable))
            .collect(),
        default_model: default_model.map(str::to_string),
        default_subagent_model: None,
        tiers: Default::default(),
    }
}

#[test]
fn desktop_slot_mapping_fills_default_then_non_claude_in_catalog_order_up_to_five() {
    let _env = test_env("http://127.0.0.1:1");
    let bridge = Bridge::new(Mode::Desktop, 7645, "tok".to_string(), Default::default())
        .expect("desktop bridge");
    let catalog = make_catalog(
        &[
            ("deepseek-default", true),
            ("unusable-model", false),
            ("minimax-m4", true),
            ("claude-sonnet-5.5", true),
            ("glm-5.4", true),
            ("glm-5.3-flash-cloud", true),
            ("us.anthropic.claude-opus-4-6", true),
            ("qwen4-max", true),
            ("gpt-6.1-sol", true),
            ("kimi-k3.1-pro", true),
        ],
        Some("deepseek-default"),
    );

    let mapping = bridge.desktop_route_mapping_sync(&catalog);
    assert_eq!(
        mapping.len(),
        5,
        "capped at the 5 fixed Desktop route slots"
    );
    assert_eq!(
        mapping.get("claude-sonnet-5").map(String::as_str),
        Some("deepseek-default")
    );
    assert_eq!(
        mapping.get("claude-fable-5").map(String::as_str),
        Some("minimax-m4")
    );
    assert_eq!(
        mapping.get("claude-opus-5").map(String::as_str),
        Some("glm-5.4")
    );
    assert_eq!(
        mapping.get("claude-haiku-4-5-20251001").map(String::as_str),
        Some("glm-5.3-flash-cloud")
    );
    assert_eq!(
        mapping.get("claude-sonnet-4-6").map(String::as_str),
        Some("qwen4-max")
    );
    assert!(
        !mapping.values().any(|target| target.contains("claude")),
        "Claude-named models must never take a slot automatically: {mapping:?}"
    );
    assert!(
        !mapping
            .values()
            .any(|target| target == "gpt-6.1-sol" || target == "kimi-k3.1-pro"),
        "models past the 5-slot cap are omitted: {mapping:?}"
    );
}

#[test]
fn desktop_slot_mapping_without_default_fills_sonnet_like_any_other_slot() {
    let _env = test_env("http://127.0.0.1:1");
    let bridge = Bridge::new(Mode::Desktop, 7645, "tok".to_string(), Default::default())
        .expect("desktop bridge");
    let catalog = make_catalog(&[("m1", true), ("m2", true), ("m3", true)], None);

    let mapping = bridge.desktop_route_mapping_sync(&catalog);
    assert_eq!(
        mapping.get("claude-fable-5").map(String::as_str),
        Some("m1")
    );
    assert_eq!(mapping.get("claude-opus-5").map(String::as_str), Some("m2"));
    assert_eq!(
        mapping.get("claude-sonnet-5").map(String::as_str),
        Some("m3")
    );
    assert_eq!(mapping.len(), 3);
}

#[test]
fn desktop_slot_mapping_overrides_win_and_invalid_entries_are_ignored() {
    let _env = test_env("http://127.0.0.1:1");
    let mut overrides = std::collections::BTreeMap::new();
    overrides.insert("claude-opus-5".to_string(), "kimi-k2.7".to_string());
    overrides.insert("not-a-slot".to_string(), "minimax-m4".to_string());
    overrides.insert("claude-fable-5".to_string(), "missing-model".to_string());
    overrides.insert(
        "claude-sonnet-4-6".to_string(),
        "unusable-model".to_string(),
    );
    let bridge =
        Bridge::new(Mode::Desktop, 7645, "tok".to_string(), overrides).expect("desktop bridge");
    let catalog = make_catalog(
        &[
            ("deepseek-default", true),
            ("unusable-model", false),
            ("minimax-m4", true),
            ("glm-5.4", true),
            ("qwen4-max", true),
            ("kimi-k2.7", true),
        ],
        Some("deepseek-default"),
    );

    let mapping = bridge.desktop_route_mapping_sync(&catalog);
    assert_eq!(
        mapping.get("claude-sonnet-5").map(String::as_str),
        Some("deepseek-default")
    );
    assert_eq!(
        mapping.get("claude-opus-5").map(String::as_str),
        Some("kimi-k2.7"),
        "valid override must win"
    );
    assert_eq!(
        mapping.get("claude-fable-5").map(String::as_str),
        Some("minimax-m4"),
        "invalid override target must be ignored so the slot fills normally"
    );
    assert_eq!(
        mapping.get("claude-haiku-4-5-20251001").map(String::as_str),
        Some("glm-5.4")
    );
    assert_eq!(
        mapping.get("claude-sonnet-4-6").map(String::as_str),
        Some("qwen4-max"),
        "unusable override target must be ignored"
    );
    assert!(
        !mapping.contains_key("not-a-slot"),
        "non-slot override key must be ignored"
    );
}

#[test]
fn desktop_slot_mapping_sticky_persists_across_reorders_and_refills_disappeared_targets() {
    let env = test_env("http://127.0.0.1:1");
    let sticky_path = env._config.path().join("claude-desktop-routes.json");

    let initial_catalog = make_catalog(
        &[
            ("default-a", true),
            ("m1", true),
            ("m2", true),
            ("m3", true),
            ("m4", true),
            ("m5", true),
        ],
        Some("default-a"),
    );

    let bridge1 =
        Bridge::new(Mode::Desktop, 7645, "tok".to_string(), Default::default()).expect("bridge 1");
    let first = bridge1.desktop_route_mapping_sync(&initial_catalog);
    assert_eq!(
        first.get("claude-sonnet-5").map(String::as_str),
        Some("default-a")
    );
    assert_eq!(first.get("claude-fable-5").map(String::as_str), Some("m1"));
    assert_eq!(first.get("claude-opus-5").map(String::as_str), Some("m2"));
    assert_eq!(
        first.get("claude-haiku-4-5-20251001").map(String::as_str),
        Some("m3")
    );
    assert_eq!(
        first.get("claude-sonnet-4-6").map(String::as_str),
        Some("m4")
    );

    // Persisted JSON has version 1 and excludes claude-sonnet-5.
    let persisted: Value =
        serde_json::from_str(&std::fs::read_to_string(&sticky_path).expect("sticky file"))
            .expect("sticky json");
    assert_eq!(persisted["version"], 1);
    assert!(persisted["routes"].get("claude-sonnet-5").is_none());
    assert_eq!(persisted["routes"]["claude-fable-5"], "m1");
    assert_eq!(persisted["routes"]["claude-opus-5"], "m2");

    // Reload into a fresh Bridge: reorder catalog, prepend new model, and change default.
    let reordered_catalog = make_catalog(
        &[
            ("default-b", true),
            ("new-top", true),
            ("m4", true),
            ("m3", true),
            ("m2", true),
            ("m1", true),
        ],
        Some("default-b"),
    );
    let bridge2 =
        Bridge::new(Mode::Desktop, 7645, "tok".to_string(), Default::default()).expect("bridge 2");
    let after_reorder = bridge2.desktop_route_mapping_sync(&reordered_catalog);
    assert_eq!(
        after_reorder.get("claude-sonnet-5").map(String::as_str),
        Some("default-b"),
        "claude-sonnet-5 always follows the account default"
    );
    assert_eq!(
        after_reorder.get("claude-fable-5").map(String::as_str),
        Some("m1")
    );
    assert_eq!(
        after_reorder.get("claude-opus-5").map(String::as_str),
        Some("m2")
    );
    assert_eq!(
        after_reorder
            .get("claude-haiku-4-5-20251001")
            .map(String::as_str),
        Some("m3")
    );
    assert_eq!(
        after_reorder.get("claude-sonnet-4-6").map(String::as_str),
        Some("m4")
    );

    // When m2 disappears, only claude-opus-5 refills from the top unused non-Claude candidate.
    let removed_catalog = make_catalog(
        &[
            ("default-b", true),
            ("new-top", true),
            ("m4", true),
            ("m3", true),
            ("m1", true),
        ],
        Some("default-b"),
    );
    let after_removal = bridge2.desktop_route_mapping_sync(&removed_catalog);
    assert_eq!(
        after_removal.get("claude-fable-5").map(String::as_str),
        Some("m1")
    );
    assert_eq!(
        after_removal.get("claude-opus-5").map(String::as_str),
        Some("new-top"),
        "vacated slot refills with the first unused non-Claude model"
    );
    assert_eq!(
        after_removal
            .get("claude-haiku-4-5-20251001")
            .map(String::as_str),
        Some("m3")
    );
    assert_eq!(
        after_removal.get("claude-sonnet-4-6").map(String::as_str),
        Some("m4")
    );

    let updated: Value =
        serde_json::from_str(&std::fs::read_to_string(&sticky_path).expect("sticky file"))
            .expect("sticky json");
    assert_eq!(updated["routes"]["claude-opus-5"], "new-top");

    // A transient empty catalog must not wipe persisted sticky assignments.
    let empty_catalog = make_catalog(&[], None);
    assert!(
        bridge2
            .desktop_route_mapping_sync(&empty_catalog)
            .is_empty()
    );
    let still_persisted: Value =
        serde_json::from_str(&std::fs::read_to_string(&sticky_path).expect("sticky file"))
            .expect("sticky json");
    assert_eq!(still_persisted["routes"]["claude-opus-5"], "new-top");
    assert_eq!(
        bridge2.sticky_slot_target("claude-opus-5").as_deref(),
        Some("new-top")
    );
}
