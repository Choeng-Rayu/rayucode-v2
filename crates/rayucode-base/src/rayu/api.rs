//! Account and billing reads: `/me`, gateway `/v1/credits`, `/me/entitlements`.
//!
//! The gateway is the billing source of truth; these calls only display.
//! Bearer credentials never follow a redirect to another origin.

use rayucode_core::product::Product;

use super::error::{RayuAuthKind, RayuErrorContext, RayuGatewayError, read_http_error_parts};
use super::session::RayuSessionUser;
use super::urls::{api_base, gateway_base};

/// The live account record (`GET {api}/me`).
#[derive(Debug, Clone, serde::Deserialize)]
pub struct RayuMe {
    pub user: RayuSessionUser,
    /// `active` for a usable account; anything else (e.g. `suspended`) is not.
    pub status: String,
}

/// Live credit/usage status from the gateway (`GET {gateway}/v1/credits`).
/// Accepts either an account JWT or a `rayu_sk_live_…` API key.
///
/// Mirrors `rayu-gateway-rust/crates/gateway/src/routes/credits.rs` (both
/// personal and team views). All fields added after the initial contract carry
/// `#[serde(default)]` so older gateways still deserialize cleanly.
#[derive(Debug, Clone, Default, serde::Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RayuCredits {
    pub plan: String,
    pub plan_name: String,
    pub credits_per_period: Option<f64>,
    pub used_credits: f64,
    pub remaining_credits: Option<f64>,
    pub reset_seconds: i64,
    pub period_end: Option<String>,
    pub topup_balance: f64,
    pub top_up_enabled: bool,
    /// Per-day turn cap (`None` = unlimited).
    pub max_daily_turns: Option<i64>,
    pub turns_used_today: i64,
    pub turns_remaining: Option<i64>,
    pub turns_reset_seconds: i64,
    /// Weekly pacing window (`None` = uncapped).
    pub credits_per_week: Option<f64>,
    pub week_used_credits: f64,
    pub week_remaining_credits: Option<f64>,
    pub week_reset_seconds: i64,
    /// Rolling session pacing window (`None` = uncapped).
    pub credits_per_5h: Option<f64>,
    pub window_used_credits: f64,
    pub window_remaining_credits: Option<f64>,
    pub window_reset_seconds: i64,
    pub session_window_minutes: Option<i64>,
    /// `"gated"` (pacing windows enforced) or `"full_credits"` (disabled).
    pub limit_mode: Option<String>,
    /// `"team"` when these figures represent an organization pool rather than a personal plan.
    pub scope: Option<String>,
    pub team: Option<RayuTeamCredits>,
    pub addon_pools: Vec<RayuAddonPoolCredits>,
    pub api_key: Option<RayuApiKeyLimits>,
}

/// One active add-on credit pool reported on `GET /v1/credits` under `addonPools`.
#[derive(Debug, Clone, Default, serde::Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RayuAddonPoolCredits {
    pub remaining_credits: Option<f64>,
}

/// Team pool and per-seat quota breakdown reported on `GET /v1/credits` when
/// the caller is billed to an active team.
#[derive(Debug, Clone, Default, serde::Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RayuTeamCredits {
    pub organization_id: i64,
    pub role: String,
    pub pool_credits: f64,
    pub pool_used_credits: f64,
    pub bucket_quota: f64,
    pub bucket_remaining: f64,
    pub purchased_credits: f64,
    pub purchased_remaining: f64,
}

impl RayuCredits {
    /// Human-readable plan label (`planName` when non-empty, otherwise `plan`).
    pub fn display_plan_name(&self) -> &str {
        if self.plan_name.trim().is_empty() {
            self.plan.as_str()
        } else {
            self.plan_name.as_str()
        }
    }

    /// Whether pacing windows (`creditsPer5h` / `creditsPerWeek`) are enforced.
    /// Absent `limitMode` defaults to enforced (`true`), matching the gateway
    /// and legacy `rayu-cli` (`isPacingEnforced`).
    pub fn is_pacing_enforced(&self) -> bool {
        !self
            .limit_mode
            .as_deref()
            .is_some_and(|mode| mode.eq_ignore_ascii_case("full_credits"))
    }

    /// True when this credits snapshot belongs to a team pool rather than a personal plan.
    pub fn is_team_scope(&self) -> bool {
        self.scope
            .as_deref()
            .is_some_and(|scope| scope.eq_ignore_ascii_case("team"))
            || self.team.is_some()
    }

    /// Whether the account/team has spendable credits left.
    /// `remainingCredits: null` means uncapped/unlimited (not zero), and a
    /// positive personal top-up, team purchased pool, or finite add-on pool
    /// keeps the caller usable.
    pub fn has_spendable_credits(&self) -> bool {
        match self.remaining_credits {
            None => true,
            Some(remaining) if remaining.is_finite() && remaining > 0.0 => true,
            Some(_) => {
                (self.topup_balance.is_finite() && self.topup_balance > 0.0)
                    || self.team.as_ref().is_some_and(|team| {
                        team.purchased_remaining.is_finite() && team.purchased_remaining > 0.0
                    })
                    || self.addon_pools.iter().any(|pool| {
                        pool.remaining_credits
                            .is_some_and(|remaining| remaining.is_finite() && remaining > 0.0)
                    })
            }
        }
    }
}

/// The calling API key's own limits, present only for API-key callers.
#[derive(Debug, Clone, Default, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RayuApiKeyLimits {
    pub key_id: i64,
    /// Whole credits this key may spend per period; None = uncapped.
    pub credit_limit: Option<f64>,
    /// EMPTY = every model the plan allows.
    pub allowed_models: Vec<String>,
    /// Requests/minute ceiling; None or 0 = uncapped.
    pub rate_limit_rpm: Option<i64>,
}

/// One hosted model entry from the entitlements catalog.
#[derive(Debug, Clone, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RayuModelEntry {
    pub code: String,
    pub label: Option<String>,
    pub description: Option<String>,
    pub context_window: Option<u64>,
    #[serde(default)]
    pub max_input_tokens: Option<u64>,
    #[serde(default)]
    pub max_output_tokens: Option<u32>,
    #[serde(default)]
    pub price_step_tokens: Option<u64>,
    pub supports_reasoning: Option<bool>,
    pub supports_image: Option<bool>,
    pub supports_tools: Option<bool>,
    pub credit_multiplier: Option<f64>,
    #[serde(default)]
    pub discount_percent: Option<f64>,
    #[serde(default)]
    pub access_mode: Option<String>,
    #[serde(default)]
    pub access_status: Option<String>,
    #[serde(default)]
    pub requires_policy: Option<bool>,
    #[serde(default)]
    pub policy_version: Option<u32>,
    #[serde(default)]
    pub policy_title: Option<String>,
    #[serde(default)]
    pub request_url: Option<String>,
}

/// What the signed-in user's plan allows (`GET {api}/me/entitlements`).
#[derive(Debug, Clone, Default, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RayuEntitlements {
    /// Hosted models the plan can USE (drives entitlement/gating).
    #[serde(default)]
    pub allowed_models: Vec<RayuModelEntry>,
    /// Full enabled hosted catalog; falls back to allowed_models when absent.
    pub hosted_models: Option<Vec<RayuModelEntry>>,
    /// Eligible admin-assigned default subagent model code, if configured and
    /// usable for this caller.
    #[serde(default)]
    pub default_subagent_model: Option<String>,
    pub subagent_tiers: Option<serde_json::Value>,
}

/// Model summary returned by `GET {api}/me/model-access/{code}`.
#[derive(Debug, Clone, Default, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RayuModelAccessModel {
    pub id: i64,
    pub code: String,
    pub label: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub access_mode: Option<String>,
    #[serde(default)]
    pub requestable: bool,
}

/// Active usage policy returned by `GET {api}/me/model-access/{code}`.
#[derive(Debug, Clone, Default, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RayuModelPolicyDetail {
    pub id: i64,
    pub slug: String,
    pub title: String,
    pub risk_level: String,
    pub version: u32,
    pub summary: String,
    pub content: String,
    #[serde(default)]
    pub requires_admin_approval: bool,
    #[serde(default)]
    pub requires_identity_verification: bool,
    #[serde(default)]
    pub requires_policy_acceptance: bool,
}

/// Latest user policy acceptance summary returned by `GET {api}/me/model-access/{code}`.
#[derive(Debug, Clone, Default, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RayuModelAcceptanceDetail {
    pub accepted_version: u32,
    pub accepted_at: String,
    #[serde(default)]
    pub source: String,
}

/// Latest access request summary returned by `GET {api}/me/model-access/{code}`.
#[derive(Debug, Clone, Default, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RayuModelAccessRequestDetail {
    pub id: i64,
    pub status: String,
    #[serde(default)]
    pub submitted_email: Option<String>,
    #[serde(default)]
    pub identity_document_url: Option<String>,
    #[serde(default)]
    pub purpose: Option<String>,
    #[serde(default)]
    pub policy_version: u32,
    #[serde(default)]
    pub rejection_reason: Option<String>,
    #[serde(default)]
    pub granted_expires_at: Option<String>,
    #[serde(default)]
    pub created_at: Option<String>,
    #[serde(default)]
    pub reviewed_at: Option<String>,
}

/// Full per-user model governance state from `GET {api}/me/model-access/{code}`.
#[derive(Debug, Clone, Default, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RayuModelAccessDetail {
    pub model: RayuModelAccessModel,
    #[serde(default)]
    pub user_email: Option<String>,
    pub access_status: String,
    #[serde(default)]
    pub effective_access: bool,
    #[serde(default)]
    pub has_active_grant: bool,
    #[serde(default)]
    pub grant_expires_at: Option<String>,
    #[serde(default)]
    pub denied_reason: Option<String>,
    #[serde(default)]
    pub policy: Option<RayuModelPolicyDetail>,
    #[serde(default)]
    pub acceptance: Option<RayuModelAcceptanceDetail>,
    #[serde(default)]
    pub latest_request: Option<RayuModelAccessRequestDetail>,
}

async fn bearer_jwt_for(product: Product) -> anyhow::Result<String> {
    match super::access_token_result_for(product).await {
        Ok(token) => Ok(token),
        Err(super::GatewayCredentialError::NotConfigured) => {
            anyhow::bail!("Not signed in to Rayu. Sign in with RayuCode Auth or a Rayu API key.")
        }
        Err(super::GatewayCredentialError::SessionExpired { detail }) => {
            Err(RayuGatewayError::session_expired(detail).into())
        }
        Err(err @ super::GatewayCredentialError::TransientRefreshFailed { .. }) => {
            Err(anyhow::Error::new(err))
        }
    }
}

async fn http_response_error(
    response: reqwest::Response,
    auth: RayuAuthKind,
    endpoint_label: &str,
) -> anyhow::Error {
    let (status, limit_header, retry_after_secs, body) = read_http_error_parts(response).await;
    crate::logging::warn(&format!(
        "Rayu {endpoint_label} failed (HTTP {status}, x_rayu_limit={:?}, retry_after={:?}): {}",
        limit_header,
        retry_after_secs,
        crate::util::truncate_str(body.trim(), 400)
    ));
    RayuGatewayError::from_http_response(
        status,
        &body,
        limit_header.as_deref(),
        retry_after_secs,
        RayuErrorContext {
            auth,
            model: None,
            request_id: None,
        },
    )
    .into()
}

async fn get_json_with_jwt_refresh<T: serde::de::DeserializeOwned>(
    product: Product,
    url: &str,
    credential: &str,
    include_client_header: bool,
    reach_error: &'static str,
    endpoint_label: &'static str,
    parse_error: &'static str,
) -> anyhow::Result<T> {
    let auth = RayuAuthKind::from_credential(credential);
    let client_header = super::client_product_for(product);
    let send_once = |bearer: &str| {
        let mut req = super::http_client().get(url).bearer_auth(bearer);
        if include_client_header {
            req = req.header("x-rayu-client", client_header);
        }
        req.send()
    };
    let mut response = send_once(credential)
        .await
        .map_err(|_| anyhow::anyhow!(reach_error))?;
    if response.status() == reqwest::StatusCode::UNAUTHORIZED
        && auth == RayuAuthKind::AccountJwt
        && super::has_usable_session_for(product)
        && let Some(fresh) = super::refresh_access_token_for(product, Some(credential)).await
    {
        response = send_once(&fresh)
            .await
            .map_err(|_| anyhow::anyhow!(reach_error))?;
    }
    if !response.status().is_success() {
        return Err(http_response_error(response, auth, endpoint_label).await);
    }
    response
        .json::<T>()
        .await
        .map_err(|_| anyhow::anyhow!(parse_error))
}

/// Fetch the live account record with the session JWT.
/// Retries once after refreshing the JWT when the backend responds 401.
pub async fn fetch_me() -> anyhow::Result<RayuMe> {
    fetch_me_for(Product::current()).await
}

/// Fetch the live account record for `product` with its session JWT.
pub async fn fetch_me_for(product: Product) -> anyhow::Result<RayuMe> {
    let token = bearer_jwt_for(product).await?;
    let url = format!("{}/me", api_base());
    get_json_with_jwt_refresh(
        product,
        &url,
        &token,
        false,
        "Could not reach the Rayu account service",
        "account /me",
        "Rayu account service returned an invalid profile",
    )
    .await
}

/// Fetch live usage from the gateway with an explicit credential
/// (account JWT or API key — both are accepted on this endpoint).
/// For account JWT sessions, retries once after refreshing on HTTP 401.
pub async fn fetch_credits(credential: &str) -> anyhow::Result<RayuCredits> {
    fetch_credits_for(Product::current(), credential).await
}

/// Fetch live usage from the gateway attributed to `product`.
pub async fn fetch_credits_for(product: Product, credential: &str) -> anyhow::Result<RayuCredits> {
    let url = format!("{}/v1/credits", gateway_base());
    get_json_with_jwt_refresh(
        product,
        &url,
        credential,
        true,
        "Could not reach the Rayu gateway",
        "gateway /v1/credits",
        "Rayu gateway returned an invalid credits response",
    )
    .await
}

/// Fetch the signed-in user's plan entitlements with the session JWT.
/// Retries once after refreshing the JWT when the backend responds 401.
pub async fn fetch_entitlements() -> anyhow::Result<RayuEntitlements> {
    fetch_entitlements_for(Product::current()).await
}

/// Fetch `product`'s signed-in user's plan entitlements with its session JWT.
pub async fn fetch_entitlements_for(product: Product) -> anyhow::Result<RayuEntitlements> {
    let token = bearer_jwt_for(product).await?;
    let url = format!("{}/me/entitlements", api_base());
    get_json_with_jwt_refresh(
        product,
        &url,
        &token,
        false,
        "Could not reach the Rayu account service",
        "account /me/entitlements",
        "Rayu account service returned invalid entitlements",
    )
    .await
}

fn strip_rayu_prefix(code: &str) -> &str {
    let trimmed = code.trim();
    if trimmed.len() >= 5 && trimmed[..4].eq_ignore_ascii_case("rayu") {
        let sep = trimmed.as_bytes()[4];
        if sep == b'/' || sep == b':' {
            return &trimmed[5..];
        }
    }
    trimmed
}

fn encode_model_code_segment(code: &str) -> String {
    let bare = strip_rayu_prefix(code);
    let mut out = String::with_capacity(bare.len());
    for b in bare.as_bytes() {
        match *b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(*b as char);
            }
            byte => {
                use std::fmt::Write;
                let _ = write!(&mut out, "%{byte:02X}");
            }
        }
    }
    out
}

/// Canonical web URL for requesting access or reviewing a model's usage policy.
pub fn model_request_url(model_code: &str) -> String {
    let encoded = encode_model_code_segment(model_code);
    format!(
        "{}/dashboard/models/request/{encoded}",
        super::web_base().trim_end_matches('/')
    )
}

async fn post_json_with_jwt_refresh<B: serde::Serialize, T: serde::de::DeserializeOwned>(
    product: Product,
    url: &str,
    credential: &str,
    body: &B,
    reach_error: &'static str,
    endpoint_label: &'static str,
    parse_error: &'static str,
) -> anyhow::Result<T> {
    let auth = RayuAuthKind::from_credential(credential);
    let client_header = super::client_product_for(product);
    let send_once = |bearer: &str| {
        super::http_client()
            .post(url)
            .bearer_auth(bearer)
            .header("x-rayu-client", client_header)
            .json(body)
            .send()
    };
    let mut response = send_once(credential)
        .await
        .map_err(|_| anyhow::anyhow!(reach_error))?;
    if response.status() == reqwest::StatusCode::UNAUTHORIZED
        && auth == RayuAuthKind::AccountJwt
        && super::has_usable_session_for(product)
        && let Some(fresh) = super::refresh_access_token_for(product, Some(credential)).await
    {
        response = send_once(&fresh)
            .await
            .map_err(|_| anyhow::anyhow!(reach_error))?;
    }
    if !response.status().is_success() {
        return Err(http_response_error(response, auth, endpoint_label).await);
    }
    response
        .json::<T>()
        .await
        .map_err(|_| anyhow::anyhow!(parse_error))
}

/// Fetch live policy terms and access state for a hosted model (`GET {api}/me/model-access/{code}`).
pub async fn fetch_model_access_detail(model_code: &str) -> anyhow::Result<RayuModelAccessDetail> {
    fetch_model_access_detail_for(Product::current(), model_code).await
}

/// Fetch live policy terms and access state for `product`'s signed-in user.
pub async fn fetch_model_access_detail_for(
    product: Product,
    model_code: &str,
) -> anyhow::Result<RayuModelAccessDetail> {
    let token = bearer_jwt_for(product).await?;
    let encoded = encode_model_code_segment(model_code);
    let url = format!("{}/me/model-access/{encoded}", api_base());
    get_json_with_jwt_refresh(
        product,
        &url,
        &token,
        true,
        "Could not reach the Rayu account service",
        "account /me/model-access",
        "Rayu account service returned invalid model access details",
    )
    .await
}

/// Accept the active usage policy for a permitted model directly in-app
/// (`POST {api}/me/model-access/{code}/accept-policy`, `source: "in_app_acceptance"`).
pub async fn accept_model_policy(
    model_code: &str,
    accepted_policy_version: u32,
) -> anyhow::Result<RayuModelAccessDetail> {
    accept_model_policy_for(Product::current(), model_code, accepted_policy_version).await
}

/// Accept the active usage policy for `product`'s signed-in user.
pub async fn accept_model_policy_for(
    product: Product,
    model_code: &str,
    accepted_policy_version: u32,
) -> anyhow::Result<RayuModelAccessDetail> {
    let token = bearer_jwt_for(product).await?;
    let encoded = encode_model_code_segment(model_code);
    let url = format!("{}/me/model-access/{encoded}/accept-policy", api_base());
    let payload = serde_json::json!({
        "acceptedPolicyVersion": accepted_policy_version,
        "agreeToPolicy": true,
        "source": "in_app_acceptance",
    });
    post_json_with_jwt_refresh(
        product,
        &url,
        &token,
        &payload,
        "Could not reach the Rayu account service",
        "account /me/model-access/accept-policy",
        "Rayu account service returned an invalid policy acceptance response",
    )
    .await
}

/// Cancel the signed-in user's pending access request for a model
/// (`POST {api}/me/model-access/{code}/cancel-request`).
pub async fn cancel_model_access_request(
    model_code: &str,
) -> anyhow::Result<RayuModelAccessDetail> {
    cancel_model_access_request_for(Product::current(), model_code).await
}

/// Cancel `product`'s signed-in user's pending access request for a model.
pub async fn cancel_model_access_request_for(
    product: Product,
    model_code: &str,
) -> anyhow::Result<RayuModelAccessDetail> {
    let token = bearer_jwt_for(product).await?;
    let encoded = encode_model_code_segment(model_code);
    let url = format!("{}/me/model-access/{encoded}/cancel-request", api_base());
    post_json_with_jwt_refresh(
        product,
        &url,
        &token,
        &serde_json::json!({}),
        "Could not reach the Rayu account service",
        "account /me/model-access/cancel-request",
        "Rayu account service returned an invalid cancellation response",
    )
    .await
}

/// The Bearer value for a gateway request: the account JWT (refreshed as
/// needed) wins over the configured API key, keeping account billing and
/// attribution unchanged for anyone who is signed in.
pub async fn gateway_credential() -> Option<String> {
    gateway_credential_for(Product::current()).await
}

/// The Bearer value for `product`: `product`'s account JWT wins over the
/// shared `RAYU_API_KEY`.
pub async fn gateway_credential_for(product: Product) -> Option<String> {
    match gateway_credential_result_for(product).await {
        Ok(token) => Some(token),
        Err(_) => super::configured_api_key(),
    }
}

/// The Bearer value for the running product with a typed error distinguishing
/// missing credentials, definitive session expiry, and transient refresh faults.
pub async fn gateway_credential_result() -> Result<String, super::GatewayCredentialError> {
    gateway_credential_result_for(Product::current()).await
}

/// The Bearer value for `product` with a typed [`super::GatewayCredentialError`].
///
/// Unlike [`gateway_credential_for`], a transient JWT refresh failure returns
/// `Err(GatewayCredentialError::TransientRefreshFailed { .. })` instead of
/// collapsing to `None`, so callers can retry cleanly without falsely asking
/// the user to run `/login`.
pub async fn gateway_credential_result_for(
    product: Product,
) -> Result<String, super::GatewayCredentialError> {
    match super::access_token_result_for(product).await {
        Ok(token) => Ok(token),
        Err(super::GatewayCredentialError::NotConfigured) => {
            super::configured_api_key().ok_or(super::GatewayCredentialError::NotConfigured)
        }
        Err(super::GatewayCredentialError::SessionExpired { detail }) => {
            if let Some(key) = super::configured_api_key() {
                return Ok(key);
            }
            Err(super::GatewayCredentialError::SessionExpired { detail })
        }
        Err(err @ super::GatewayCredentialError::TransientRefreshFailed { .. }) => Err(err),
    }
}

/// Whether any usable Rayu credential exists for the running product.
pub fn has_credentials() -> bool {
    has_credentials_for(Product::current())
}

/// Whether any usable Rayu credential exists for `product` (its account
/// session or a validated shared `RAYU_API_KEY`).
pub fn has_credentials_for(product: Product) -> bool {
    super::has_usable_session_for(product) || super::has_validated_api_key()
}
