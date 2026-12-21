//! The Rayu account session, shared byte-for-byte with rayu-cli.
//!
//! Persisted with 0600 permissions and never logged. The on-disk shape is the
//! TS CLI's `RayuSessionStore`: camelCase keys, `expiresAt` as epoch
//! milliseconds, numeric `user.id`, pretty-printed with two-space indentation
//! and no trailing newline.
//!
//! The file is per product (see `rayucode_core::product`):
//! - CLI/TUI: `config_dir()/rayu-auth.json`, the historical path, still shared
//!   with the legacy rayu-cli so a login in one is a login in the other;
//! - VS Code: `config_dir()/auth/vscode.json`;
//! - Desktop: `config_dir()/auth/desktop.json`.
//!
//! This is the ONLY per-product state. Sessions, skills, MCP, configuration,
//! provider credentials and the `RAYU_API_KEY` stay shared in `~/.rayu`.

use std::path::PathBuf;

use rayucode_core::product::Product;

use super::urls::config_dir;

const SESSION_FILE: &str = "rayu-auth.json";
const PRODUCT_AUTH_DIR: &str = "auth";
/// Refresh this many milliseconds before the access token actually expires.
pub(super) const REFRESH_SKEW_MS: i64 = 60 * 1000;

fn default_user_role() -> String {
    "user".to_string()
}

fn deserialize_user_id<'de, D>(deserializer: D) -> Result<i64, D::Error>
where
    D: serde::Deserializer<'de>,
{
    use serde::Deserialize;
    let value = Option::<serde_json::Value>::deserialize(deserializer)?;
    Ok(match value {
        Some(serde_json::Value::Number(n)) => n
            .as_i64()
            .or_else(|| n.as_u64().and_then(|v| i64::try_from(v).ok()))
            .unwrap_or(0),
        Some(serde_json::Value::String(s)) => s.trim().parse::<i64>().unwrap_or(0),
        _ => 0,
    })
}

fn deserialize_user_role<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: serde::Deserializer<'de>,
{
    use serde::Deserialize;
    let value = Option::<String>::deserialize(deserializer)?;
    Ok(value
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(default_user_role))
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct RayuSessionUser {
    #[serde(default, deserialize_with = "deserialize_user_id")]
    pub id: i64,
    pub email: Option<String>,
    #[serde(rename = "displayName")]
    pub display_name: Option<String>,
    #[serde(rename = "avatarUrl")]
    pub avatar_url: Option<String>,
    #[serde(
        default = "default_user_role",
        deserialize_with = "deserialize_user_role"
    )]
    pub role: String,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct RayuSession {
    #[serde(rename = "accessToken")]
    pub access_token: String,
    #[serde(rename = "refreshToken")]
    pub refresh_token: String,
    /// Absolute expiry of `access_token` (epoch ms).
    #[serde(rename = "expiresAt")]
    pub expires_at: i64,
    pub user: RayuSessionUser,
}

/// Sign-in file of the running product.
pub fn session_path() -> PathBuf {
    session_path_for(Product::current())
}

/// Sign-in file of `product`.
pub fn session_path_for(product: Product) -> PathBuf {
    match product {
        Product::Cli => config_dir().join(SESSION_FILE),
        other => config_dir()
            .join(PRODUCT_AUTH_DIR)
            .join(format!("{}.json", other.as_str())),
    }
}

/// Home-relative display form of the running product's sign-in file, e.g.
/// `~/.rayu/auth/desktop.json`. For status text only.
pub fn session_path_display() -> String {
    session_path_display_for(Product::current())
}

/// Home-relative display form of `product`'s sign-in file. For status text only.
pub fn session_path_display_for(product: Product) -> String {
    let path = session_path_for(product);
    match dirs::home_dir().and_then(|home| path.strip_prefix(home).ok().map(PathBuf::from)) {
        Some(relative) => format!("~/{}", relative.display()),
        None => path.display().to_string(),
    }
}

pub(super) fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

/// True when the access token is expired or within the proactive refresh skew.
pub(super) fn is_access_token_expired(session: &RayuSession, now: i64) -> bool {
    now >= session.expires_at - REFRESH_SKEW_MS
}

pub fn read_session() -> Option<RayuSession> {
    read_session_for(Product::current())
}

/// Read the persisted Rayu account session for a specific product.
pub fn read_session_for(product: Product) -> Option<RayuSession> {
    let path = session_path_for(product);
    let text = std::fs::read_to_string(&path).ok()?;
    match serde_json::from_str(&text) {
        Ok(session) => Some(session),
        Err(err) => {
            if !text.trim().is_empty() {
                crate::logging::warn(&format!(
                    "Ignoring malformed Rayu session file for {} ({}): {}",
                    product.as_str(),
                    path.display(),
                    err
                ));
            }
            None
        }
    }
}

/// Canonical product search order prioritizing `preferred`, then the running
/// product, then Desktop, VS Code, and CLI without duplicates.
pub fn product_search_order(preferred: Option<Product>) -> Vec<Product> {
    let mut order = Vec::with_capacity(4);
    for candidate in [
        preferred,
        Some(Product::current()),
        Some(Product::Desktop),
        Some(Product::Vscode),
        Some(Product::Cli),
    ]
    .into_iter()
    .flatten()
    {
        if !order.contains(&candidate) {
            order.push(candidate);
        }
    }
    order
}

/// Locate all usable Rayu sessions belonging to `account` across products,
/// ordered with non-expired sessions first and expired-but-renewable fallbacks
/// after them (respecting [`product_search_order`]).
pub(crate) fn find_sessions_for_account(
    account: i64,
    preferred: Option<Product>,
) -> Vec<(Product, RayuSession)> {
    let now = now_ms();
    let mut fresh = Vec::new();
    let mut renewable = Vec::new();
    for product in product_search_order(preferred) {
        let Some(session) = read_session_for(product) else {
            continue;
        };
        if session.user.id != account || session.access_token.is_empty() {
            continue;
        }
        if !is_access_token_expired(&session, now) {
            fresh.push((product, session));
        } else if !session.refresh_token.is_empty() {
            renewable.push((product, session));
        }
    }
    fresh.extend(renewable);
    fresh
}

/// Locate a usable Rayu session belonging to `account` across products.
///
/// Checks `preferred` first (e.g. the product that paired Telegram), then the
/// running product, then the remaining products. Prefers a session whose token
/// is non-expired or renewable over a dead token-less file.
pub fn find_session_for_account(
    account: i64,
    preferred: Option<Product>,
) -> Option<(Product, RayuSession)> {
    find_sessions_for_account(account, preferred)
        .into_iter()
        .next()
}

pub fn write_session(session: &RayuSession) -> anyhow::Result<()> {
    write_session_for(Product::current(), session)
}

/// Persist a Rayu account session to `product`'s owner-only session file.
pub fn write_session_for(product: Product, session: &RayuSession) -> anyhow::Result<()> {
    let path = session_path_for(product);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
        #[cfg(unix)]
        if dir.file_name().is_some_and(|name| name == PRODUCT_AUTH_DIR) {
            let _ = rayucode_core::fs::set_directory_permissions_owner_only(dir);
        }
    }
    // Match rayu-cli's JSON.stringify(store, null, 2): two-space indent, no
    // trailing newline, nulls kept so both writers produce identical bytes.
    let text = serde_json::to_string_pretty(session)?;
    write_owner_only(&path, text.as_bytes())?;
    Ok(())
}

/// Atomically write a secret file owner-only (0600) via a same-directory temp
/// file and rename so concurrent readers never observe a truncated/empty file.
pub(super) fn write_owner_only(path: &std::path::Path, bytes: &[u8]) -> anyhow::Result<()> {
    use std::io::Write;
    let parent = path
        .parent()
        .ok_or_else(|| anyhow::anyhow!("session path has no parent: {}", path.display()))?;
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("rayu-auth.json");
    let pid = std::process::id();
    let nonce: u64 = rand::random();
    let tmp_path = parent.join(format!(".{file_name}.tmp.{pid}.{nonce:016x}"));

    let result = (|| -> anyhow::Result<()> {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&tmp_path)?;
        #[cfg(not(unix))]
        crate::storage::harden_secret_file_permissions(&tmp_path);
        file.write_all(bytes)?;
        if let Err(err) = file.sync_all() {
            crate::logging::debug(&format!("rayu session sync_all failed: {err}"));
        }
        drop(file);
        crate::storage::rename_replace_with_retry(&tmp_path, path)?;
        // Re-harden even if the platform did not preserve permissions across rename.
        crate::storage::harden_secret_file_permissions(path);
        Ok(())
    })();

    if result.is_err() {
        remove_file_if_present(&tmp_path);
    }
    result
}

fn remove_file_if_present(path: impl AsRef<std::path::Path>) {
    let path = path.as_ref();
    if let Err(err) = std::fs::remove_file(path)
        && err.kind() != std::io::ErrorKind::NotFound
    {
        crate::logging::debug(&format!("Failed to remove {}: {err}", path.display()));
    }
}

pub fn clear_session() {
    clear_session_for(Product::current());
}

pub fn clear_session_for(product: Product) {
    remove_file_if_present(session_path_for(product));
}

/// True when the stored session can authenticate now, or can renew itself.
///
/// An expired access token WITH a refresh token is usable: the next call
/// renews it. A dead file (expired, no refresh token) is not, so the login
/// gate never traps the user in an auth error only /logout could escape.
pub fn has_usable_session() -> bool {
    has_usable_session_for(Product::current())
}

/// True when `product`'s stored session can authenticate now or renew itself.
pub fn has_usable_session_for(product: Product) -> bool {
    let Some(session) = read_session_for(product) else {
        return false;
    };
    if session.access_token.is_empty() {
        return false;
    }
    if !is_access_token_expired(&session, now_ms()) {
        return true;
    }
    !session.refresh_token.is_empty()
}

fn other_product_holds_usable_session(excluding: Product, matching_user_id: Option<i64>) -> bool {
    for candidate in Product::ALL {
        if candidate == excluding {
            continue;
        }
        if !has_usable_session_for(candidate) {
            continue;
        }
        match matching_user_id {
            None => return true,
            Some(uid) => {
                if read_session_for(candidate).is_some_and(|session| session.user.id == uid) {
                    return true;
                }
            }
        }
    }
    false
}

/// Remove account-scoped caches (entitlements, feature usage, and endpoint-
/// scoped Rayu model catalog caches) for `product` without disturbing caches
/// still owned by another product signed into the shared daemon (`SEC-6`).
pub(super) fn clear_account_caches_for(product: Product, account_user_id: Option<i64>) {
    let dir = config_dir();
    let other_any_signed_in = other_product_holds_usable_session(product, None);
    let other_same_user =
        account_user_id.is_some_and(|uid| other_product_holds_usable_session(product, Some(uid)));

    // User-scoped entitlements / feature usage caches.
    if let Some(uid) = account_user_id
        && !other_same_user
    {
        for name in [
            format!("rayu-entitlements-{uid}.json"),
            format!("rayu-feature-usage-{uid}.json"),
        ] {
            remove_file_if_present(dir.join(name));
        }
    }

    // Legacy unscoped cache files shared with rayu-cli: remove whenever CLI
    // signs out or no other product holds an active session.
    if product == Product::Cli || !other_any_signed_in {
        for name in ["rayu-entitlements.json", "rayu-feature-usage.json"] {
            remove_file_if_present(dir.join(name));
        }
    }

    // Endpoint- and credential-scoped hosted model catalog caches (`rayu_models_*.json`).
    // When other products are signed into different accounts on the shared daemon,
    // remove only cache files belonging to the logged-out user (or legacy unscoped
    // files when no other product is signed in).
    if let Ok(rayu_dir) = crate::storage::rayu_dir() {
        let prefix = format!("{}_models_", super::RAYU_CACHE_NAMESPACE);
        let expected_scope = account_user_id.map(|uid| format!("user:{uid}"));
        if let Ok(entries) = std::fs::read_dir(rayu_dir.join("cache")) {
            for entry in entries.flatten() {
                let name = entry.file_name();
                let name = name.to_string_lossy();
                if !(name.starts_with(&prefix) && name.ends_with(".json")) {
                    continue;
                }
                let path = entry.path();
                let should_remove = if !other_any_signed_in {
                    true
                } else if let Some(ref scope) = expected_scope {
                    !other_same_user
                        && std::fs::read_to_string(&path)
                            .ok()
                            .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
                            .and_then(|val| {
                                val.get("credential_scope")
                                    .and_then(|s| s.as_str())
                                    .map(|s| s == scope)
                            })
                            .unwrap_or(false)
                } else {
                    false
                };
                if should_remove {
                    remove_file_if_present(path);
                }
            }
        }
    }
}

/// Atomically capture the active user id, remove `product`'s session file,
/// and purge account-scoped caches belonging to that product/user.
pub(super) fn clear_session_and_caches_for(product: Product) {
    let logged_out_user_id = read_session_for(product).map(|s| s.user.id);
    clear_session_for(product);
    clear_account_caches_for(product, logged_out_user_id);
}

/// Remove account-scoped caches for the running process product.
#[allow(dead_code)]
pub(super) fn clear_account_caches() {
    let product = Product::current();
    let uid = read_session_for(product).map(|s| s.user.id);
    clear_account_caches_for(product, uid);
}

/// Sign out only the browser OAuth session for the running product, leaving
/// any separately saved `RAYU_API_KEY` intact.
pub fn logout_session_only() -> anyhow::Result<()> {
    logout_session_only_for(Product::current())
}

/// Sign out only `product`'s browser OAuth session and account-scoped caches,
/// leaving any shared `RAYU_API_KEY` and other products' sessions untouched.
pub fn logout_session_only_for(product: Product) -> anyhow::Result<()> {
    clear_session_and_caches_for(product);
    crate::auth::AuthStatus::invalidate_cache_for(product);
    Ok(())
}

/// Sign out of the running product.
pub fn logout() -> anyhow::Result<()> {
    logout_for(Product::current())
}

/// Sign out of `product`: remove its session and caches belonging only to that
/// product/account without disrupting other products signed into the shared
/// daemon.
///
/// Only the CLI also clears the saved `RAYU_API_KEY` (its historical
/// behavior). The key is shared by every product, so a VS Code or Desktop
/// sign-out leaves it, and the other products' sign-ins, untouched.
pub fn logout_for(product: Product) -> anyhow::Result<()> {
    if product == Product::Cli
        && let Err(err) = super::apikey::clear_saved_api_key()
    {
        crate::logging::warn(&format!(
            "Could not clear saved Rayu API key during logout: {err}"
        ));
    }
    logout_session_only_for(product)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session() -> RayuSession {
        RayuSession {
            access_token: "access-token-value".into(),
            refresh_token: "refresh-token-value".into(),
            expires_at: now_ms() + 3_600_000,
            user: RayuSessionUser {
                id: 42,
                email: Some("user@example.invalid".into()),
                display_name: Some("Test User".into()),
                avatar_url: None,
                role: "user".into(),
            },
        }
    }

    fn sandbox() -> crate::rayu::test_support::RayuTestEnv {
        crate::rayu::test_support::RayuTestEnv::new()
    }

    #[test]
    fn session_file_matches_rayu_cli_shape_and_permissions() {
        let env = sandbox();
        let store = session();
        write_session(&store).unwrap();

        let path = env.path().join("rayu-auth.json");
        let text = std::fs::read_to_string(&path).unwrap();
        // Byte-compatible with JSON.stringify(store, null, 2): camelCase keys,
        // epoch-ms expiresAt, numeric id, nulls kept, no trailing newline.
        let expected = format!(
            "{{\n  \"accessToken\": \"access-token-value\",\n  \"refreshToken\": \"refresh-token-value\",\n  \"expiresAt\": {},\n  \"user\": {{\n    \"id\": 42,\n    \"email\": \"user@example.invalid\",\n    \"displayName\": \"Test User\",\n    \"avatarUrl\": null,\n    \"role\": \"user\"\n  }}\n}}",
            store.expires_at
        );
        assert_eq!(text, expected);
        assert!(!text.ends_with('\n'));

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "session file must be owner-only");
        }

        let read = read_session().unwrap();
        assert_eq!(read.access_token, store.access_token);
        assert_eq!(read.expires_at, store.expires_at);
        assert_eq!(read.user.id, 42);
        assert_eq!(read.user.display_name.as_deref(), Some("Test User"));
        assert!(read.user.avatar_url.is_none());
    }

    #[test]
    fn write_rehardens_a_preexisting_loose_file() {
        let env = sandbox();
        let path = env.path().join("rayu-auth.json");
        std::fs::write(&path, "{}").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        }
        write_session(&session()).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
    }

    #[test]
    fn usable_session_covers_fresh_expired_with_refresh_and_dead_states() {
        let _env = sandbox();
        assert!(!has_usable_session());

        let mut store = session();
        write_session(&store).unwrap();
        assert!(has_usable_session());

        // Expired but renewable.
        store.expires_at = now_ms() - 1_000;
        write_session(&store).unwrap();
        assert!(has_usable_session());

        // Inside the proactive skew still counts as needing refresh, but the
        // refresh token keeps it usable.
        store.expires_at = now_ms() + REFRESH_SKEW_MS - 1;
        write_session(&store).unwrap();
        assert!(has_usable_session());

        // Dead: expired and no refresh token.
        store.refresh_token = String::new();
        write_session(&store).unwrap();
        assert!(!has_usable_session());

        // Empty access token is never usable.
        store.access_token = String::new();
        store.refresh_token = "present".into();
        store.expires_at = now_ms() + 3_600_000;
        write_session(&store).unwrap();
        assert!(!has_usable_session());
    }

    #[test]
    fn malformed_session_file_reads_as_absent() {
        let env = sandbox();
        std::fs::write(env.path().join("rayu-auth.json"), "not json").unwrap();
        assert!(read_session().is_none());
        assert!(!has_usable_session());
    }

    #[test]
    fn logout_removes_session_apikey_state_and_account_caches() {
        let env = sandbox();
        write_session(&session()).unwrap();
        let dir = env.path();
        std::fs::write(dir.join("rayu-apikey-state.json"), "{}").unwrap();
        std::fs::write(dir.join("rayu-entitlements.json"), "{}").unwrap();
        let rayu_home = dir.join("rayu-home");
        std::fs::create_dir_all(rayu_home.join("cache")).unwrap();
        // The runtime's real endpoint-scoped cache file names.
        std::fs::write(
            rayu_home.join("cache/rayu_models_0123456789abcdef.json"),
            "{}",
        )
        .unwrap();
        std::fs::write(
            rayu_home.join("cache/rayu_models_fedcba9876543210.json"),
            "{}",
        )
        .unwrap();
        // An unrelated provider's cache must survive logout.
        std::fs::write(rayu_home.join("cache/openrouter_models.json"), "{}").unwrap();
        let prev_home = std::env::var_os("RAYU_HOME");
        crate::env::set_var("RAYU_HOME", &rayu_home);

        logout().unwrap();

        assert!(!dir.join("rayu-auth.json").exists());
        assert!(!dir.join("rayu-apikey-state.json").exists());
        assert!(!dir.join("rayu-entitlements.json").exists());
        assert!(
            !rayu_home
                .join("cache/rayu_models_0123456789abcdef.json")
                .exists()
        );
        assert!(
            !rayu_home
                .join("cache/rayu_models_fedcba9876543210.json")
                .exists()
        );
        assert!(rayu_home.join("cache/openrouter_models.json").exists());
        assert!(read_session().is_none());

        match prev_home {
            Some(value) => crate::env::set_var("RAYU_HOME", value),
            None => crate::env::remove_var("RAYU_HOME"),
        }
    }

    #[test]
    fn each_product_has_its_own_sign_in_file() {
        let env = sandbox();
        let dir = env.path();
        assert_eq!(session_path_for(Product::Cli), dir.join("rayu-auth.json"));
        assert_eq!(
            session_path_for(Product::Vscode),
            dir.join("auth").join("vscode.json")
        );
        assert_eq!(
            session_path_for(Product::Desktop),
            dir.join("auth").join("desktop.json")
        );

        // CLI sign-in.
        write_session(&session()).unwrap();
        // Desktop sign-in as a different account.
        crate::env::set_var(rayucode_core::product::RAYU_PRODUCT_ENV, "desktop");
        assert!(
            read_session().is_none(),
            "desktop must not see the CLI login"
        );
        let mut desktop = session();
        desktop.user.id = 99;
        desktop.access_token = "desktop-access".into();
        write_session(&desktop).unwrap();
        assert_eq!(read_session().unwrap().user.id, 99);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let path = session_path_for(Product::Desktop);
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
            let dir_mode = std::fs::metadata(path.parent().unwrap())
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(dir_mode, 0o700);
        }

        // Desktop sign-out leaves the CLI login and the shared API key alone.
        let env_path = crate::rayu::save_api_key("rayu_sk_live_shared_key").unwrap();
        logout().unwrap();
        assert!(read_session().is_none());
        assert!(
            std::fs::read_to_string(&env_path)
                .unwrap()
                .contains("rayu_sk_live_shared_key")
        );
        crate::env::remove_var(rayucode_core::product::RAYU_PRODUCT_ENV);
        assert_eq!(read_session().unwrap().user.id, 42);
    }

    #[tokio::test]
    async fn multi_product_auth_status_and_caches_are_strictly_isolated() {
        let env = sandbox();
        let dir = env.path();
        std::fs::create_dir_all(dir.join("cache")).unwrap();

        let mut desktop = session();
        desktop.user.id = 101;
        desktop.access_token = "desktop-jwt-101".into();
        write_session_for(Product::Desktop, &desktop).unwrap();

        let mut vscode = session();
        vscode.user.id = 202;
        vscode.access_token = "vscode-jwt-202".into();
        write_session_for(Product::Vscode, &vscode).unwrap();

        // CLI remains signed out.
        assert!(crate::rayu::has_usable_session_for(Product::Desktop));
        assert!(crate::rayu::has_usable_session_for(Product::Vscode));
        assert!(!crate::rayu::has_usable_session_for(Product::Cli));

        assert_eq!(
            crate::rayu::gateway_credential_for(Product::Desktop)
                .await
                .as_deref(),
            Some("desktop-jwt-101")
        );
        assert_eq!(
            crate::rayu::gateway_credential_for(Product::Vscode)
                .await
                .as_deref(),
            Some("vscode-jwt-202")
        );
        assert_eq!(
            crate::rayu::gateway_credential_for(Product::Cli).await,
            None
        );

        assert_eq!(crate::rayu::client_product_for(Product::Desktop), "studio");
        assert_eq!(crate::rayu::client_product_for(Product::Vscode), "rayucode");
        assert_eq!(crate::rayu::client_product_for(Product::Cli), "cli");

        // AuthStatus caches are isolated per product in the same process.
        crate::auth::AuthStatus::invalidate_cache();
        let desktop_status = crate::auth::AuthStatus::check_fast_for(Product::Desktop);
        let vscode_status = crate::auth::AuthStatus::check_fast_for(Product::Vscode);
        let cli_status = crate::auth::AuthStatus::check_fast_for(Product::Cli);
        assert_eq!(desktop_status.rayu, crate::auth::AuthState::Available);
        assert_eq!(vscode_status.rayu, crate::auth::AuthState::Available);
        assert_eq!(cli_status.rayu, crate::auth::AuthState::NotConfigured);

        // Seed user-scoped disk caches for both accounts.
        std::fs::write(dir.join("rayu-entitlements-101.json"), "{}").unwrap();
        std::fs::write(dir.join("rayu-entitlements-202.json"), "{}").unwrap();
        std::fs::write(
            dir.join("cache/rayu_models_desktop101.json"),
            r#"{"credential_scope":"user:101"}"#,
        )
        .unwrap();
        std::fs::write(
            dir.join("cache/rayu_models_vscode202.json"),
            r#"{"credential_scope":"user:202"}"#,
        )
        .unwrap();

        // Logging out Desktop clears only Desktop's session & User 101's caches.
        logout_for(Product::Desktop).unwrap();
        assert!(!crate::rayu::has_usable_session_for(Product::Desktop));
        assert!(crate::rayu::has_usable_session_for(Product::Vscode));
        assert!(!dir.join("rayu-entitlements-101.json").exists());
        assert!(dir.join("rayu-entitlements-202.json").exists());
        assert!(!dir.join("cache/rayu_models_desktop101.json").exists());
        assert!(dir.join("cache/rayu_models_vscode202.json").exists());
        assert_eq!(
            crate::auth::AuthStatus::check_fast_for(Product::Desktop).rayu,
            crate::auth::AuthState::NotConfigured
        );
        assert_eq!(
            crate::auth::AuthStatus::check_fast_for(Product::Vscode).rayu,
            crate::auth::AuthState::Available
        );
    }

    #[test]
    fn write_session_is_atomic_for_concurrent_readers() {
        let env = super::super::test_support::RayuTestEnv::new();
        let initial = session();
        write_session_for(Product::Cli, &initial).unwrap();

        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let reader_stop = std::sync::Arc::clone(&stop);
        let path = session_path_for(Product::Cli);
        let reader = std::thread::spawn(move || {
            let mut reads = 0usize;
            while !reader_stop.load(std::sync::atomic::Ordering::Relaxed) || reads < 50 {
                let text = std::fs::read_to_string(&path).expect("session file must never vanish");
                let parsed: RayuSession = serde_json::from_str(&text)
                    .expect("concurrent reader must never see partial/empty JSON");
                assert!(parsed.access_token.starts_with("access-token-"));
                reads += 1;
            }
            reads
        });

        for i in 0..200 {
            let mut next = session();
            next.access_token = format!("access-token-{i}");
            write_session_for(Product::Cli, &next).unwrap();
        }
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        let reads = reader
            .join()
            .expect("reader thread must not see torn writes");
        assert!(reads >= 50);

        // No stray temp or backup files left behind in config dir.
        let entries: Vec<String> = std::fs::read_dir(env.path())
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(entries, vec!["rayu-auth.json".to_string()]);
    }
}
