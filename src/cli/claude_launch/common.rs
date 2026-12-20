//! Plumbing shared by the Claude Code and Claude Desktop launches.
//!
//! Both modes need the same three things before they can point a client at the
//! local bridge: a running daemon that serves the bridge, a Rayu account
//! credential, and the bridge's model catalog. Everything here is deliberately
//! free of launch-specific policy so `code.rs` and `desktop.rs` stay readable.

use anyhow::{Context, Result, bail};
use serde::Deserialize;
use std::io::{self, IsTerminal, Write};
use std::path::Path;
use std::time::{Duration, Instant};

use crate::cli::provider_init::ProviderChoice;
use crate::product::Product;

/// Ceiling for one bridge health probe.
const PROBE_TIMEOUT: Duration = Duration::from_secs(2);

/// How long the daemon gets to start serving the bridge before we give up.
const BRIDGE_READY_DEADLINE: Duration = Duration::from_secs(10);

/// Ceiling for the model-catalog request.
const MODEL_FETCH_TIMEOUT: Duration = Duration::from_secs(5);

/// `/v1/models` response served by the daemon bridge.
#[derive(Debug, Clone, Default, Deserialize)]
pub(crate) struct BridgeModels {
    #[serde(default)]
    pub(crate) data: Vec<BridgeModel>,
    /// Rayu's own default model for this account, if the catalog advertises one.
    #[serde(default)]
    pub(crate) rayu_default_model: Option<String>,
    /// Admin-configured default subagent model eligible for this account, if set.
    #[serde(default)]
    pub(crate) rayu_default_subagent_model: Option<String>,
    /// Family slots used by Claude Code's `opus` / `sonnet` / `haiku` aliases.
    #[serde(default)]
    pub(crate) rayu_tiers: BridgeTiers,
}

impl BridgeModels {
    pub(crate) fn get(&self, id: &str) -> Option<&BridgeModel> {
        self.data.iter().find(|model| model.id == id)
    }

    pub(crate) fn first_id(&self) -> Option<&str> {
        self.data.first().map(|model| model.id.as_str())
    }

    /// A short, comma-separated sample of usable ids for error messages.
    pub(crate) fn sample_ids(&self, limit: usize) -> String {
        self.data
            .iter()
            .take(limit)
            .map(|model| model.id.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    }

    /// Rows whose id can be handed to Claude Code as a model name.
    ///
    /// The catalog is remote input: an empty, flag-shaped, or control-character
    /// id would be dropped by the picker at best and parsed as an argument at
    /// worst, so it never leaves this process.
    pub(crate) fn models_with_usable_ids(&self) -> Vec<&BridgeModel> {
        self.data
            .iter()
            .filter(|model| {
                let id = model.id.trim();
                !id.is_empty() && !id.starts_with('-') && !id.chars().any(char::is_control)
            })
            .collect()
    }
}

/// One usable model in the bridge catalog.
#[derive(Debug, Clone, Default, Deserialize)]
pub(crate) struct BridgeModel {
    pub(crate) id: String,
    #[serde(default)]
    pub(crate) display_name: Option<String>,
    #[serde(default)]
    pub(crate) max_input_tokens: Option<u64>,
    #[serde(default)]
    pub(crate) max_tokens: Option<u64>,
}

/// Tier defaults advertised alongside the catalog.
#[derive(Debug, Clone, Default, Deserialize)]
pub(crate) struct BridgeTiers {
    #[serde(default)]
    pub(crate) opus: Option<String>,
    #[serde(default)]
    pub(crate) sonnet: Option<String>,
    #[serde(default)]
    pub(crate) haiku: Option<String>,
}

/// Parse a `/v1/models` body.
pub(crate) fn parse_bridge_models(body: &str) -> Result<BridgeModels> {
    serde_json::from_str(body).context("decode the bridge model catalog")
}

/// Make sure the shared daemon is up and its bridge answers on `base_url`.
///
/// `spawn_server` is already a no-op when a daemon is listening, so it is the
/// single place that knows how to start (or reattach to) the shared daemon.
pub(crate) async fn ensure_daemon_and_bridge(base_url: &str) -> Result<()> {
    let bridge = &crate::config::config().claude_bridge;
    if !bridge.enabled {
        bail!(
            "the Claude bridge is disabled in config. Set `[claude_bridge] enabled = true` in ~/.rayu/config.toml, then retry."
        );
    }

    match probe_ready(base_url).await {
        Ok(()) => return Ok(()),
        Err(error) if is_product_mismatch_error(&error) => {
            bail!(
                "{error}.\n\
                 Stop the conflicting isolated daemon (`rayu --product vscode server stop --force` or `rayu --product desktop server stop --force`) or unset RAYU_PRODUCT, then retry."
            );
        }
        Err(_not_ready_yet) => {}
    }

    crate::cli::dispatch::spawn_server(&ProviderChoice::Auto, None, None)
        .await
        .context("start the Rayu daemon")?;

    let deadline = Instant::now() + BRIDGE_READY_DEADLINE;
    loop {
        let last_error = match probe_ready(base_url).await {
            Ok(()) => return Ok(()),
            Err(error) => error,
        };
        if Instant::now() >= deadline {
            bail!(
                "the Rayu daemon is running but its Claude bridge at {base_url} did not answer within {}s ({last_error}).\n\
                 Check that `[claude_bridge]` is enabled and its `port`/`desktop_port` are free in ~/.rayu/config.toml, then restart the daemon (`rayu server stop`) and retry.",
                BRIDGE_READY_DEADLINE.as_secs(),
            );
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

fn is_product_mismatch_error(error: &str) -> bool {
    error.contains("another Rayu daemon (product=")
}

/// One bridge health check. The bridge is loopback-only, so a failure here is
/// either "not started yet" or "another process owns the port".
async fn probe_ready(base_url: &str) -> std::result::Result<(), String> {
    crate::claude_bridge::probe(base_url, PROBE_TIMEOUT)
        .await
        .map_err(|error| error.to_string())
}

/// The launch flows cannot work without a Rayu account or API key.
pub(crate) fn require_rayu_credentials() -> Result<()> {
    if crate::rayu::has_credentials() {
        return Ok(());
    }
    bail!("Sign in with `rayu login` or set RAYU_API_KEY")
}

/// Load (or create) the loopback bridge token.
pub(crate) fn bridge_token() -> Result<String> {
    crate::claude_bridge::load_or_create_token().context("create the Claude bridge token")
}

/// Fetch the usable model catalog from the bridge.
///
/// No proxy: the bridge only ever listens on loopback, and a corporate proxy
/// must never see this request or its bearer token.
pub(crate) async fn fetch_bridge_models(base_url: &str, token: &str) -> Result<BridgeModels> {
    let url = format!("{}/v1/models", base_url.trim_end_matches('/'));
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(MODEL_FETCH_TIMEOUT)
        .build()
        .context("build the bridge HTTP client")?;
    let response = client
        .get(&url)
        .header(reqwest::header::AUTHORIZATION, format!("Bearer {token}"))
        .send()
        .await
        .with_context(|| format!("query the Rayu bridge at {url}"))?;

    let status = response.status();
    let body = response
        .text()
        .await
        .context("read the bridge model catalog")?;
    if !status.is_success() {
        let cli_product = Product::current();
        let cli_has_credentials = crate::rayu::has_credentials();
        let cli_session_path = crate::rayu::session_path();
        let conflicting_products = if is_bridge_missing_credentials_401(status, &body)
            && cli_has_credentials
            && cli_product == Product::Cli
        {
            live_isolated_product_daemons()
        } else {
            Vec::new()
        };
        bail!(
            "{}",
            format_bridge_models_error(
                &url,
                status,
                &body,
                cli_product,
                cli_has_credentials,
                &cli_session_path,
                &conflicting_products,
            )
        );
    }
    parse_bridge_models(&body).with_context(|| format!("read the model catalog from {url}"))
}

fn is_bridge_missing_credentials_401(status: reqwest::StatusCode, body: &str) -> bool {
    status == reqwest::StatusCode::UNAUTHORIZED && body.contains("No Rayu credentials")
}

fn live_isolated_product_daemons() -> Vec<Product> {
    [Product::Vscode, Product::Desktop]
        .into_iter()
        .filter(|product| crate::storage::product_socket_for(*product).is_some())
        .collect()
}

fn format_bridge_models_error(
    url: &str,
    status: reqwest::StatusCode,
    body: &str,
    cli_product: Product,
    cli_has_credentials: bool,
    cli_session_path: &Path,
    conflicting_products: &[Product],
) -> String {
    if is_bridge_missing_credentials_401(status, body) && cli_has_credentials {
        if cli_product != Product::Cli {
            return format!(
                "the Rayu bridge at {url} reported no credentials even though `{}` credentials exist at {}.\n\
                 `RAYU_PRODUCT={}` is set in this shell, while the shared Claude bridge reads `cli` credentials (~/.rayu/rayu-auth.json).\n\
                 Unset RAYU_PRODUCT and sign in with `rayu login`, then retry.",
                cli_product.as_str(),
                cli_session_path.display(),
                cli_product.as_str(),
            );
        }

        let stop_commands = if conflicting_products.is_empty() {
            "`rayu --product vscode server stop --force` and `rayu --product desktop server stop --force`"
                .to_string()
        } else {
            conflicting_products
                .iter()
                .map(|product| format!("`rayu --product {} server stop --force`", product.as_str()))
                .collect::<Vec<_>>()
                .join(" and ")
        };
        let detected = if conflicting_products.is_empty() {
            "a product-isolated Rayu daemon (for example an older VS Code or Desktop daemon)"
                .to_string()
        } else {
            let names = conflicting_products
                .iter()
                .map(|product| product.as_str())
                .collect::<Vec<_>>()
                .join("/");
            format!("an older product-isolated Rayu daemon ({names})")
        };
        return format!(
            "the Rayu bridge at {url} reported no credentials even though CLI credentials exist at {}.\n\
             This usually means {detected} is holding the Claude bridge port and reading its own per-product auth file (~/.rayu/auth/<product>.json) instead of rayu-auth.json.\n\
             Run {stop_commands} (or restart VS Code / RayuCode Desktop after updating), then retry.",
            cli_session_path.display(),
        );
    }

    format!(
        "the Rayu bridge at {url} returned HTTP {status}: {}",
        truncate(body, 300)
    )
}

fn truncate(body: &str, limit: usize) -> String {
    let trimmed = body.trim();
    match trimmed.char_indices().nth(limit) {
        Some((index, _)) => format!("{}…", &trimmed[..index]),
        None => trimmed.to_string(),
    }
}

/// Ask for confirmation before an interactive-only side effect.
///
/// Headless callers must opt in with `--yes`; a prompt nobody can answer is an
/// error, not a default.
pub(crate) fn confirm(prompt: &str, yes: bool, interactive: bool) -> Result<bool> {
    if yes {
        return Ok(true);
    }
    if !interactive {
        bail!("{prompt} (non-interactive: re-run with --yes to confirm)");
    }
    let mut stderr = io::stderr();
    write!(stderr, "{prompt} [y/N] ")?;
    stderr.flush()?;
    let mut input = String::new();
    io::stdin().read_line(&mut input)?;
    Ok(matches!(
        input.trim().to_ascii_lowercase().as_str(),
        "y" | "yes"
    ))
}

/// Interactive means both ends of the terminal are real: a prompt answered from
/// a pipe, or output redirected to a log, is not a conversation.
pub(crate) fn is_interactive() -> bool {
    io::stdin().is_terminal() && io::stdout().is_terminal()
}

#[cfg(test)]
mod tests {
    use super::*;

    const CATALOG: &str = r#"{
        "data": [
            {"id": "rayu-sonnet-4-6", "type": "model", "display_name": "Sonnet 4.6", "created_at": "2026-01-01T00:00:00Z", "max_input_tokens": 200000, "max_tokens": 64000},
            {"id": "rayu-opus-4-6", "type": "model", "display_name": "Opus 4.6"}
        ],
        "has_more": false,
        "first_id": "rayu-sonnet-4-6",
        "last_id": "rayu-opus-4-6",
        "rayu_default_model": "rayu-sonnet-4-6",
        "rayu_default_subagent_model": "rayu-haiku-4-6",
        "rayu_tiers": {"opus": "rayu-opus-4-6", "sonnet": "rayu-sonnet-4-6", "haiku": null}
    }"#;

    #[test]
    fn parses_catalog_shape_and_limits() {
        let models = parse_bridge_models(CATALOG).expect("catalog parses");
        assert_eq!(models.data.len(), 2);
        assert_eq!(
            models.rayu_default_model.as_deref(),
            Some("rayu-sonnet-4-6")
        );
        assert_eq!(
            models.rayu_default_subagent_model.as_deref(),
            Some("rayu-haiku-4-6")
        );
        assert_eq!(models.rayu_tiers.opus.as_deref(), Some("rayu-opus-4-6"));
        assert_eq!(models.rayu_tiers.haiku, None);

        let row = models.get("rayu-sonnet-4-6").expect("first row");
        assert_eq!(row.max_input_tokens, Some(200_000));
        assert_eq!(row.max_tokens, Some(64_000));
        assert!(models.get("missing").is_none());
        assert_eq!(models.first_id(), Some("rayu-sonnet-4-6"));
        assert_eq!(models.sample_ids(1), "rayu-sonnet-4-6");
    }

    #[test]
    fn tolerates_missing_optional_fields() {
        let models = parse_bridge_models(r#"{"data":[{"id":"only-id"}]}"#).expect("minimal");
        assert!(models.rayu_default_model.is_none());
        assert!(models.rayu_default_subagent_model.is_none());
        assert!(models.rayu_tiers.opus.is_none());
        assert!(models.data[0].max_tokens.is_none());
    }

    #[test]
    fn empty_catalog_is_not_an_error_here() {
        let models = parse_bridge_models(r#"{"data":[]}"#).expect("empty");
        assert!(models.first_id().is_none());
        assert!(models.sample_ids(3).is_empty());
    }

    #[test]
    fn rejects_non_json_catalog() {
        assert!(parse_bridge_models("<html>").is_err());
    }

    #[test]
    fn truncate_keeps_char_boundaries() {
        let body = "é".repeat(400);
        let cut = truncate(&body, 10);
        assert!(cut.ends_with('…'));
        assert_eq!(cut.chars().count(), 11);
        assert_eq!(truncate("short", 10), "short");
    }

    #[test]
    fn confirm_honors_yes_and_rejects_headless_prompts() {
        assert!(confirm("Install?", true, false).unwrap());
        let error = confirm("Install?", false, false).unwrap_err().to_string();
        assert!(error.contains("--yes"), "{error}");
    }

    #[test]
    fn format_bridge_models_error_explains_isolated_daemon_401_mismatch() {
        let body = r#"{"error":{"message":"Rayu catalog unavailable: No Rayu credentials: sign in with /login or set RAYU_API_KEY","type":"authentication_error"},"type":"error"}"#;
        let path = Path::new("/home/user/.rayu/rayu-auth.json");

        let with_vscode = format_bridge_models_error(
            "http://127.0.0.1:7644/v1/models",
            reqwest::StatusCode::UNAUTHORIZED,
            body,
            Product::Cli,
            true,
            path,
            &[Product::Vscode],
        );
        assert!(with_vscode.contains("rayu-auth.json"), "{with_vscode}");
        assert!(
            with_vscode.contains("rayu --product vscode server stop --force"),
            "{with_vscode}"
        );

        let without_registered = format_bridge_models_error(
            "http://127.0.0.1:7644/v1/models",
            reqwest::StatusCode::UNAUTHORIZED,
            body,
            Product::Cli,
            true,
            path,
            &[],
        );
        assert!(
            without_registered.contains("rayu --product vscode server stop --force"),
            "{without_registered}"
        );
        assert!(
            without_registered.contains("rayu --product desktop server stop --force"),
            "{without_registered}"
        );

        let shell_override = format_bridge_models_error(
            "http://127.0.0.1:7644/v1/models",
            reqwest::StatusCode::UNAUTHORIZED,
            body,
            Product::Vscode,
            true,
            Path::new("/home/user/.rayu/auth/vscode.json"),
            &[],
        );
        assert!(
            shell_override.contains("Unset RAYU_PRODUCT"),
            "{shell_override}"
        );

        let bad_token = format_bridge_models_error(
            "http://127.0.0.1:7644/v1/models",
            reqwest::StatusCode::UNAUTHORIZED,
            r#"{"error":{"message":"invalid x-api-key","type":"authentication_error"}}"#,
            Product::Cli,
            true,
            path,
            &[Product::Vscode],
        );
        assert!(
            bad_token.contains("returned HTTP 401 Unauthorized"),
            "{bad_token}"
        );
    }
}
