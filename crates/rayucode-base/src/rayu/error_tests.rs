use super::*;

fn ctx(auth: RayuAuthKind) -> RayuErrorContext<'static> {
    RayuErrorContext {
        auth,
        model: Some("deepseek-v4.1"),
        request_id: Some("rv2_test123"),
    }
}

#[test]
fn auth_kind_distinguishes_api_key_from_jwt() {
    let live_key = format!("{GATEWAY_API_KEY_PREFIX}live_placeholder");
    let test_key = format!("{GATEWAY_API_KEY_PREFIX}test_placeholder");
    assert_eq!(
        RayuAuthKind::from_credential(&live_key), // ggignore
        RayuAuthKind::ApiKey
    );
    assert_eq!(
        RayuAuthKind::from_credential(&test_key), // ggignore
        RayuAuthKind::ApiKey
    );
    assert_eq!(
        RayuAuthKind::from_credential("session-jwt-placeholder"), // ggignore
        RayuAuthKind::AccountJwt
    );
    assert_eq!(RayuAuthKind::from_credential("   "), RayuAuthKind::Unknown);
}

#[test]
fn account_wide_and_self_contained_predicates_match_gateway_semantics() {
    // Per-model 403 and temporary billing-config 503 must NOT block sibling Rayu models.
    assert!(!is_rayu_account_wide_failure(
        "Your Rayu API key does not have access to \"claude-opus-4-6\" (HTTP 403). Update key model scope at https://rayucode.com/dashboard/api-keys, or run /model."
    ));
    assert!(!is_rayu_account_wide_failure(
        "\"claude-opus-4-6\" is not available on your current Rayu plan (HTTP 403). Upgrade at https://rayucode.com/plans, or run /model."
    ));
    assert!(!is_rayu_account_wide_failure(
        "Billing configuration is unavailable. No credits were charged. Please retry shortly. (HTTP 503)"
    ));
    assert!(!is_rayu_account_wide_failure(
        "Too many concurrent requests for this account (HTTP 429) — this is a concurrency limit, not your credit balance."
    ));
    assert!(!is_rayu_account_wide_failure(
        "Model \"deepseek-v4.1\" cannot read images (HTTP 400; switch models with /model)"
    ));

    // Account-wide failures MUST exclude sibling Rayu models on the same broken credential/quota.
    assert!(is_rayu_account_wide_failure(
        "Rayu API key rejected (HTTP 401): invalid, revoked, or expired key."
    ));
    assert!(is_rayu_account_wide_failure(
        "Your team has no active credit plan (HTTP 402). Purchase a team plan to continue: https://rayucode.com/plans"
    ));
    assert!(is_rayu_account_wide_failure(
        "Your Rayu account is suspended (HTTP 403). Visit https://rayucode.com/dashboard or contact support."
    ));
    assert!(is_rayu_account_wide_failure(
        "You've reached your plan's credit limit for this billing period (HTTP 429)."
    ));
    assert!(is_rayu_account_wide_failure(
        "You've reached your plan's daily turn limit (HTTP 429). It resets in about 5 hours."
    ));
    assert!(is_rayu_account_wide_failure(
        "You've used this weekly credit allowance (HTTP 429)."
    ));
    assert!(is_rayu_account_wide_failure(
        "Rayu API key credit limit (50 credits) reached for this billing period (HTTP 429)."
    ));

    // Self-contained Rayu guidance must suppress bogus "Run /fix to attempt recovery."
    assert!(is_self_contained_rayu_guidance(
        "Your Rayu account is suspended (HTTP 403). Visit https://rayucode.com/dashboard or contact support."
    ));
    assert!(is_self_contained_rayu_guidance(
        "Rayu API key rejected (HTTP 401): check https://rayucode.com/dashboard/api-keys, then run /login rayu-api."
    ));
    assert!(is_self_contained_rayu_guidance(
        "Maintenance active. Please wait a moment or switch to a different model with /model. (HTTP 503)"
    ));
    assert!(is_self_contained_rayu_guidance(
        "Rayu authentication is temporarily unavailable (HTTP 503). Please retry shortly."
    ));
    assert!(!is_self_contained_rayu_guidance(
        "unexpected malformed tool_use block in conversation history"
    ));
    // Arbitrary prose containing "account is " must not falsely trigger account-wide lockout.
    assert!(!is_rayu_account_wide_failure(
        "The upstream provider account is temporarily overloaded."
    ));

    // Custom RAYU_WEB_URL must still classify generated guidance as self-contained.
    let _env = super::super::test_support::RayuTestEnv::new();
    crate::env::set_var("RAYU_WEB_URL", "https://staging.rayu.example");
    let custom_web_err = RayuGatewayError::from_http_response(
        402,
        r#"{"error":{"message":"This team has no credit until you buy a team plan.","type":"team_plan_required"}}"#,
        None,
        None,
        ctx(RayuAuthKind::AccountJwt),
    );
    assert!(
        custom_web_err
            .message
            .contains("https://staging.rayu.example/dashboard/plan"),
        "{}",
        custom_web_err.message
    );
    assert!(is_self_contained_rayu_guidance(&custom_web_err.message));

    // Capability messages sanitize ANSI sequences and fallback 429/500 avoid double periods.
    let cap_ansi = RayuGatewayError::from_http_response(
        400,
        "{\"type\":\"error\",\"error\":{\"type\":\"invalid_request_error\",\"message\":\"\\u001b[31mNo images\\u001b[0m\",\"rayu_code\":\"model_no_image_support\"}}",
        None,
        None,
        ctx(RayuAuthKind::AccountJwt),
    );
    assert!(!cap_ansi.message.contains('\x1b'));
    assert!(cap_ansi.message.contains("No images"));

    let err_500 = RayuGatewayError::from_http_response(
        500,
        r#"{"error":{"message":"rate limiter unavailable."}}"#,
        None,
        None,
        ctx(RayuAuthKind::AccountJwt),
    );
    assert!(!err_500.message.contains(".."), "{}", err_500.message);
}

#[test]
fn maps_every_gateway_401_402_403_auth_and_plan_contract() {
    let _env = super::super::test_support::RayuTestEnv::new();

    // API key 401
    let err = RayuGatewayError::from_http_response(
        401,
        r#"{"error":{"message":"invalid API key","type":"authentication_error"}}"#,
        None,
        None,
        ctx(RayuAuthKind::ApiKey),
    );
    assert_eq!(err.kind, RayuErrorKind::Unauthorized);
    assert!(err.is_unauthorized());
    assert!(err.message.contains("API key rejected"));
    assert!(err.message.contains("/login rayu-api"));
    assert!(err.message.contains("/dashboard/api-keys"));

    // JWT missing bearer token
    let err = RayuGatewayError::from_http_response(
        401,
        r#"{"error":{"message":"missing bearer token","type":"authentication_error"}}"#,
        None,
        None,
        ctx(RayuAuthKind::AccountJwt),
    );
    assert_eq!(err.kind, RayuErrorKind::Unauthorized);
    assert!(err.message.contains("missing bearer token"));
    assert!(err.message.contains("/login rayu"));

    // JWT expired/invalid token
    let err = RayuGatewayError::from_http_response(
        401,
        r#"{"error":{"message":"invalid token","type":"authentication_error"}}"#,
        None,
        None,
        ctx(RayuAuthKind::AccountJwt),
    );
    assert_eq!(err.kind, RayuErrorKind::Unauthorized);
    assert!(err.message.contains("session expired"));
    assert!(err.message.contains("/login rayu"));

    // 402 team_plan_required
    let err = RayuGatewayError::from_http_response(
        402,
        r#"{"error":{"message":"This team has no credit until you buy a team plan.","type":"team_plan_required"}}"#,
        None,
        None,
        ctx(RayuAuthKind::AccountJwt),
    );
    assert_eq!(err.kind, RayuErrorKind::TeamPlanRequired);
    assert!(err.message.contains("/dashboard/plan"));
    assert!(!err.message.contains("HTTP 402"));

    // 403 account suspended
    let err = RayuGatewayError::from_http_response(
        403,
        r#"{"error":{"message":"account is suspended","type":"permission_error"}}"#,
        None,
        None,
        ctx(RayuAuthKind::AccountJwt),
    );
    assert_eq!(err.kind, RayuErrorKind::AccountInactive);
    assert!(err.message.contains("suspended"));
    assert!(err.message.contains("/dashboard"));

    // 403 API key model scope restriction (must point to api-keys, NOT /plans)
    let err = RayuGatewayError::from_http_response(
        403,
        r#"{"error":{"message":"model not allowed for this API key: claude-opus-4-6","type":"permission_error"}}"#,
        None,
        None,
        ctx(RayuAuthKind::ApiKey),
    );
    assert_eq!(err.kind, RayuErrorKind::ApiKeyModelNotAllowed);
    assert!(err.message.contains("claude-opus-4-6"));
    assert!(err.message.contains("/dashboard/api-keys"));
    assert!(!err.message.contains("/plans"));

    // 403 plan gate (must point to /plans, NOT api-keys)
    let err = RayuGatewayError::from_http_response(
        403,
        r#"{"error":{"message":"model not available on your plan: claude-opus-4-6","type":"permission_error"}}"#,
        None,
        None,
        ctx(RayuAuthKind::AccountJwt),
    );
    assert_eq!(err.kind, RayuErrorKind::PlanModelNotAvailable);
    assert!(err.message.contains("claude-opus-4-6"));
    assert!(err.message.contains("/dashboard/plan"));
}

#[test]
fn maps_every_gateway_429_limit_pacing_and_api_key_cap_contract() {
    let _env = super::super::test_support::RayuTestEnv::new();

    // Concurrency denial must NOT read as a credit limit
    let err = RayuGatewayError::from_http_response(
        429,
        r#"{"error":{"message":"too many concurrent requests","type":"rate_limit_exceeded"},"reason":"concurrency","transient":true}"#,
        Some("concurrency"),
        Some(2),
        ctx(RayuAuthKind::AccountJwt),
    );
    assert_eq!(err.kind, RayuErrorKind::TransientCapacity);
    assert!(err.message.contains("concurrency limit"));
    assert!(err.message.contains("not your credit balance"));

    // Personal period_limit
    let err = RayuGatewayError::from_http_response(
        429,
        r#"{"error":{"message":"credit limit reached: period_limit","type":"rate_limit_exceeded"},"reason":"period_limit","transient":false,"resetSeconds":259200}"#,
        Some("period_limit"),
        Some(259200),
        ctx(RayuAuthKind::AccountJwt),
    );
    assert_eq!(err.kind, RayuErrorKind::CreditLimitReached);
    assert!(err.message.contains("in about 3 days"));
    assert!(err.message.contains("/dashboard/plan"));
    assert!(err.message.contains("/dashboard/credits"));
    assert!(!err.message.contains("/model"));
    assert!(!err.message.contains("HTTP 429"));

    // Team pool_limit
    let err = RayuGatewayError::from_http_response(
        429,
        r#"{"error":{"message":"your team's credit pool is exhausted","type":"rate_limit_exceeded"},"reason":"pool_limit","transient":false,"resetSeconds":7200,"scope":"team"}"#,
        Some("pool_limit"),
        Some(7200),
        ctx(RayuAuthKind::AccountJwt),
    );
    assert_eq!(err.kind, RayuErrorKind::TeamPoolExhausted);
    assert!(err.message.contains("team admin"));
    assert!(err.message.contains("in about 2 hours"));

    // Daily turn limit
    let err = RayuGatewayError::from_http_response(
        429,
        r#"{"error":{"message":"daily turn limit reached","type":"rate_limit_exceeded"},"reason":"daily_turn_limit","resetSeconds":18000}"#,
        Some("daily_turn_limit"),
        Some(18000),
        ctx(RayuAuthKind::AccountJwt),
    );
    assert_eq!(err.kind, RayuErrorKind::DailyTurnLimit);
    assert!(err.message.contains("daily turn limit"));
    assert!(err.message.contains("in about 5 hours"));

    // Personal weekly_limit names the switch AND its one-way caveat
    let err = RayuGatewayError::from_http_response(
        429,
        r#"{"error":{"message":"you've used this week's credit allowance","type":"rate_limit_exceeded"},"reason":"weekly_limit","transient":false,"resetSeconds":172800}"#,
        Some("weekly_limit"),
        Some(172800),
        ctx(RayuAuthKind::AccountJwt),
    );
    assert_eq!(err.kind, RayuErrorKind::PacingWindowLimit);
    assert!(err.message.to_ascii_lowercase().contains("use all credits"));
    assert!(err.message.contains("next billing renewal"));
    assert!(err.message.contains("in about 2 days"));
    assert!(!err.message.contains("HTTP 429"));

    // Team session_window_limit points at the team admin, NOT the personal switch
    let err = RayuGatewayError::from_http_response(
        429,
        r#"{"error":{"message":"you've used your share","type":"rate_limit_exceeded"},"reason":"session_window_limit","transient":false,"resetSeconds":7200,"scope":"team"}"#,
        Some("session_window_limit"),
        Some(7200),
        ctx(RayuAuthKind::AccountJwt),
    );
    assert_eq!(err.kind, RayuErrorKind::PacingWindowLimit);
    assert!(err.message.contains("team admin"));
    assert!(!err.message.contains("use all credits"));

    // API key RPM limit
    let err = RayuGatewayError::from_http_response(
        429,
        r#"{"error":{"message":"API key rate limit exceeded","type":"rate_limit_exceeded"},"reason":"api_key_rpm_limit","resetSeconds":60}"#,
        None,
        Some(60),
        ctx(RayuAuthKind::ApiKey),
    );
    assert_eq!(err.kind, RayuErrorKind::ApiKeyRpmLimit);
    assert!(err.message.contains("API key rate limit"));
    assert!(err.message.contains("in about 1 minute"));
    assert!(err.message.contains("/dashboard/api-keys"));

    // API key billing-period credit cap
    let err = RayuGatewayError::from_http_response(
        429,
        r#"{"error":{"message":"API key credit limit reached for this billing period","type":"rate_limit_exceeded"},"reason":"api_key_credit_limit","creditLimit":50}"#,
        None,
        Some(3600),
        ctx(RayuAuthKind::ApiKey),
    );
    assert_eq!(err.kind, RayuErrorKind::ApiKeyCreditLimit);
    assert!(err.message.contains("50 credits"));
    assert!(err.message.contains("/dashboard/api-keys"));
}

#[test]
fn gateway_capacity_is_never_reported_as_a_provider_outage() {
    let _env = super::super::test_support::RayuTestEnv::new();
    for body in [
        "{\"error\":{\"type\":\"gateway_capacity\",\"message\":\"High demand\",\"reason\":\"gateway_capacity\",\"rayu_source\":\"gateway\"},\"reason\":\"gateway_capacity\"}",
        "{\"error\":{\"type\":\"gateway_capacity\",\"message\":\"High demand\"}}",
        "{\"error\":{\"type\":\"gateway_capacity\"},\"reason\":\"ingress_capacity\"}",
    ] {
        let err = RayuGatewayError::from_http_response(
            503,
            body,
            None,
            Some(2),
            ctx(RayuAuthKind::AccountJwt),
        );
        assert_eq!(err.kind, RayuErrorKind::TransientCapacity, "{body}");
        assert!(
            err.message.contains("High demand right now"),
            "{}",
            err.message
        );
        assert!(!err.message.contains("high volume"), "{}", err.message);
    }
    // A provider outage keeps the provider wording.
    let err = RayuGatewayError::from_http_response(
        503,
        "{\"error\":{\"type\":\"provider_unavailable\",\"message\":\"x\",\"rayu_source\":\"provider\"}}",
        None,
        None,
        ctx(RayuAuthKind::AccountJwt),
    );
    assert_eq!(err.kind, RayuErrorKind::ProviderUnavailable);
}

#[test]
fn maps_custom_messages_capability_codes_cloudflare_and_sse_errors() {
    let _env = super::super::test_support::RayuTestEnv::new();

    // Admin custom model notice with ANSI escapes must be sanitized
    let err = RayuGatewayError::from_http_response(
        503,
        "{\"type\":\"error\",\"error\":{\"type\":\"provider_unavailable\",\"message\":\"\\u001b[31mScheduled   maintenance\\u0007 until 18:00 UTC.\\u001b[0m\",\"rayu_custom\":true}}",
        None,
        None,
        ctx(RayuAuthKind::AccountJwt),
    );
    assert_eq!(err.kind, RayuErrorKind::CustomModelNotice);
    assert!(
        err.message
            .contains("Scheduled maintenance until 18:00 UTC.")
    );
    assert!(!err.message.contains('\x1b'));
    assert!(!err.message.contains('\x07'));
    assert!(err.message.contains("/model"));
    let custom_notice = err.to_turn_notice();
    assert_eq!(custom_notice.severity, TurnNoticeSeverity::Limit);
    assert_eq!(custom_notice.category, "custom_model_notice");
    assert_eq!(custom_notice.title, "Notice · deepseek-v4.1");
    assert_eq!(
        custom_notice.message,
        "Scheduled maintenance until 18:00 UTC."
    );
    assert_eq!(custom_notice.model_code.as_deref(), Some("deepseek-v4.1"));
    assert!(!is_rayu_account_wide_failure(&err.message));

    // Capability codes
    let img = RayuGatewayError::from_http_response(
        400,
        r#"{"type":"error","error":{"type":"invalid_request_error","message":"Model \"deepseek-v4.1\" cannot read images.","rayu_code":"model_no_image_support"}}"#,
        None,
        None,
        ctx(RayuAuthKind::AccountJwt),
    );
    assert_eq!(img.kind, RayuErrorKind::ModelCapabilityUnsupported);
    assert!(img.message.contains("cannot read images"));
    assert!(img.message.contains("/model"));

    let think = RayuGatewayError::from_http_response(
        400,
        r#"{"type":"error","error":{"type":"invalid_request_error","message":"Model \"fast-mini\" does not support extended thinking.","rayu_code":"model_no_thinking_support"}}"#,
        None,
        None,
        ctx(RayuAuthKind::AccountJwt),
    );
    assert_eq!(think.kind, RayuErrorKind::ModelCapabilityUnsupported);
    assert!(think.message.contains("extended thinking"));

    // Cloudflare HTML 502 must never leak raw HTML
    let cf = RayuGatewayError::from_http_response(
        502,
        "<!DOCTYPE html><html><head><title>502 Bad Gateway | Cloudflare</title></head><body><h1>Bad gateway</h1></body></html>",
        None,
        None,
        ctx(RayuAuthKind::AccountJwt),
    );
    assert_eq!(cf.kind, RayuErrorKind::ProviderUnavailable);
    assert!(!cf.message.contains("<html"));
    assert!(cf.message.contains("high volume"));

    // Auth DB outage 503 must not read like an invalid key
    let auth_outage = RayuGatewayError::from_http_response(
        503,
        r#"{"error":{"type":"provider_unavailable","message":"Too many requests. Please retry shortly."},"reason":"authentication_unavailable"}"#,
        None,
        Some(1),
        ctx(RayuAuthKind::ApiKey),
    );
    assert_eq!(auth_outage.kind, RayuErrorKind::TransientCapacity);
    assert!(
        auth_outage
            .message
            .contains("authentication is temporarily unavailable")
    );

    // Billing configuration unavailable 503 keeps exact reassurance
    let billing = RayuGatewayError::from_http_response(
        503,
        r#"{"error":{"message":"Billing configuration is unavailable. No credits were charged. Please retry shortly.","type":"api_error"}}"#,
        None,
        Some(5),
        ctx(RayuAuthKind::AccountJwt),
    );
    assert_eq!(billing.kind, RayuErrorKind::GatewayTemporaryUnavailable);
    assert!(billing.message.contains("No credits were charged"));

    // SSE mid-stream custom error & upstream drop
    let sse_custom = RayuGatewayError::from_sse_error_data(
        r#"{"type":"error","error":{"type":"provider_unavailable","message":"Upstream rebooting","rayu_custom":true}}"#,
        Some("deepseek-v4.1"),
    );
    assert_eq!(sse_custom.kind, RayuErrorKind::CustomModelNotice);
    assert!(sse_custom.message.contains("Upstream rebooting"));
    let sse_custom_notice = sse_custom.to_turn_notice();
    assert_eq!(sse_custom_notice.severity, TurnNoticeSeverity::Limit);
    assert_eq!(sse_custom_notice.category, "custom_model_notice");
    assert_eq!(sse_custom_notice.title, "Notice · deepseek-v4.1");
    assert_eq!(sse_custom_notice.message, "Upstream rebooting");

    let from_custom_json = extract_turn_notice_from_text(
        r#"HTTP 503: {"error":{"type":"provider_unavailable","message":"Claude is paused — see https://status.rayucode.com","rayu_custom":true}}"#,
    )
    .expect("fallback custom model notice");
    assert_eq!(from_custom_json.severity, TurnNoticeSeverity::Limit);
    assert_eq!(from_custom_json.category, "custom_model_notice");
    assert_eq!(
        from_custom_json.message,
        "Claude is paused — see https://status.rayucode.com"
    );

    let sse_drop = RayuGatewayError::from_sse_error_data(
        r#"{"type":"error","error":{"type":"api_error","message":"The model provider ended the response unexpectedly."}}"#,
        Some("deepseek-v4.1"),
    );
    assert!(sse_drop.message.contains("ended the response unexpectedly"));

    // UUID request_id or model ID containing 401/402/403 must NOT falsely mark
    // a transient 503/429 as an account-wide failure.
    assert!(!is_rayu_account_wide_failure(
        "Model \"glm-403\" is temporarily unavailable (HTTP 503). Please wait a moment or switch models with /model.\n  request_id: rc-123e4567-e89b-403a-401f-402000000000"
    ));
    assert!(!is_rayu_account_wide_failure(
        "The model provider is rate limiting requests right now (HTTP 429).\n  request_id: rc-401-402-403"
    ));
    assert!(is_rayu_account_wide_failure(
        "Rayu request failed (HTTP 401): invalid token"
    ));
    assert!(is_self_contained_rayu_guidance(
        "Request body too large (HTTP 413: request body too large). Run /compact or remove large attachments and retry."
    ));

    // Restricted model / policy acceptance 403s recognize `rayu_code`, preserve the
    // web request URL verbatim, and are NEVER misclassified as account-wide failures.
    let policy_err = RayuGatewayError::from_http_response(
        403,
        r#"{"error":{"type":"permission_error","rayu_code":"model_policy_acceptance_required","message":"You have access to model 'uncensored-pro', but you must review and accept the active usage policy (v2) before using it: https://rayucode.com/dashboard/models/request/uncensored-pro","request_url":"https://rayucode.com/dashboard/models/request/uncensored-pro"}}"#,
        None,
        None,
        ctx(RayuAuthKind::AccountJwt),
    );
    assert_eq!(policy_err.kind, RayuErrorKind::ModelAccessRestricted);
    assert!(
        policy_err
            .message
            .contains("/dashboard/models/request/uncensored-pro")
    );
    assert!(!is_rayu_account_wide_failure(&policy_err.message));

    let fallback_policy_err = RayuGatewayError::from_http_response(
        403,
        r#"{"error":{"type":"permission_error","rayu_code":"model_access_request_required","request_url":"https://rayucode.com/dashboard/models/request/uncensored-pro"}}"#,
        None,
        None,
        ctx(RayuAuthKind::AccountJwt),
    );
    assert_eq!(
        fallback_policy_err.kind,
        RayuErrorKind::ModelAccessRestricted
    );
    assert!(!is_rayu_account_wide_failure(&fallback_policy_err.message));

    // Non-requestable restricted model (`model_permission_required`) MUST tell the user
    // they don't have permission and to contact the RayuCode team — never /plans.
    let perm_err = RayuGatewayError::from_http_response(
        403,
        r#"{"error":{"type":"permission_error","rayu_code":"model_permission_required","model_code":"deepseek-4.1-flash-1017-special","message":"You don't have permission to use model \"deepseek-4.1-flash-1017-special\". Please request access from the RayuCode team."}}"#,
        None,
        None,
        ctx(RayuAuthKind::AccountJwt),
    );
    assert_eq!(perm_err.kind, RayuErrorKind::ModelAccessRestricted);
    assert!(!perm_err.message.contains("/plans"));
    assert!(perm_err.message.contains("RayuCode team"));
    assert!(!is_rayu_account_wide_failure(&perm_err.message));
    let info = perm_err.model_access_info().expect("structured info");
    assert_eq!(info.code, "model_permission_required");
    assert_eq!(
        info.model_code.as_deref(),
        Some("deepseek-4.1-flash-1017-special")
    );

    let wrapped = anyhow::Error::new(perm_err.clone()).context("stream failed");
    let extracted = extract_model_access_error_from_anyhow(&wrapped).expect("downcast info");
    assert_eq!(extracted.code, "model_permission_required");
    assert_eq!(
        extracted.model_code.as_deref(),
        Some("deepseek-4.1-flash-1017-special")
    );

    let from_text = extract_model_access_error_from_text(
        "You have access to model 'uncensored-pro', but you must review and accept the active usage policy (v2) before using it: https://rayucode.com/dashboard/models/request/uncensored-pro",
    )
    .expect("text fallback info");
    assert_eq!(from_text.code, "model_policy_acceptance_required");
    assert_eq!(from_text.model_code.as_deref(), Some("uncensored-pro"));
    assert_eq!(
        from_text.request_url.as_deref(),
        Some("https://rayucode.com/dashboard/models/request/uncensored-pro")
    );
}

#[test]
fn to_turn_notice_separates_usage_limits_from_real_errors() {
    let _env = super::super::test_support::RayuTestEnv::new();

    // Personal weekly pacing limit -> Limit severity, non-transient, Use all credits enabled
    let weekly = RayuGatewayError::from_http_response(
        429,
        r#"{"error":{"message":"weekly limit","type":"rate_limit_exceeded"},"reason":"weekly_limit","transient":false,"resetSeconds":172800}"#,
        Some("weekly_limit"),
        Some(172800),
        RayuErrorContext {
            auth: RayuAuthKind::AccountJwt,
            model: Some("claude-sonnet-4-6"),
            request_id: Some("rv2_weekly_1"),
        },
    );
    let notice = weekly.to_turn_notice();
    assert_eq!(notice.severity, TurnNoticeSeverity::Limit);
    assert_eq!(notice.category, "pacing_limit");
    assert_eq!(notice.reason.as_deref(), Some("weekly_limit"));
    assert_eq!(notice.title, "Weekly credit allowance reached");
    assert!(!notice.title.contains("429"));
    assert!(!notice.message.contains("429"));
    assert!(!notice.message.contains("rv2_weekly_1"));
    assert_eq!(notice.request_id.as_deref(), Some("rv2_weekly_1"));
    assert_eq!(notice.reset_seconds, Some(172_800));
    assert!(!notice.transient);
    assert!(notice.can_enable_use_all_credits);
    assert_eq!(
        notice.action_url.as_deref(),
        Some("https://rayucode.com/dashboard/plan")
    );

    // Monthly period limit -> Limit severity, non-transient, no /model hint, plan + credits URLs
    let period = RayuGatewayError::from_http_response(
        429,
        r#"{"error":{"message":"Monthly credit limit reached","type":"rate_limit_exceeded"},"reason":"period_limit","transient":false,"resetSeconds":864000}"#,
        Some("period_limit"),
        Some(864000),
        ctx(RayuAuthKind::AccountJwt),
    );
    let pnotice = period.to_turn_notice();
    assert_eq!(pnotice.severity, TurnNoticeSeverity::Limit);
    assert_eq!(pnotice.category, "credit_limit");
    assert!(!pnotice.transient);
    assert!(!pnotice.can_enable_use_all_credits);
    assert_eq!(
        pnotice.action_url.as_deref(),
        Some("https://rayucode.com/dashboard/plan")
    );
    assert_eq!(
        pnotice.secondary_url.as_deref(),
        Some("https://rayucode.com/dashboard/credits")
    );

    // Concurrency 429 -> Limit severity, transient = true
    let conc = RayuGatewayError::from_http_response(
        429,
        r#"{"error":{"message":"too many concurrent requests","type":"rate_limit_exceeded"},"reason":"concurrency","transient":true}"#,
        Some("concurrency"),
        Some(2),
        ctx(RayuAuthKind::AccountJwt),
    );
    let cnotice = conc.to_turn_notice();
    assert_eq!(cnotice.severity, TurnNoticeSeverity::Limit);
    assert_eq!(cnotice.category, "rate_limit");
    assert!(cnotice.transient);
    assert_eq!(cnotice.reset_seconds, Some(2));

    // 401 Unauthorized -> Error severity (real error, NOT limit)
    let auth = RayuGatewayError::from_http_response(
        401,
        r#"{"error":{"message":"invalid token","type":"authentication_error"}}"#,
        None,
        None,
        ctx(RayuAuthKind::AccountJwt),
    );
    let an = auth.to_turn_notice();
    assert_eq!(an.severity, TurnNoticeSeverity::Error);
    assert_eq!(an.category, "auth_required");
    assert_eq!(an.title, "Session expired");

    // 503 gateway capacity -> Error severity, transient = true
    let cap = RayuGatewayError::from_http_response(
        503,
        r#"{"error":{"type":"gateway_capacity","message":"High demand","reason":"gateway_capacity","rayu_source":"gateway"},"reason":"gateway_capacity"}"#,
        None,
        Some(5),
        ctx(RayuAuthKind::AccountJwt),
    );
    let capn = cap.to_turn_notice();
    assert_eq!(capn.severity, TurnNoticeSeverity::Error);
    assert_eq!(capn.category, "service_unavailable");
    assert!(capn.transient);

    // Downcast extraction from anyhow::Error chain preserves structured TurnNotice
    let wrapped = anyhow::Error::new(weekly).context("provider turn failed");
    let extracted = extract_turn_notice_from_anyhow(&wrapped).expect("extracted notice");
    assert_eq!(extracted.reason.as_deref(), Some("weekly_limit"));
    assert_eq!(extracted.reset_seconds, Some(172_800));

    // Legacy text fallback classifies weekly pacing and preserves request_id + reset ETA
    let from_text = extract_turn_notice_from_text(
        "You've used this week's credit allowance. Resets in about 2 days.\n  request_id: rv2_legacy",
    )
    .expect("fallback notice");
    assert_eq!(from_text.severity, TurnNoticeSeverity::Limit);
    assert_eq!(from_text.reason.as_deref(), Some("weekly_limit"));
    assert!(from_text.can_enable_use_all_credits);
    assert_eq!(from_text.reset_seconds, Some(172_800));
    assert!(from_text.message.contains("Use all credits"));
    assert!(
        from_text
            .message
            .contains("remove 5-hour and weekly credit limits")
    );
    assert!(
        from_text
            .message
            .contains("https://rayucode.com/dashboard/usage")
    );
    assert_eq!(from_text.request_id.as_deref(), Some("rv2_legacy"));

    // Team pacing phrasing ("team's credit allowance") maps to team scope, never personal use-all-credits
    let team_text = extract_turn_notice_from_text(
        "You've used your share of the team's credit allowance for this window — ask your team admin to turn off credit pacing.",
    )
    .expect("team pacing notice");
    assert_eq!(team_text.scope.as_deref(), Some("team"));
    assert!(!team_text.can_enable_use_all_credits);

    // Upstream-only quota strings do NOT claim Rayu monthly credit exhaustion
    let upstream = extract_turn_notice_from_text("upstream error: quota_exceeded")
        .expect("upstream quota notice");
    assert_eq!(upstream.category, "provider_limit");
    assert_eq!(upstream.title, "Model quota limit reached");
    assert!(upstream.action_url.is_none());

    // Plan feature gate ("not enabled on your current plan") and identity verification are NOT account-wide
    let feature =
        extract_turn_notice_from_text("Image generation is not enabled on your current plan.")
            .expect("plan feature notice");
    assert_eq!(feature.category, "plan_access");
    assert!(!is_rayu_account_wide_failure(
        "HTTP 403 model_identity_verification_required"
    ));
    assert!(!is_rayu_account_wide_failure(
        "HTTP 403 Image generation is not enabled on your current plan."
    ));
}
