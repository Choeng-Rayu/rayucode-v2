//! Access-token renewal against `POST {api}/cli/refresh`.
//!
//! Semantics shared with rayu-cli's `refreshRayuAccessToken`:
//! - proactive refresh once `expiresAt - 60_000` is reached;
//! - a single in-flight refresh per process (concurrent callers wait, then
//!   read the renewed file instead of minting a second refresh);
//! - newer-file-wins: if another sign-in (a second terminal, the VS Code
//!   engine) rewrote the session while a refresh was in flight, its tokens
//!   are newer than anything this request could produce and are returned
//!   untouched;
//! - HTTP 400/401 are definitive refusals and clear the stored session;
//!   network failures, 5xx and proxy 403 keep it, because logging the user
//!   out over a transient blip is worse than retrying.

use std::fmt;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use rayucode_core::product::Product;

use super::session::{
    RayuSession, clear_session_for, find_sessions_for_account, is_access_token_expired, now_ms,
    read_session_for, write_session_for,
};
use super::urls::{api_base, config_dir};

/// Why a Rayu account/gateway credential could not be resolved right now.
///
/// Separates "user has not signed in" from "refresh token was definitively
/// revoked (400/401)" and "temporary backend/rate-limit/network failure", so
/// callers never misreport a transient renewal blip as a missing login.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GatewayCredentialError {
    /// No account session and no configured `RAYU_API_KEY`.
    NotConfigured,
    /// Stored session expired and its refresh token was definitively rejected
    /// (HTTP 400/401) or missing; the stored session has been cleared.
    SessionExpired { detail: String },
    /// Token renewal failed due to a transient backend, rate-limit, malformed,
    /// or network error. The stored session was preserved and callers should
    /// retry instead of asking the user to run `/login`.
    TransientRefreshFailed {
        status: Option<u16>,
        retry_after_secs: Option<u64>,
        detail: String,
    },
}

impl fmt::Display for GatewayCredentialError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotConfigured => f.write_str(
                "No Rayu credentials available: sign in with /login rayu or set RAYU_API_KEY",
            ),
            Self::SessionExpired { detail } => f.write_str(detail),
            Self::TransientRefreshFailed { detail, .. } => write!(
                f,
                "Could not renew your Rayu session temporarily ({detail}). Your login is still saved — retrying shortly."
            ),
        }
    }
}

impl std::error::Error for GatewayCredentialError {}

/// Serializes refresh attempts per product so refreshing Desktop never blocks
/// CLI or VS Code on the shared daemon. The session file is re-read after
/// acquiring the lock, so concurrent callers for the same product observe the
/// renewed token without a second network round trip.
static REFRESH_LOCKS: [tokio::sync::Mutex<()>; 3] = [
    tokio::sync::Mutex::const_new(()),
    tokio::sync::Mutex::const_new(()),
    tokio::sync::Mutex::const_new(()),
];

fn refresh_lock_for(product: Product) -> &'static tokio::sync::Mutex<()> {
    match product {
        Product::Cli => &REFRESH_LOCKS[0],
        Product::Vscode => &REFRESH_LOCKS[1],
        Product::Desktop => &REFRESH_LOCKS[2],
    }
}

/// Cross-process lock file coordinating refresh attempts for `product` across
/// CLI, shared daemon, Desktop, and VS Code processes.
pub(super) fn refresh_lock_path_for(product: Product) -> PathBuf {
    config_dir().join(format!(".rayu-refresh-{}.lock", product.as_str()))
}

struct RefreshFileLockGuard {
    file: std::fs::File,
}

impl Drop for RefreshFileLockGuard {
    fn drop(&mut self) {
        if let Err(err) = self.file.unlock() {
            crate::logging::debug(&format!("rayu refresh lock unlock failed: {err}"));
        }
    }
}

async fn acquire_refresh_file_lock(product: Product) -> Option<RefreshFileLockGuard> {
    let lock_path = refresh_lock_path_for(product);
    let join = tokio::task::spawn_blocking(move || {
        if let Some(parent) = lock_path.parent()
            && let Err(err) = std::fs::create_dir_all(parent)
        {
            crate::logging::debug(&format!(
                "rayu refresh lock dir create failed {}: {err}",
                parent.display()
            ));
        }
        let Ok(file) = std::fs::OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&lock_path)
        else {
            return None;
        };
        crate::storage::harden_secret_file_permissions(&lock_path);
        if file.lock().is_err() {
            return None;
        }
        Some(RefreshFileLockGuard { file })
    })
    .await;
    match join {
        Ok(guard) => guard,
        Err(err) => {
            crate::logging::debug(&format!("rayu refresh lock task join failed: {err}"));
            None
        }
    }
}

/// Return a non-expired access token for the running product, refreshing when needed.
/// Returns None when the user is not logged in or the session cannot renew.
pub async fn access_token() -> Option<String> {
    access_token_for(Product::current()).await
}

/// Return a non-expired access token for `product`, refreshing when needed.
pub async fn access_token_for(product: Product) -> Option<String> {
    match access_token_result_for(product).await {
        Ok(token) => Some(token),
        Err(err) => {
            crate::logging::debug(&format!(
                "rayu access token unavailable for {}: {err}",
                product.as_str()
            ));
            None
        }
    }
}

/// Return a non-expired access token for the running product with a typed error.
pub async fn access_token_result() -> Result<String, GatewayCredentialError> {
    access_token_result_for(Product::current()).await
}

/// Return a non-expired access token for `product`, refreshing when needed and
/// returning a typed [`GatewayCredentialError`] when renewal cannot complete.
///
/// When proactive renewal (inside the 60 s skew window before actual expiry)
/// hits a transient failure, the still-unexpired access token is reused so a
/// temporary `/cli/refresh` blip cannot disrupt an active turn.
pub async fn access_token_result_for(product: Product) -> Result<String, GatewayCredentialError> {
    let Some(session) = read_session_for(product) else {
        return Err(GatewayCredentialError::NotConfigured);
    };
    if session.access_token.is_empty() {
        return Err(GatewayCredentialError::NotConfigured);
    }
    let now = now_ms();
    if !is_access_token_expired(&session, now) {
        return Ok(session.access_token);
    }
    let proactively_valid = now < session.expires_at;
    match refresh_matching_account_result(
        product,
        Some(&session.access_token),
        None,
        !proactively_valid,
    )
    .await
    {
        Ok(token) => Ok(token),
        Err(err @ GatewayCredentialError::TransientRefreshFailed { .. })
            if now_ms() < session.expires_at =>
        {
            let remaining_secs = ((session.expires_at - now_ms()).max(0) + 999) / 1000;
            crate::logging::warn(&format!(
                "Rayu proactive token refresh failed transiently for {} ({}); reusing unexpired access token (~{}s remaining)",
                product.as_str(),
                err,
                remaining_secs
            ));
            Ok(session.access_token)
        }
        Err(err) => Err(err),
    }
}

/// Exchange the stored refresh token for a new access token for the running product.
pub async fn refresh_access_token(stale: Option<&str>) -> Option<String> {
    refresh_access_token_for(Product::current(), stale).await
}

/// Exchange `product`'s stored refresh token for a new access token.
///
/// `stale` is the access token the caller found invalid. When the file now
/// holds a different, fresh token, another caller/process already renewed the
/// session and that token is returned without a network round trip.
/// Never panics and never logs token material.
pub async fn refresh_access_token_for(product: Product, stale: Option<&str>) -> Option<String> {
    match refresh_access_token_result_for(product, stale).await {
        Ok(token) => Some(token),
        Err(err) => {
            crate::logging::debug(&format!(
                "rayu token refresh unavailable for {}: {err}",
                product.as_str()
            ));
            None
        }
    }
}

/// Exchange the running product's stored refresh token with a typed error.
pub async fn refresh_access_token_result(
    stale: Option<&str>,
) -> Result<String, GatewayCredentialError> {
    refresh_access_token_result_for(Product::current(), stale).await
}

/// Exchange `product`'s stored refresh token with a typed [`GatewayCredentialError`].
pub async fn refresh_access_token_result_for(
    product: Product,
    stale: Option<&str>,
) -> Result<String, GatewayCredentialError> {
    refresh_matching_account_result(product, stale, None, true).await
}

/// Obtain or renew the credential for `account` across installed products
/// (preferring `preferred`, e.g. the product that created the Telegram link).
///
/// Returns both the resolved [`Product`] (for `x-rayu-client` attribution) and
/// the bearer token, or a typed [`GatewayCredentialError`] so callers can
/// distinguish transient refresh blips from a genuinely signed-out account.
/// When a rejected token belongs to one product and another product is signed
/// into the same account, falls through to the live sibling session before
/// refreshing or failing.
pub(crate) async fn telegram_access_token_result(
    account: i64,
    preferred: Option<Product>,
    rejected: Option<&str>,
) -> Result<(Product, String), GatewayCredentialError> {
    let candidates = find_sessions_for_account(account, preferred);
    if candidates.is_empty() {
        return Err(GatewayCredentialError::NotConfigured);
    }

    let now = now_ms();
    if let Some(rejected_token) = rejected {
        for (product, session) in &candidates {
            if !session.access_token.is_empty()
                && session.access_token != rejected_token
                && !is_access_token_expired(session, now)
            {
                return Ok((*product, session.access_token.clone()));
            }
        }
    }

    let mut first_transient: Option<GatewayCredentialError> = None;
    let mut first_expired: Option<GatewayCredentialError> = None;
    for (product, session) in candidates {
        if session.access_token.is_empty() {
            continue;
        }
        if rejected.is_none() && !is_access_token_expired(&session, now) {
            return Ok((product, session.access_token));
        }
        let proactively_valid = rejected.is_none() && now < session.expires_at;
        match refresh_matching_account_result(
            product,
            Some(rejected.unwrap_or(&session.access_token)),
            Some(account),
            !proactively_valid,
        )
        .await
        {
            Ok(token) => return Ok((product, token)),
            Err(GatewayCredentialError::TransientRefreshFailed { .. })
                if rejected.is_none() && now_ms() < session.expires_at =>
            {
                return Ok((product, session.access_token));
            }
            Err(err @ GatewayCredentialError::TransientRefreshFailed { .. }) => {
                if first_transient.is_none() {
                    first_transient = Some(err);
                }
            }
            Err(err @ GatewayCredentialError::SessionExpired { .. }) => {
                if first_expired.is_none() {
                    first_expired = Some(err);
                }
            }
            Err(GatewayCredentialError::NotConfigured) => {}
        }
    }

    Err(first_transient
        .or(first_expired)
        .unwrap_or(GatewayCredentialError::NotConfigured))
}

#[cfg(test)]
pub(crate) async fn telegram_access_token(
    account: i64,
    preferred: Option<Product>,
    rejected: Option<&str>,
) -> Option<String> {
    match telegram_access_token_result(account, preferred, rejected).await {
        Ok((_, token)) => Some(token),
        Err(_) => None,
    }
}

async fn refresh_matching_account_result(
    product: Product,
    stale: Option<&str>,
    account: Option<i64>,
    allow_retry: bool,
) -> Result<String, GatewayCredentialError> {
    let matching_session = || {
        read_session_for(product).filter(|session| account.is_none_or(|id| session.user.id == id))
    };
    let Some(session) = matching_session() else {
        return Err(GatewayCredentialError::NotConfigured);
    };
    if let Some(token) = newer_file_token(&session, stale) {
        return Ok(token);
    }
    let _in_proc_guard = refresh_lock_for(product).lock().await;
    // Re-read under the in-process lock: another task in this process may have renewed.
    let Some(session) = matching_session() else {
        return Err(GatewayCredentialError::NotConfigured);
    };
    if let Some(token) = newer_file_token(&session, stale) {
        return Ok(token);
    }
    let _file_guard = acquire_refresh_file_lock(product).await;
    // Re-read under the cross-process lock: another process may have renewed while we waited.
    let Some(session) = matching_session() else {
        return Err(GatewayCredentialError::NotConfigured);
    };
    if let Some(token) = newer_file_token(&session, stale) {
        return Ok(token);
    }
    let token = do_refresh(product, session, allow_retry).await?;
    if account.is_some()
        && matching_session()
            .filter(|session| session.access_token == token)
            .is_none()
    {
        return Err(GatewayCredentialError::NotConfigured);
    }
    Ok(token)
}

fn newer_file_token(session: &RayuSession, stale: Option<&str>) -> Option<String> {
    let stale = stale?;
    if !session.access_token.is_empty()
        && session.access_token != stale
        && !is_access_token_expired(session, now_ms())
    {
        return Some(session.access_token.clone());
    }
    None
}

/// Has the stored session moved on since `session` was read? A refresh is an
/// async round trip and the file can be rewritten meanwhile; in that case the
/// result must NOT overwrite the newer sign-in.
fn session_still_current(product: Product, session: &RayuSession) -> Option<RayuSession> {
    let latest = read_session_for(product)?;
    if latest.refresh_token != session.refresh_token {
        return None;
    }
    Some(latest)
}

fn parse_retry_after_secs(headers: &reqwest::header::HeaderMap) -> Option<u64> {
    let value = headers.get(reqwest::header::RETRY_AFTER)?;
    let Ok(raw) = value.to_str() else {
        return None;
    };
    let Ok(secs) = raw.trim().parse::<u64>() else {
        return None;
    };
    (secs > 0).then_some(secs)
}

fn refresh_retry_delay(retry_after_secs: Option<u64>) -> Duration {
    if let Some(secs) = retry_after_secs {
        return Duration::from_secs(secs);
    }
    if cfg!(test) {
        Duration::from_millis(50)
    } else {
        Duration::from_millis(300)
    }
}

fn is_retryable_refresh_status(status: u16) -> bool {
    matches!(status, 429 | 500 | 502 | 503 | 504 | 520..=524)
}

const MAX_INLINE_REFRESH_RETRY_AFTER_SECS: u64 = 5;

#[derive(serde::Deserialize)]
struct RefreshResponse {
    #[serde(rename = "accessToken")]
    access_token: String,
    #[serde(rename = "refreshToken")]
    refresh_token: String,
    #[serde(rename = "expiresAt")]
    expires_at: i64,
}

async fn do_refresh(
    product: Product,
    session: RayuSession,
    allow_retry: bool,
) -> Result<String, GatewayCredentialError> {
    if session.refresh_token.is_empty() {
        // Only drop the file we actually read — never a session another
        // sign-in wrote in the meantime.
        if session_still_current(product, &session).is_some() {
            clear_session_for(product);
        }
        crate::logging::warn(&format!(
            "Rayu token refresh skipped (product={}): stored session has no refresh token",
            product.as_str()
        ));
        return Err(GatewayCredentialError::SessionExpired {
            detail: "Your Rayu session has expired and cannot be renewed automatically. Sign in again with /login rayu.".into(),
        });
    }

    let client_header = super::client_product_for(product);
    let max_attempts = if allow_retry { 2 } else { 1 };
    let mut last_error: Option<GatewayCredentialError> = None;

    for attempt in 1..=max_attempts {
        if attempt > 1 {
            // If another process/sign-in updated the session file while we waited,
            // adopt its fresh token instead of sending a duplicate refresh.
            if let Some(latest) = read_session_for(product)
                && latest.refresh_token != session.refresh_token
                && !latest.access_token.is_empty()
            {
                return Ok(latest.access_token);
            }
        }

        let started = Instant::now();
        let response = super::http_client()
            .post(format!("{}/cli/refresh", api_base()))
            // Product attribution rides a header, never the body: the backend's
            // strict DTO rejects unknown body fields with 400, and a 400 here is
            // treated as a definitive refusal that clears the session.
            .header("x-rayu-client", client_header)
            .json(&serde_json::json!({ "refreshToken": session.refresh_token }))
            .send()
            .await;
        let duration_ms = started.elapsed().as_millis();
        let current = session_still_current(product, &session);

        let response = match response {
            Ok(response) => response,
            // Offline/timeout: keep the session; the token may work next try.
            Err(err) => {
                let kind = if err.is_timeout() {
                    "timeout"
                } else if err.is_connect() {
                    "connect error"
                } else {
                    "network error"
                };
                crate::logging::warn(&format!(
                    "Rayu token refresh failed (product={}, kind={kind}, attempt={attempt}/{max_attempts}, duration_ms={duration_ms})",
                    product.as_str()
                ));
                if current.is_none() {
                    return read_session_for(product)
                        .filter(|latest| !latest.access_token.is_empty())
                        .map(|latest| latest.access_token)
                        .ok_or(GatewayCredentialError::NotConfigured);
                }
                last_error = Some(GatewayCredentialError::TransientRefreshFailed {
                    status: None,
                    retry_after_secs: None,
                    detail: kind.to_string(),
                });
                if attempt < max_attempts {
                    tokio::time::sleep(refresh_retry_delay(None)).await;
                    continue;
                }
                break;
            }
        };

        if !response.status().is_success() {
            let status = response.status().as_u16();
            let retry_after_secs = parse_retry_after_secs(response.headers());
            crate::logging::warn(&format!(
                "Rayu token refresh failed (product={}, status=HTTP {status}, retry_after={retry_after_secs:?}, attempt={attempt}/{max_attempts}, duration_ms={duration_ms})",
                product.as_str()
            ));
            if current.is_none() {
                // Another sign-in landed mid-flight; its tokens win.
                return read_session_for(product)
                    .filter(|latest| !latest.access_token.is_empty())
                    .map(|latest| latest.access_token)
                    .ok_or(GatewayCredentialError::NotConfigured);
            }
            // 403 is deliberately NOT definitive: the refresh controller never
            // returns one, so it more likely came from a proxy/WAF in front.
            if matches!(status, 400 | 401) {
                clear_session_for(product);
                return Err(GatewayCredentialError::SessionExpired {
                    detail: format!(
                        "Your Rayu session has expired (HTTP {status}). Sign in again with /login rayu."
                    ),
                });
            }
            let transient = GatewayCredentialError::TransientRefreshFailed {
                status: Some(status),
                retry_after_secs,
                detail: format!("HTTP {status}"),
            };
            // Do not sleep long inside the cross-process lock: surface larger
            // Retry-After values immediately so the caller can wait out of lock.
            let inline_retry_allowed = attempt < max_attempts
                && is_retryable_refresh_status(status)
                && retry_after_secs.is_none_or(|secs| secs <= MAX_INLINE_REFRESH_RETRY_AFTER_SECS);
            if inline_retry_allowed {
                tokio::time::sleep(refresh_retry_delay(retry_after_secs)).await;
                last_error = Some(transient);
                continue;
            }
            return Err(transient);
        }

        let data: RefreshResponse = match response.json().await {
            Ok(data) => data,
            // Malformed body: keep the session, same as a transient failure.
            Err(_) => {
                crate::logging::warn(&format!(
                    "Rayu token refresh failed (product={}, status=HTTP 200, reason=malformed_json, attempt={attempt}/{max_attempts}, duration_ms={duration_ms})",
                    product.as_str()
                ));
                return Err(GatewayCredentialError::TransientRefreshFailed {
                    status: Some(200),
                    retry_after_secs: None,
                    detail: "malformed refresh response".into(),
                });
            }
        };
        if data.access_token.is_empty() {
            crate::logging::warn(&format!(
                "Rayu token refresh failed (product={}, status=HTTP 200, reason=empty_access_token, attempt={attempt}/{max_attempts}, duration_ms={duration_ms})",
                product.as_str()
            ));
            return Err(GatewayCredentialError::TransientRefreshFailed {
                status: Some(200),
                retry_after_secs: None,
                detail: "empty access token in refresh response".into(),
            });
        }
        let Some(mut current) = current else {
            return read_session_for(product)
                .filter(|latest| !latest.access_token.is_empty())
                .map(|latest| latest.access_token)
                .ok_or(GatewayCredentialError::NotConfigured);
        };
        current.access_token = data.access_token;
        current.refresh_token = data.refresh_token;
        current.expires_at = data.expires_at;
        if let Err(err) = write_session_for(product, &current) {
            crate::logging::warn(&format!(
                "Rayu token refresh succeeded but failed to persist session (product={}, duration_ms={duration_ms}): {err}",
                product.as_str()
            ));
            return Err(GatewayCredentialError::TransientRefreshFailed {
                status: Some(200),
                retry_after_secs: None,
                detail: "failed to persist renewed session".into(),
            });
        }
        crate::logging::debug(&format!(
            "Rayu token refresh succeeded (product={}, attempt={attempt}/{max_attempts}, duration_ms={duration_ms})",
            product.as_str()
        ));
        return Ok(current.access_token);
    }

    Err(
        last_error.unwrap_or_else(|| GatewayCredentialError::TransientRefreshFailed {
            status: None,
            retry_after_secs: None,
            detail: "refresh failed".into(),
        }),
    )
}
