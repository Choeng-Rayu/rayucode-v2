//! Shared contract for the loopback "Claude bridge".
//!
//! `rayu --claude-code` and `rayu --claude-app` point Claude Code / Claude
//! Desktop at an Anthropic-compatible endpoint served INSIDE this daemon. Both
//! listeners bind 127.0.0.1 only and are reachable by ANY local process, so the
//! token in [`token_path`] is the only thing that authorizes a request.
//!
//! This module owns the pieces both sides of the bridge must agree on: the
//! health endpoint a launcher probes before trusting an existing listener, the
//! loopback base URLs, the bridge token, and the fixed Claude Desktop route
//! slots.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};

mod desktop_targets;
pub use desktop_targets::{
    DEFAULT_DESKTOP_PORT, DESKTOP_PROFILE_ID, DESKTOP_PROFILE_NAME, DesktopOs, DesktopTargets,
    DesktopThirdParty, desktop_targets_for, desktop_targets_use_bridge,
    is_windows_msix_claude_family, local_app_data, loopback_port, strip_utf8_bom,
};

/// Unauthenticated liveness endpoint. A listener that does not answer this
/// with 204 + [`HEALTH_HEADER`] is not a Rayu bridge, so launchers must not
/// hand their token (or traffic) to it.
pub const HEALTH_PATH: &str = "/_rayu/claude-bridge/health";

/// Header marking a response as coming from the Rayu Claude bridge.
pub const HEALTH_HEADER: &str = "x-rayu-claude-bridge";

/// Header advertising which Rayu product credential scope (`cli`, `vscode`, or
/// `desktop`) the bridge listener reads from.
pub const HEALTH_PRODUCT_HEADER: &str = "x-rayu-claude-bridge-product";

const HEALTH_HEADER_VALUE: &str = "1";

const TOKEN_FILE: &str = "claude-bridge.token";
const TOKEN_HEX_LEN: usize = 64;

/// Path of the shared bridge token.
pub fn token_path() -> PathBuf {
    crate::rayu::config_dir().join(TOKEN_FILE)
}

/// The bridge token, creating it on first use.
///
/// 64 lowercase hex characters from the OS CSPRNG, written atomically (temp
/// file + rename) with 0600 so another local user can never read it. An
/// existing token that still has the expected shape is reused, which is what
/// lets a newly launched CLI attach to a bridge the daemon created earlier.
pub fn load_or_create_token() -> Result<String> {
    let path = token_path();
    if let Some(existing) = read_valid_token(&path) {
        return Ok(existing);
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("create bridge token dir {}", parent.display()))?;
    }
    let token = new_token();
    write_token_atomically(&path, &token)?;
    Ok(token)
}

fn new_token() -> String {
    let bytes: [u8; 32] = rand::random();
    let mut token = String::with_capacity(TOKEN_HEX_LEN);
    for byte in bytes {
        token.push_str(&format!("{byte:02x}"));
    }
    token
}

fn read_valid_token(path: &Path) -> Option<String> {
    let contents = std::fs::read_to_string(path).ok()?;
    let trimmed = contents.trim();
    is_valid_token(trimmed).then(|| trimmed.to_string())
}

fn is_valid_token(token: &str) -> bool {
    token.len() == TOKEN_HEX_LEN
        && token
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn write_token_atomically(path: &Path, token: &str) -> Result<()> {
    let parent = path
        .parent()
        .context("bridge token path has no parent directory")?;
    // The temp file must live in the same directory: rename is only atomic
    // within one filesystem, and the config dir may be a different mount.
    // A pid is not enough: two threads in one process (or a reused pid) must not
    // race on the same temp name, or one rename could install a token the other
    // process never learned.
    let nonce: u64 = rand::random();
    let temp = parent.join(format!(
        ".{TOKEN_FILE}.{}.{nonce:016x}.tmp",
        std::process::id()
    ));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let result = (|| -> Result<()> {
        let mut file = options
            .open(&temp)
            .with_context(|| format!("create bridge token temp {}", temp.display()))?;
        file.write_all(token.as_bytes())?;
        file.write_all(b"\n")?;
        file.sync_all()?;
        drop(file);
        // Set permissions before the rename so the token is never briefly
        // world-readable under its final name.
        crate::platform::set_permissions_owner_only(&temp)?;
        std::fs::rename(&temp, path)
            .with_context(|| format!("install bridge token {}", path.display()))?;
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    result
}

/// Loopback base URL of the Claude Code bridge listener.
pub fn code_base_url(port: u16) -> String {
    format!("http://127.0.0.1:{port}")
}

/// Loopback base URL of the Claude Desktop bridge listener.
pub fn desktop_base_url(port: u16) -> String {
    format!("http://127.0.0.1:{port}")
}

/// Verify that `base_url` is served by a Rayu Claude bridge matching the
/// current process's product credential scope.
///
/// Proxies are disabled: a localhost health check must never travel through an
/// `HTTP_PROXY` that would answer for the loopback port.
pub async fn probe(base_url: &str, timeout: Duration) -> Result<()> {
    probe_for_product(
        base_url,
        timeout,
        rayucode_core::product::Product::current(),
    )
    .await
}

/// Verify that `base_url` is served by a Rayu Claude bridge whose advertised
/// credential scope matches `expected` (when the bridge advertises one; older
/// bridges without [`HEALTH_PRODUCT_HEADER`] remain accepted).
pub async fn probe_for_product(
    base_url: &str,
    timeout: Duration,
    expected: rayucode_core::product::Product,
) -> Result<()> {
    let url = format!("{}{HEALTH_PATH}", base_url.trim_end_matches('/'));
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(timeout)
        .build()
        .context("build bridge probe client")?;
    let response = client
        .get(&url)
        .send()
        .await
        .context("connect to Claude bridge")?;
    let served_by_bridge = response.status() == reqwest::StatusCode::NO_CONTENT
        && header_str(response.headers(), HEALTH_HEADER) == Some(HEALTH_HEADER_VALUE);
    if !served_by_bridge {
        let authority = authority_of(&url, base_url);
        bail!("another service is using {authority}");
    }
    if let Some(advertised) = header_str(response.headers(), HEALTH_PRODUCT_HEADER)
        .and_then(rayucode_core::product::Product::parse)
        && advertised != expected
    {
        let authority = authority_of(&url, base_url);
        bail!(
            "another Rayu daemon (product={}) is using {authority}, but this command expects product={}",
            advertised.as_str(),
            expected.as_str()
        );
    }
    Ok(())
}

fn header_str<'a>(headers: &'a reqwest::header::HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|value| value.to_str().ok())
}

fn authority_of(url: &str, fallback: &str) -> String {
    reqwest::Url::parse(url)
        .ok()
        .and_then(|parsed| {
            parsed
                .host_str()
                .map(|host| format!("{host}:{}", parsed.port_or_known_default().unwrap_or(0)))
        })
        .unwrap_or_else(|| fallback.to_string())
}

/// One fixed Claude Desktop route slot.
///
/// Claude Desktop only accepts its known model ids, so Rayu maps each slot to
/// a Rayu model and advertises the Rayu label as the display name.
pub struct DesktopRoute {
    /// Route id Claude Desktop sends as `model`.
    pub id: &'static str,
    /// Human name for the slot.
    pub display_name: &'static str,
    /// Anthropic family the slot belongs to.
    pub family: &'static str,
    /// Fabrication timestamp required by the Models API shape.
    pub created_at: &'static str,
    /// Whether the slot is the family's default.
    pub family_default: bool,
}

/// The five Desktop route slots, in Claude's preferred order.
///
/// Mirror of Ollama's `claudeDesktopModelSlots`: Desktop's picker is keyed by
/// these ids, not by Rayu model ids, so the route set is fixed rather than
/// derived from the catalog.
pub const DESKTOP_ROUTES: [DesktopRoute; 5] = [
    DesktopRoute {
        id: "claude-fable-5",
        display_name: "Fable 5",
        family: "fable",
        created_at: "2026-06-09T00:00:00Z",
        family_default: true,
    },
    DesktopRoute {
        id: "claude-opus-5",
        display_name: "Opus 5",
        family: "opus",
        created_at: "2026-07-24T00:00:00Z",
        family_default: true,
    },
    DesktopRoute {
        id: "claude-sonnet-5",
        display_name: "Sonnet 5",
        family: "sonnet",
        created_at: "2026-06-30T00:00:00Z",
        family_default: true,
    },
    DesktopRoute {
        id: "claude-haiku-4-5-20251001",
        display_name: "Haiku 4.5",
        family: "haiku",
        created_at: "2025-10-01T00:00:00Z",
        family_default: true,
    },
    DesktopRoute {
        id: "claude-sonnet-4-6",
        display_name: "Sonnet 4.6",
        family: "sonnet",
        created_at: "2025-11-18T00:00:00Z",
        family_default: false,
    },
];

/// Whether Claude Desktop accepts `id` as an Anthropic model route.
///
/// Mirrors Claude Desktop's `isLikelyAnthropicModelId` check: Desktop warns and
/// refuses to expose any `inferenceModels` entry whose route id does not look
/// like a Claude model, even when `behavesAs` is set. Every accepted Rayu id
/// contains `claude` (case-insensitively), while every non-Claude vendor id
/// (DeepSeek, MiniMax, GLM, GPT, Kimi, Mistral, Qwen, ...) does not and must
/// sit behind one of [`DESKTOP_ROUTES`].
pub fn desktop_accepts_model_id(id: &str) -> bool {
    id.to_ascii_lowercase().contains("claude")
}

#[cfg(test)]
mod tests {
    use super::*;

    struct EnvGuard {
        saved: Vec<(&'static str, Option<std::ffi::OsString>)>,
    }

    impl EnvGuard {
        fn new(keys: &[&'static str]) -> Self {
            Self {
                saved: keys
                    .iter()
                    .map(|key| (*key, std::env::var_os(key)))
                    .collect(),
            }
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            for (key, value) in &self.saved {
                // SAFETY: test-only env mutation, serialized by lock_test_env.
                unsafe {
                    match value {
                        Some(value) => std::env::set_var(key, value),
                        None => std::env::remove_var(key),
                    }
                }
            }
        }
    }

    fn isolated_env() -> (
        tempfile::TempDir,
        EnvGuard,
        std::sync::MutexGuard<'static, ()>,
    ) {
        let lock = crate::storage::lock_test_env();
        let dir = tempfile::tempdir().expect("tempdir");
        let guard = EnvGuard::new(&["RAYU_AUTH_CONFIG_DIR", "RAYU_CONFIG_DIR", "RAYU_HOME"]);
        // SAFETY: test-only env mutation, serialized by lock_test_env.
        unsafe {
            std::env::set_var("RAYU_AUTH_CONFIG_DIR", dir.path());
            std::env::set_var("RAYU_CONFIG_DIR", dir.path());
            std::env::remove_var("RAYU_HOME");
        }
        (dir, guard, lock)
    }

    #[test]
    fn token_is_created_once_reused_and_owner_only() {
        let (_dir, _guard, _lock) = isolated_env();
        let first = load_or_create_token().expect("create token");
        assert_eq!(first.len(), TOKEN_HEX_LEN);
        assert!(
            is_valid_token(&first),
            "token must be 64 lowercase hex: {first}"
        );

        let second = load_or_create_token().expect("reuse token");
        assert_eq!(first, second, "an existing valid token must be reused");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(token_path())
                .expect("token metadata")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600, "bridge token must be owner-only");
        }
    }

    #[test]
    fn malformed_token_is_replaced() {
        let (_dir, _guard, _lock) = isolated_env();
        let path = token_path();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "not-a-token\n").unwrap();
        let token = load_or_create_token().expect("replace token");
        assert!(is_valid_token(&token));
        assert_ne!(token, "not-a-token");
    }

    #[tokio::test]
    async fn probe_accepts_a_bridge_health_response() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            use std::io::{Read, Write};
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0u8; 2048];
            let _ = stream.read(&mut request);
            let _ = write!(
                stream,
                "HTTP/1.1 204 No Content\r\n{HEALTH_HEADER}: 1\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
            let _ = stream.flush();
        });
        probe(&format!("http://{addr}"), Duration::from_secs(2))
            .await
            .expect("bridge health must pass");
        server.join().expect("mock bridge thread");
    }

    #[tokio::test]
    async fn probe_rejects_another_service_on_the_port() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            use std::io::{Read, Write};
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0u8; 2048];
            let _ = stream.read(&mut request);
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok"
            );
            let _ = stream.flush();
        });
        let error = probe(&format!("http://{addr}"), Duration::from_secs(2))
            .await
            .expect_err("a foreign listener must be rejected");
        assert!(
            error.to_string().contains("another service is using"),
            "{error}"
        );
        assert!(error.to_string().contains(&addr.to_string()), "{error}");
        server.join().expect("mock service thread");
    }

    #[tokio::test]
    async fn probe_for_product_accepts_matching_and_rejects_mismatched_product() {
        use rayucode_core::product::Product;

        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            use std::io::{Read, Write};
            for product in ["cli", "vscode"] {
                let (mut stream, _) = listener.accept().unwrap();
                let mut request = [0u8; 2048];
                let _ = stream.read(&mut request);
                let _ = write!(
                    stream,
                    "HTTP/1.1 204 No Content\r\n{HEALTH_HEADER}: 1\r\n{HEALTH_PRODUCT_HEADER}: {product}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                );
                let _ = stream.flush();
            }
        });

        probe_for_product(
            &format!("http://{addr}"),
            Duration::from_secs(2),
            Product::Cli,
        )
        .await
        .expect("matching product header must pass");

        let error = probe_for_product(
            &format!("http://{addr}"),
            Duration::from_secs(2),
            Product::Cli,
        )
        .await
        .expect_err("mismatched product header must be rejected");
        assert!(
            error.to_string().contains("product=vscode"),
            "unexpected error: {error}"
        );
        assert!(
            error.to_string().contains("product=cli"),
            "unexpected error: {error}"
        );

        server.join().expect("mock bridge thread");
    }

    #[test]
    fn desktop_route_slots_match_claude_desktop() {
        assert_eq!(DESKTOP_ROUTES.len(), 5);
        assert_eq!(DESKTOP_ROUTES[0].id, "claude-fable-5");
        assert_eq!(DESKTOP_ROUTES[2].id, "claude-sonnet-5");
        assert_eq!(DESKTOP_ROUTES[3].id, "claude-haiku-4-5-20251001");
    }

    #[test]
    fn desktop_accepts_model_id_matches_desktop_validator() {
        for accepted in [
            "claude-sonnet-5",
            "claude-sonnet-5.5",
            "claude-haiku-5.5",
            "claude-opus-5.5",
            "us.anthropic.claude-sonnet-4-6",
            "us.anthropic.claude-opus-4-6",
            "CLAUDE-OPUS-5",
        ] {
            assert!(
                desktop_accepts_model_id(accepted),
                "expected Desktop to accept {accepted}"
            );
        }
        for blocked in [
            "deepseek-v4.1-flash-1017-cloud",
            "minimax-m4",
            "glm-5.3-flash-cloud",
            "minimax-m3.1-flash-cloud",
            "gpt-6-luna",
            "mistral-large-4-cloud",
            "qwen3.8-flash",
            "deepseek-v4.1-flash-cloud",
            "glm-5.3-cloud",
            "minimax-m3",
            "kimi-k2.7",
            "",
        ] {
            assert!(
                !desktop_accepts_model_id(blocked),
                "expected Desktop to reject {blocked}"
            );
        }
    }
}
