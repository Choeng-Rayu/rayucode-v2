//! Rayu (RayuCode) account authentication for rayu.
//!
//! Replaces the legacy subscription machinery. Two alternative credentials
//! unlock the hosted gateway:
//! - an account session (`~/.rayu/rayu-auth.json`, shared byte-for-byte with
//!   rayu-cli) obtained through the loopback browser login and renewed via
//!   `POST {api}/cli/refresh`;
//! - a `RAYU_API_KEY` (`rayu_sk_live_…`) for key-only users.
//!
//! The account JWT wins whenever both exist. Chat traffic rides
//! `POST {gateway}/anthropic/v1/messages` (the provider runtime owns that
//! wire); this module owns credentials, account reads, and entitlements.

pub const RAYU_PROVIDER_DISPLAY_NAME: &str = "Rayu";
pub const RAYU_ROUTE_API_METHOD: &str = "rayu";
pub const RAYU_API_KEY_ENV: &str = "RAYU_API_KEY";
pub const RAYU_FALLBACK_MODEL_ENV: &str = "RAYU_FALLBACK_MODEL";
pub const RAYU_CLIENT_PRODUCT_ENV: &str = "RAYU_CLIENT_PRODUCT";
pub const RAYU_CACHE_NAMESPACE: &str = "rayu";

/// Resolve the `X-Rayu-Client` product header sent to the Rayu gateway.
///
/// Mirrors `rayu-gateway-rust`'s `auth::request_attribution` and legacy
/// `rayu-cli`'s `resolveRayuClientProduct`. Resolution:
/// 1. `RAYU_CLIENT_PRODUCT` (attribution override; ACP sets it per client),
///    `api` passes through, any product id or alias maps to its product;
/// 2. otherwise the process product (`RAYU_PRODUCT`, set by `--product`);
/// 3. otherwise `cli`.
///
/// The wire values stay the ones every deployed gateway understands
/// (`cli`, `rayucode` for VS Code, `studio` for Desktop). Newer gateways also
/// accept the canonical `vscode`/`desktop` ids as aliases, so the wire value
/// can switch once no supported gateway predates them.
pub fn client_product() -> &'static str {
    use rayucode_core::product::Product;
    let product = match std::env::var(RAYU_CLIENT_PRODUCT_ENV) {
        Ok(raw) if raw.trim().eq_ignore_ascii_case("api") => return "api",
        Ok(raw) => Product::parse(&raw).unwrap_or(Product::Cli),
        Err(_) => Product::current(),
    };
    product_wire_id(product)
}

/// Resolve the `X-Rayu-Client` product header for a specific connection product
/// on the shared daemon. Honors an explicit `RAYU_CLIENT_PRODUCT=api` override,
/// otherwise uses `product_wire_id(product)` without consulting process-global
/// `RAYU_PRODUCT`.
pub fn client_product_for(product: rayucode_core::product::Product) -> &'static str {
    if let Ok(raw) = std::env::var(RAYU_CLIENT_PRODUCT_ENV) {
        if raw.trim().eq_ignore_ascii_case("api") {
            return "api";
        }
        if product == rayucode_core::product::Product::current()
            && let Some(override_product) = rayucode_core::product::Product::parse(&raw)
        {
            return product_wire_id(override_product);
        }
    }
    product_wire_id(product)
}

/// Gateway wire id for a product. See [`client_product`].
pub fn product_wire_id(product: rayucode_core::product::Product) -> &'static str {
    use rayucode_core::product::Product;
    match product {
        Product::Cli => "cli",
        Product::Vscode => "rayucode",
        Product::Desktop => "studio",
    }
}

mod api;
mod apikey;
mod error;
mod login;
mod onboarding;
mod pop_messages;
mod refresh;
mod session;
mod snapshot;
mod urls;

pub use api::{
    RayuApiKeyLimits, RayuCredits, RayuEntitlements, RayuMe, RayuModelAcceptanceDetail,
    RayuModelAccessDetail, RayuModelAccessModel, RayuModelAccessRequestDetail, RayuModelEntry,
    RayuModelPolicyDetail, RayuTeamCredits, accept_model_policy, accept_model_policy_for,
    cancel_model_access_request, cancel_model_access_request_for, fetch_credits, fetch_credits_for,
    fetch_entitlements, fetch_entitlements_for, fetch_me, fetch_me_for, fetch_model_access_detail,
    fetch_model_access_detail_for, gateway_credential, gateway_credential_for,
    gateway_credential_result, gateway_credential_result_for, has_credentials, has_credentials_for,
    model_request_url,
};
pub use apikey::{
    ApiKeyVerdict, RAYU_API_KEY_PREFIX, activate_api_key, api_key_verdict_message,
    clear_apikey_state, clear_saved_api_key, configured_api_key, ensure_api_key_validated_once,
    has_api_key, has_env_api_key, has_saved_api_key, has_validated_api_key, logout_api_key,
    mask_api_key_preview, mask_secret_input, mask_secret_input_with_cursor,
    normalize_api_key_input, record_daemon_startup_saved_api_key, relaunch_api_key_issue,
    save_api_key, sync_after_api_key_file_update, sync_after_api_key_file_update_for,
    sync_daemon_env_key_from_saved_file, validate_api_key, validate_api_key_for,
};
pub use error::{
    ModelAccessErrorInfo, ParsedRayuError, RAYU_LIMIT_HEADER, RayuAuthKind, RayuErrorContext,
    RayuErrorKind, RayuGatewayError, TurnNotice, TurnNoticeSeverity,
    extract_model_access_error_from_anyhow, extract_model_access_error_from_text,
    extract_rayu_limit_header, extract_turn_notice_from_anyhow, extract_turn_notice_from_text,
    format_reset_eta, is_rayu_account_wide_failure, is_self_contained_rayu_guidance,
    sanitize_custom_error_message,
};
pub use login::{
    PreparedRayuLogin, RayuLoginOptions, exchange_callback_url, exchange_callback_url_for, login,
    login_for,
};
pub use onboarding::{has_completed_first_run_onboarding, mark_first_run_onboarding_completed};
pub use pop_messages::{
    RayuPopMessage, fetch_active_pop_messages, fetch_active_pop_messages_from,
    filter_unseen_pop_messages, is_safe_pop_message_url, mark_pop_message_id_seen,
    mark_pop_message_ids_seen_at, read_seen_pop_message_ids, read_seen_pop_message_ids_from,
    resolve_pop_message_url, seen_pop_messages_path,
};
pub use rayucode_build_meta::{
    DEFAULT_FALLBACK_MODEL, default_fallback_model, other_providers_enabled,
};
#[cfg(any(test, feature = "test-support"))]
pub use rayucode_build_meta::{
    ScopedDefaultFallbackModelGuard, ScopedOtherProvidersGuard,
    scoped_default_fallback_model_for_tests, scoped_other_providers_enabled_for_tests,
};
#[cfg(test)]
pub(crate) use refresh::telegram_access_token;
pub(crate) use refresh::telegram_access_token_result;
pub use refresh::{
    GatewayCredentialError, access_token, access_token_for, access_token_result,
    access_token_result_for, refresh_access_token, refresh_access_token_for,
    refresh_access_token_result, refresh_access_token_result_for,
};
pub use session::{
    RayuSession, RayuSessionUser, clear_session, clear_session_for, find_session_for_account,
    has_usable_session, has_usable_session_for, logout, logout_for, logout_session_only,
    logout_session_only_for, product_search_order, read_session, read_session_for, session_path,
    session_path_display, session_path_display_for, session_path_for, write_session,
    write_session_for,
};
pub use snapshot::{ActiveRayuCredential, ApiKeySource, RayuAuthSnapshot};
pub use urls::{
    account_url, api_base, api_keys_url, config_dir, credits_url, gateway_base, plan_url,
    pricing_url, settings_url, team_url, usage_url, web_base,
};

/// Whether a login/logout provider argument explicitly targets the Rayu API
/// key (`RAYU_API_KEY`) flow rather than Rayu browser OAuth.
pub fn is_rayu_api_key_alias(arg: &str) -> bool {
    matches!(
        arg.trim().to_ascii_lowercase().as_str(),
        "rayu-api" | "rayu-key" | "rayu-apikey" | "api-key"
    )
}

/// Error guidance shown whenever a non-Rayu provider is requested in this
/// Rayu-only build.
pub fn other_providers_disabled_message() -> &'static str {
    "Only the Rayu provider is supported in this build. Use RayuCode Auth ('rayu login') or a Rayu API key (RAYU_API_KEY)."
}

/// Returns `Err` when third-party / non-Rayu providers are disabled.
pub fn require_other_providers_enabled() -> anyhow::Result<()> {
    if !other_providers_enabled() {
        anyhow::bail!("{}", other_providers_disabled_message());
    }
    Ok(())
}

fn normalize_fallback_model_setting(raw: &str) -> Option<Option<String>> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if matches!(
        trimmed.to_ascii_lowercase().as_str(),
        "none" | "off" | "auto" | "default"
    ) {
        return Some(None);
    }
    Some(Some(trimmed.to_string()))
}

/// Preferred model offered first when a turn fails and the user presses Ctrl+Y
/// to switch and resend (or during server-side failover when eligible).
///
/// Resolution precedence:
/// 1. Process environment variable `RAYU_FALLBACK_MODEL`
/// 2. User config env file `~/.config/rayucode/rayu.env` (`RAYU_FALLBACK_MODEL=...`)
/// 3. Compile-time default read from repository `.env` (`RAYU_FALLBACK_MODEL=...`)
///
/// Setting any tier to `none`, `off`, `auto`, or `default` disables the override
/// and restores default generation/pool fallback ranking.
pub fn preferred_fallback_model() -> Option<String> {
    if let Ok(raw) = std::env::var(RAYU_FALLBACK_MODEL_ENV)
        && let Some(resolved) = normalize_fallback_model_setting(&raw)
    {
        return resolved;
    }
    if let Some(raw) =
        rayucode_provider_env::load_env_value_from_config_file(RAYU_FALLBACK_MODEL_ENV, "rayu.env")
        && let Some(resolved) = normalize_fallback_model_setting(&raw)
    {
        return resolved;
    }
    default_fallback_model()
        .as_deref()
        .and_then(normalize_fallback_model_setting)
        .flatten()
}

/// Whether first-install / pre-provider Rayu authentication enforcement is active.
///
/// In production Rayu-only builds (`!other_providers_enabled()`), Rayu
/// authentication is always required because no other provider is compiled in.
///
/// Otherwise honors `USE_RAYU_OAUTH`: `0`/`false`/`off`/`no` disables;
/// `1`/`true`/`yes`/`on` enables. Defaults to `true` in production binaries and
/// integration tests, and is never silently bypassed merely because `RAYU_HOME`
/// or `RAYU_CONFIG_DIR` is set. Under `#[cfg(test)]` unit tests default to
/// `false` unless `USE_RAYU_OAUTH` is explicitly enabled.
pub fn auth_gate_enabled() -> bool {
    if !other_providers_enabled() {
        return true;
    }
    if let Some(raw) = std::env::var_os("USE_RAYU_OAUTH") {
        let value = raw.to_string_lossy().trim().to_ascii_lowercase();
        match value.as_str() {
            "0" | "false" | "no" | "off" => return false,
            "1" | "true" | "yes" | "on" => return true,
            _ => {}
        }
    }
    !crate::auth::running_in_test_harness()
}

/// Whether the Rayu auth gate currently blocks third-party providers and turns
/// for the running process product.
pub fn auth_gate_active() -> bool {
    auth_gate_active_for(rayucode_core::product::Product::current())
}

/// Whether the Rayu auth gate currently blocks third-party providers and turns
/// for `product` on a shared multi-product daemon.
pub fn auth_gate_active_for(product: rayucode_core::product::Product) -> bool {
    auth_gate_enabled() && !has_credentials_for(product)
}

/// Clear guidance shown whenever a command, provider choice, or turn is gated
/// on Rayu authentication.
pub fn auth_gate_error_message() -> &'static str {
    if !other_providers_enabled() {
        "Rayu authentication required. Launch 'rayu', run 'rayu login', or set RAYU_API_KEY."
    } else {
        "Rayu authentication required before using Rayu or third-party providers. Run 'rayu login --provider rayu', or set RAYU_API_KEY."
    }
}

/// Returns `Err` with actionable sign-in instructions when [`auth_gate_active`]
/// is true.
pub fn require_auth_gate() -> anyhow::Result<()> {
    require_auth_gate_for(rayucode_core::product::Product::current())
}

/// Returns `Err` with actionable sign-in instructions when
/// [`auth_gate_active_for`] is true for `product`.
pub fn require_auth_gate_for(product: rayucode_core::product::Product) -> anyhow::Result<()> {
    if auth_gate_active_for(product) {
        anyhow::bail!("{}", auth_gate_error_message());
    }
    Ok(())
}

/// Shared HTTP client for every Rayu call: bounded, and never follows a
/// redirect — a bearer credential must not be forwarded to another origin.
pub(super) fn http_client() -> reqwest::Client {
    use std::sync::OnceLock;
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT
        .get_or_init(|| {
            let builder =
                reqwest::Client::builder().connect_timeout(std::time::Duration::from_secs(10));
            // Test mocks live on loopback; never route them through an
            // ambient proxy another test may have configured.
            #[cfg(test)]
            let builder = builder.no_proxy();
            builder
                .timeout(std::time::Duration::from_secs(15))
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .expect("Rayu HTTP client")
        })
        .clone()
}

#[cfg(test)]
mod tests;

/// Env-sandboxed fixture for Rayu tests: serializes against every other
/// env-mutating test in the crate and points the Rayu config dir at a temp
/// directory, restoring all touched variables on drop.
#[cfg(test)]
pub(super) mod test_support {
    use std::path::Path;

    const KEYS: &[&str] = &[
        "RAYU_AUTH_CONFIG_DIR",
        "RAYU_HOME",
        "RAYU_CONFIG_DIR",
        "RAYU_API_URL",
        "RAYU_WEB_URL",
        "RAYU_GATEWAY_URL",
        "RAYU_API_KEY",
        "RAYU_FALLBACK_MODEL",
        "RAYU_CLIENT_PRODUCT",
        "RAYU_PRODUCT",
        "USE_RAYU_OAUTH",
    ];

    pub struct RayuTestEnv {
        _lock: std::sync::MutexGuard<'static, ()>,
        dir: tempfile::TempDir,
        saved: Vec<(&'static str, Option<std::ffi::OsString>)>,
    }

    impl RayuTestEnv {
        pub fn new() -> Self {
            let lock = crate::storage::lock_test_env();
            let dir = tempfile::tempdir().expect("temp dir");
            let saved = KEYS
                .iter()
                .map(|key| (*key, std::env::var_os(key)))
                .collect();
            for key in KEYS {
                crate::env::remove_var(key);
            }
            crate::env::set_var("RAYU_AUTH_CONFIG_DIR", dir.path());
            crate::env::set_var("RAYU_HOME", dir.path());
            Self {
                _lock: lock,
                dir,
                saved,
            }
        }

        pub fn path(&self) -> &Path {
            self.dir.path()
        }
    }

    impl Drop for RayuTestEnv {
        fn drop(&mut self) {
            for (key, value) in self.saved.drain(..) {
                match value {
                    Some(value) => crate::env::set_var(key, value),
                    None => crate::env::remove_var(key),
                }
            }
        }
    }
}
