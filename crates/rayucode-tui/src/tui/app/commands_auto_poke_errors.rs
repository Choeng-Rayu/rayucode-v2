//! Deterministic non-retryable auto-poke error classification.

pub(crate) fn is_non_retryable_auto_poke_error(error: &str) -> bool {
    // Include locally cached refresh rejections, which have neither an HTTP
    // status nor the original provider error code. Do not classify generic
    // refresh failures here: network and 5xx failures must remain retryable.
    if crate::auth::refresh_state::error_is_permanent_rejection(error)
        || rayucode_provider_core::is_definitive_usage_exhaustion(error)
        || crate::rayu::extract_turn_notice_from_text(error)
            .is_some_and(|n| !n.transient && n.severity == crate::rayu::TurnNoticeSeverity::Limit)
    {
        return true;
    }
    let lower = error.to_ascii_lowercase();

    // These failures are deterministic for the current request/session shape. Retrying the same
    // auto-poke cannot help and can create an infinite spam loop.
    let deterministic_markers = [
        "400 bad request",
        "invalid_request_error",
        "string_above_max_length",
        "string_too_long",
        "maximum length",
        "request too large",
        "payload too large",
        "body too large",
        "input too large",
        "context length exceeded",
        "context_length_exceeded",
        "maximum context length",
        "token limit exceeded",
        "invalid model",
        "model_not_found",
        "model_not_supported",
        "unsupportedmodel",
        "unsupported model",
        "does not support the coding plan",
        "coding plan feature",
        "unsupported parameter",
        "unsupported_value",
        "invalid parameter",
        "invalid schema",
        "invalid tool",
        "invalid image",
        "image too large",
        "unsupported image",
        "unsupported file",
        "file too large",
        "content_policy_violation",
        "safety_violation",
        "permission_denied",
        "unauthorized",
        "401 unauthorized",
        "403 forbidden",
        "authentication_error",
        "invalid_grant",
        "invalid api key",
        "invalid x-api-key",
        "api key not valid",
        "credentials have been revoked",
        "no rayu credentials available",
        "no rayu credentials",
        "sign in with /login",
        "sign in again with /login",
        "run /login",
        "please log in again",
        "session has expired",
        "session has ended",
        "rayu authentication required",
        "insufficient_quota",
        "402 payment required",
        "payment required",
        "requires more credits",
        "add more credits",
        "more credits",
        "billing",
        "credit balance",
        "out of credits",
        // Plan/usage-window exhaustion (Rayu + third-party OAuth). These reset
        // hours-to-days later, so re-poking just burns refused API calls.
        "usage_limit_reached",
        "usage limit has been reached",
        "usage limit reached",
        "quota exceeded",
        "quota_exceeded",
        "daily turn limit",
        "weekly credit allowance",
        "week's credit allowance",
        "session credit allowance",
        "this session's credit allowance",
        "5-hour session's credit allowance",
        "5-hour credit pacing",
        "team's credit allowance",
        "team has no active credit plan",
        "team doesn't have an active credit plan",
        "team's credit pool",
        "api key credit limit",
        "credit limit reached",
        "not available on your current rayu plan",
        "not available on your plan",
        "not enabled on your current plan",
        "not allowed for this api key",
    ];

    deterministic_markers
        .iter()
        .any(|marker| lower.contains(marker))
}
