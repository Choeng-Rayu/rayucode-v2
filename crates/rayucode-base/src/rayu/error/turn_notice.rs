use super::*;

/// Extract structured [`TurnNotice`] from a live `anyhow::Error` chain,
/// checking typed [`RayuGatewayError`] and [`rayucode_agent_runtime::StreamError`]
/// before falling back to [`extract_turn_notice_from_text`].
pub fn extract_turn_notice_from_anyhow(err: &anyhow::Error) -> Option<TurnNotice> {
    for cause in err.chain() {
        if let Some(rayu_err) = cause.downcast_ref::<RayuGatewayError>() {
            return Some(rayu_err.to_turn_notice());
        }
        if let Some(stream_err) = cause.downcast_ref::<rayucode_agent_runtime::StreamError>()
            && let Some(notice) = stream_err.notice.as_deref()
        {
            return Some(notice.clone());
        }
    }
    extract_turn_notice_from_text(&err.to_string())
}

/// Extract an optional `request_id:` diagnostic line from a formatted error string.
fn extract_request_id_from_text(text: &str) -> Option<String> {
    for line in text.lines() {
        let trimmed = line.trim();
        if let Some(rest) = strip_prefix_ci(trimmed, "request_id:") {
            let id = rest.trim();
            if !id.is_empty() {
                return Some(id.to_string());
            }
        }
    }
    None
}

pub(super) fn fill_parsed_model_code(parsed: &mut ParsedRayuError, model: Option<&str>) {
    if parsed.model_code.is_none() {
        parsed.model_code = model
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
    }
}

pub(super) fn custom_model_notice_title(model_code: Option<&str>) -> String {
    match model_code.map(str::trim).filter(|s| !s.is_empty()) {
        Some(model) => format!("Notice · {model}"),
        None => "Model notice".to_string(),
    }
}

pub(super) fn strip_trailing_http_status_suffix(text: &str) -> String {
    let trimmed = text.trim();
    if let Some(open) = trimmed.rfind("(HTTP ")
        && trimmed.ends_with(')')
    {
        let code = &trimmed[open + 6..trimmed.len() - 1];
        if code.len() == 3 && code.bytes().all(|b| b.is_ascii_digit()) {
            let before = trimmed[..open].trim_end();
            if !before.is_empty() {
                return before.to_string();
            }
        }
    }
    trimmed.to_string()
}

pub(super) fn extract_reset_seconds_from_text(text: &str) -> Option<u64> {
    let lower = text.to_ascii_lowercase();
    for key in ["\"resetseconds\"", "\"reset_seconds\"", "\"retry_after\""] {
        if let Some(idx) = lower.find(key) {
            let rest = &lower[idx + key.len()..];
            if let Some(colon) = rest.find(':') {
                let digits: String = rest[colon + 1..]
                    .trim_start()
                    .chars()
                    .take_while(|c| c.is_ascii_digit())
                    .collect();
                if let Ok(secs) = digits.parse::<u64>()
                    && secs > 0
                {
                    return Some(secs);
                }
            }
        }
    }
    if let Some(idx) = lower.find("resets in ") {
        let mut slice = lower[idx + "resets in ".len()..].trim_start();
        if let Some(after_about) = slice.strip_prefix("about ") {
            slice = after_about.trim_start();
        }
        let clause = slice
            .split(['.', '\n', ',', ';', ')'])
            .next()
            .unwrap_or("")
            .trim();
        let tokens: Vec<&str> = clause.split_whitespace().collect();
        let mut total: u64 = 0;
        let mut i = 0;
        while i < tokens.len() {
            let tok = tokens[i];
            let digit_len = tok.bytes().take_while(|b| b.is_ascii_digit()).count();
            if digit_len > 0
                && let Ok(val) = tok[..digit_len].parse::<u64>()
            {
                let suffix = &tok[digit_len..];
                let unit = if !suffix.is_empty() {
                    suffix
                } else if i + 1 < tokens.len() {
                    i += 1;
                    tokens[i]
                } else {
                    ""
                };
                if unit.starts_with("day") || unit == "d" {
                    total = total.saturating_add(val.saturating_mul(86_400));
                } else if unit.starts_with("hour") || unit.starts_with("hr") || unit == "h" {
                    total = total.saturating_add(val.saturating_mul(3_600));
                } else if unit.starts_with("min") || unit == "m" {
                    total = total.saturating_add(val.saturating_mul(60));
                } else if unit.starts_with("sec") || unit == "s" {
                    total = total.saturating_add(val);
                }
            }
            i += 1;
        }
        if total > 0 {
            return Some(total);
        }
    }
    None
}

/// Fallback text classifier when only a serialized error string is available
/// (e.g. older daemon connections or serialized gateway text).
pub fn extract_turn_notice_from_text(text: &str) -> Option<TurnNotice> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    let request_id = extract_request_id_from_text(trimmed);
    let body_only: String = trimmed
        .lines()
        .filter(|line| {
            !line
                .trim_start()
                .to_ascii_lowercase()
                .starts_with("request_id:")
        })
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_string();
    let reset_seconds = extract_reset_seconds_from_text(&body_only);
    let lower = body_only.to_ascii_lowercase();

    // Admin-authored per-model custom notice (`rayu_custom: true`) always wins
    // over generic 5xx / 429 text so the admin's message reaches the user verbatim.
    if lower.contains("\"rayu_custom\":true") || lower.contains("\"rayu_custom\": true") {
        let json_slice = body_only
            .find('{')
            .map(|idx| &body_only[idx..])
            .unwrap_or(&body_only);
        let parsed = ParsedRayuError::parse(None, json_slice, None, None);
        if parsed.rayu_custom {
            let custom = parsed
                .message
                .as_deref()
                .map_or_else(String::new, sanitize_custom_error_message);
            if !custom.is_empty() {
                return Some(TurnNotice {
                    severity: TurnNoticeSeverity::Limit,
                    category: "custom_model_notice".to_string(),
                    reason: Some("custom_model_notice".to_string()),
                    title: custom_model_notice_title(parsed.model_code.as_deref()),
                    message: custom,
                    scope: Some("personal".to_string()),
                    reset_seconds,
                    transient: false,
                    http_status: parsed.status,
                    request_id,
                    action_url: None,
                    secondary_url: None,
                    model_code: parsed.model_code,
                    credit_limit: None,
                    can_enable_use_all_credits: false,
                });
            }
        }
    }

    if let Some(info) = extract_model_access_error_from_text(&body_only) {
        let title = if info
            .code
            .eq_ignore_ascii_case("model_identity_verification_required")
        {
            "Identity verification required".to_string()
        } else {
            "Model access required".to_string()
        };
        return Some(TurnNotice {
            severity: TurnNoticeSeverity::Limit,
            category: "model_access".to_string(),
            reason: Some(info.code),
            title,
            message: strip_trailing_http_status_suffix(&body_only),
            scope: Some("personal".to_string()),
            reset_seconds,
            transient: false,
            http_status: Some(403),
            request_id,
            action_url: info.request_url,
            secondary_url: None,
            model_code: info.model_code,
            credit_limit: None,
            can_enable_use_all_credits: false,
        });
    }

    let make_limit = |category: &str,
                      reason: &str,
                      title: &str,
                      message: &str,
                      scope: &str,
                      transient: bool,
                      action_url: Option<String>,
                      secondary_url: Option<String>,
                      can_use_all: bool| {
        Some(TurnNotice {
            severity: TurnNoticeSeverity::Limit,
            category: category.to_string(),
            reason: Some(reason.to_string()),
            title: title.to_string(),
            message: message.to_string(),
            scope: Some(scope.to_string()),
            reset_seconds,
            transient,
            http_status: Some(if reason == "team_plan_required" {
                402
            } else if category == "plan_access" {
                403
            } else {
                429
            }),
            request_id: request_id.clone(),
            action_url,
            secondary_url,
            model_code: None,
            credit_limit: None,
            can_enable_use_all_credits: can_use_all,
        })
    };

    if lower.contains("weekly credit allowance")
        || lower.contains("week's credit allowance")
        || lower.contains("weekly credit pacing")
        || lower.contains("weekly_limit")
    {
        if lower.contains("team") {
            let team_msg = format!(
                "Your team has reached its weekly credit pacing allowance. Ask a team admin to turn off credit pacing at {}, or wait for it to reset.",
                team_url()
            );
            return make_limit(
                "pacing_limit",
                "weekly_limit",
                "Team weekly allowance reached",
                &team_msg,
                "team",
                false,
                Some(team_url()),
                Some(usage_url()),
                false,
            );
        }
        let usage = usage_url();
        let personal_msg = format!(
            "You've used this week's credit pacing allowance. Turn on \"Use all credits\" at {usage} to remove 5-hour and weekly credit limits and keep using your remaining monthly credits (pacing stays off until your next billing renewal), or wait for the weekly reset."
        );
        return make_limit(
            "pacing_limit",
            "weekly_limit",
            "Weekly credit allowance reached",
            &personal_msg,
            "personal",
            false,
            Some(plan_url()),
            Some(usage),
            true,
        );
    }

    if lower.contains("session credit allowance")
        || lower.contains("this session's credit allowance")
        || lower.contains("5-hour session's credit allowance")
        || lower.contains("session credit pacing")
        || lower.contains("5-hour credit pacing")
        || lower.contains("session_window_limit")
        || lower.contains("team's credit allowance")
    {
        if lower.contains("team") {
            let team_msg = format!(
                "Your team has reached its credit pacing allowance for this window. Ask a team admin to turn off credit pacing at {}, or wait for it to reset.",
                team_url()
            );
            return make_limit(
                "pacing_limit",
                "session_window_limit",
                "Team session allowance reached",
                &team_msg,
                "team",
                false,
                Some(team_url()),
                Some(usage_url()),
                false,
            );
        }
        let usage = usage_url();
        let personal_msg = format!(
            "You've used your 5-hour credit pacing allowance. Turn on \"Use all credits\" at {usage} to remove 5-hour and weekly credit limits and keep using your remaining monthly credits (pacing stays off until your next billing renewal), or wait for the window to reset."
        );
        return make_limit(
            "pacing_limit",
            "session_window_limit",
            "Session credit allowance reached",
            &personal_msg,
            "personal",
            false,
            Some(plan_url()),
            Some(usage),
            true,
        );
    }

    if lower.contains("daily turn limit") || lower.contains("daily_turn_limit") {
        let daily_msg = format!(
            "You've reached your plan's daily turn limit. Upgrade your plan at {} or add credits at {} to continue without daily caps, or wait for tomorrow's reset.",
            plan_url(),
            credits_url()
        );
        return make_limit(
            "daily_limit",
            "daily_turn_limit",
            "Daily limit reached",
            &daily_msg,
            "personal",
            false,
            Some(plan_url()),
            Some(credits_url()),
            false,
        );
    }

    if lower.contains("team's credit pool is exhausted")
        || lower.contains("team credit pool")
        || lower.contains("pool_limit")
        || lower.contains("bucket_limit")
    {
        return make_limit(
            "team_limit",
            "pool_limit",
            "Team credit pool exhausted",
            "Your team has used all available credits for this period. Ask a team admin to add credits or upgrade the team plan.",
            "team",
            false,
            Some(team_url()),
            None,
            false,
        );
    }

    if lower.contains("team has no active credit plan")
        || lower.contains("team_plan_required")
        || lower.contains("team has no credit until you buy a team plan")
    {
        return make_limit(
            "team_limit",
            "team_plan_required",
            "Team plan required",
            "This team doesn't have an active credit plan yet. Purchase a team plan to start using RayuCode in this workspace.",
            "team",
            false,
            Some(plan_url()),
            None,
            false,
        );
    }

    if lower.contains("api key credit limit") || lower.contains("api_key_credit_limit") {
        return make_limit(
            "api_key_limit",
            "api_key_credit_limit",
            "API key credit limit reached",
            "This API key has reached its credit spending cap for the current billing period. Raise the key's limit or switch to another key to continue.",
            "api_key",
            false,
            Some(api_keys_url()),
            None,
            false,
        );
    }

    if lower.contains("api key rate limit")
        || lower.contains("api_key_rpm_limit")
        || lower.contains("api_key_rate_limit")
    {
        return make_limit(
            "rate_limit",
            "api_key_rpm_limit",
            "API key rate limit reached",
            "Too many requests were sent with this API key in the last minute. Wait a moment and retry, or adjust the key's rate limit.",
            "api_key",
            true,
            Some(api_keys_url()),
            None,
            false,
        );
    }

    if lower.contains("credit limit for this billing period")
        || lower.contains("credit limit reached")
        || lower.contains("monthly credit limit reached")
        || lower.contains("period_limit")
        || lower.contains("credits have run out")
        || lower.contains("credit balance is too low")
        || lower.contains("insufficient credit")
    {
        let credit_msg = format!(
            "You've used all available credits for this billing period. Upgrade your plan at {} or add top-up credits at {} to continue, or wait for your plan to renew.",
            plan_url(),
            credits_url()
        );
        return make_limit(
            "credit_limit",
            "period_limit",
            "Monthly credit limit reached",
            &credit_msg,
            "personal",
            false,
            Some(plan_url()),
            Some(credits_url()),
            false,
        );
    }

    if lower.contains("quota_exceeded")
        || lower.contains("quota exceeded")
        || lower.contains("exceeded your current quota")
        || rayucode_provider_core::is_definitive_usage_exhaustion(&body_only)
    {
        return make_limit(
            "provider_limit",
            "provider_quota_exceeded",
            "Model quota limit reached",
            "This model has reached its upstream quota or capacity limit. Switch to another Rayu model or try again shortly.",
            "personal",
            true,
            None,
            None,
            false,
        );
    }

    if lower.contains("concurrency limit") || lower.contains("too many concurrent requests") {
        return make_limit(
            "rate_limit",
            "concurrency",
            "Too many active requests",
            "Another request is already running on your account. This is a temporary concurrency limit, not your credit balance.",
            "personal",
            true,
            None,
            None,
            false,
        );
    }

    if lower.contains("not your credit balance")
        || lower.contains("too many requests to the rayu gateway")
        || lower.contains("account_rate_limit")
        || lower.contains("ingress_rate_limit")
    {
        return make_limit(
            "rate_limit",
            "requests",
            "Temporarily rate limited",
            "Requests are arriving faster than the short-term rate limit allows. This is a temporary pause, not your credit balance.",
            "personal",
            true,
            None,
            None,
            false,
        );
    }

    if lower.contains("model provider is rate limiting")
        || lower.contains("rate_limit_exceeded")
        || lower.contains("rayu rate limit exceeded")
    {
        return make_limit(
            "provider_limit",
            "provider_rate_limited",
            "Model temporarily busy",
            "The model provider is rate-limiting requests right now. Wait a moment and retry, or switch to another model.",
            "personal",
            true,
            None,
            None,
            false,
        );
    }

    if lower.contains("not available on your current rayu plan")
        || lower.contains("not available on your plan")
        || lower.contains("not enabled on your current plan")
        || lower.contains("not included on your plan")
    {
        return make_limit(
            "plan_access",
            "plan_model_not_available",
            "Model not included on your plan",
            &body_only,
            "personal",
            false,
            Some(plan_url()),
            Some(credits_url()),
            false,
        );
    }

    if lower.contains("api key does not have access to")
        || lower.contains("not allowed for this api key")
    {
        return make_limit(
            "plan_access",
            "api_key_model_not_allowed",
            "Model not allowed for this API key",
            &body_only,
            "api_key",
            false,
            Some(api_keys_url()),
            None,
            false,
        );
    }

    None
}

/// Fallback text classifier for model-access governance errors serialized over legacy wires.
pub fn extract_model_access_error_from_text(text: &str) -> Option<ModelAccessErrorInfo> {
    let lower = text.to_ascii_lowercase();
    let is_governance = lower.contains("model_access_request_required")
        || lower.contains("model_access_request_pending")
        || lower.contains("model_policy_acceptance_required")
        || lower.contains("model_identity_verification_required")
        || lower.contains("model_permission_required")
        || lower.contains("/dashboard/models/request/")
        || lower.contains("don't have permission to use model")
        || lower.contains("accept the active usage policy")
        || lower.contains("request access from the rayucode team")
        || lower.contains("request access from an administrator");
    if !is_governance {
        return None;
    }
    Some(ModelAccessErrorInfo {
        code: infer_model_access_code_from_text(text),
        model_code: extract_model_code_from_text(text),
        request_url: extract_https_url_from_text(text),
        message: text.to_string(),
    })
}

/// Human-friendly reset ETA matching `rayu-cli`'s `formatCreditResetHint`
/// (e.g. `"in about 28 days"`, `"in about 5 hours"`, `"in about 3 minutes"`).
pub fn format_reset_eta(seconds: i64) -> String {
    if seconds <= 0 {
        return "shortly".to_string();
    }
    let days = ((seconds as f64) / 86_400.0).round() as i64;
    if days >= 1 {
        return format!("in about {days} day{}", if days == 1 { "" } else { "s" });
    }
    let hours = ((seconds as f64) / 3_600.0).round() as i64;
    if hours >= 1 {
        return format!("in about {hours} hour{}", if hours == 1 { "" } else { "s" });
    }
    if seconds < 60 {
        return format!(
            "in about {seconds} second{}",
            if seconds == 1 { "" } else { "s" }
        );
    }
    let mins = (((seconds as f64) / 60.0).round() as i64).max(1);
    format!("in about {mins} minute{}", if mins == 1 { "" } else { "s" })
}

/// Sanitize an untrusted admin-authored error message (`rayu_custom: true`) before
/// rendering in a terminal or panel: strip ANSI/ESC sequences, drop C0/C1 control
/// characters, collapse whitespace runs to a single space, trim, and cap length at
/// [`MAX_CUSTOM_ERROR_CHARS`] characters.
pub fn sanitize_custom_error_message(raw: &str) -> String {
    let cleaned = sanitize_text_clean(raw);
    if cleaned.chars().count() <= MAX_CUSTOM_ERROR_CHARS {
        return cleaned;
    }
    cleaned
        .chars()
        .take(MAX_CUSTOM_ERROR_CHARS)
        .collect::<String>()
        .trim()
        .to_string()
}

/// Whether a Rayu gateway error breaks EVERY Rayu model for this credential
/// (account-wide auth failure, suspended account, empty plan/team balance,
/// pacing window, daily turn cap, or API-key credit cap) as opposed to a
/// per-model refusal (plan/key model gate, capability mismatch, upstream 429,
/// or transient 5xx) where switching to another Rayu model can still succeed.
pub fn is_rayu_account_wide_failure(error: &str) -> bool {
    // Strip trailing `request_id:` diagnostic lines so hex UUIDs containing
    // substrings like `-403a-` or `e401f` cannot false-positive as HTTP codes.
    let body_only: String = error
        .lines()
        .filter(|line| {
            !line
                .trim_start()
                .to_ascii_lowercase()
                .starts_with("request_id:")
        })
        .collect::<Vec<_>>()
        .join("\n");
    let lower = body_only.to_ascii_lowercase();

    // Explicit per-model / transient exceptions MUST NOT hide sibling Rayu models:
    if lower.contains("not allowed for this api key")
        || lower.contains("api key does not have access to")
        || lower.contains("not available on your plan")
        || lower.contains("not available on your current rayu plan")
        || lower.contains("not enabled on your current plan")
        || lower.contains("model_access_request_required")
        || lower.contains("model_access_request_pending")
        || lower.contains("model_policy_acceptance_required")
        || lower.contains("model_identity_verification_required")
        || lower.contains("identity verification")
        || lower.contains("model_permission_required")
        || lower.contains("/dashboard/models/request/")
        || lower.contains("don't have permission to use model")
        || lower.contains("request access from the rayucode team")
        || lower.contains("admin approval or usage policy acceptance is required")
        || lower.contains("must request access from an administrator")
        || lower.contains("access request for model")
        || lower.contains("accept the active usage policy")
        || lower.contains("billing configuration is unavailable")
        || lower.contains("not your credit balance")
        || lower.contains("model_no_image_support")
        || lower.contains("model_no_thinking_support")
        || lower.contains("cannot read images")
        || lower.contains("does not support extended thinking")
        || lower.contains("switch to a different model with /model")
        || lower.contains("\"rayu_custom\":true")
        || lower.contains("\"rayu_custom\": true")
    {
        return false;
    }

    if crate::provider::error_looks_like_credential_failure(&body_only)
        || rayucode_provider_core::is_definitive_usage_exhaustion(&body_only)
    {
        return true;
    }

    has_http_status_token(&lower, "401")
        || has_http_status_token(&lower, "402")
        || has_http_status_token(&lower, "403")
        || lower.contains("payment required")
        || lower.contains("team has no active credit plan")
        || lower.contains("team's credit pool is exhausted")
        || lower.contains("credit limit for this billing period")
        || lower.contains("api key credit limit")
        || lower.contains("daily turn limit")
        || lower.contains("weekly credit allowance")
        || lower.contains("session credit allowance")
        || lower.contains("your rayu account is ")
        || lower.contains("account is suspended")
        || lower.contains("account is banned")
        || lower.contains("account is disabled")
        || lower.contains("account is not active")
}

/// Match an HTTP status code ONLY in HTTP-status contexts (`http 401`, `status 401`,
/// `(401)`, `(401 `, `401 unauthorized`, etc.) so model IDs like `glm-403` or random
/// numbers never false-positive.
fn has_http_status_token(lower: &str, code: &str) -> bool {
    let prefixes = [
        format!("http {code}"),
        format!("http/{code}"),
        format!("status {code}"),
        format!("status: {code}"),
        format!("status={code}"),
        format!("({code})"),
        format!("({code} "),
        format!("{code} unauthorized"),
        format!("{code} payment"),
        format!("{code} forbidden"),
    ];
    let bytes = lower.as_bytes();
    prefixes.iter().any(|needle| {
        lower.match_indices(needle).any(|(start, _)| {
            let end = start + needle.len();
            end == bytes.len() || !bytes[end].is_ascii_digit()
        })
    })
}

/// Whether `error` already carries actionable Rayu guidance (login, dashboard,
/// plans, `/model`, team admin, or no-charge reassurance), so the TUI should
/// NOT tack an unrelated `"Run /fix to attempt recovery."` suffix onto it.
pub fn is_self_contained_rayu_guidance(error: &str) -> bool {
    let lower = error.to_ascii_lowercase();
    let plans = pricing_url().to_ascii_lowercase();
    let plan = plan_url().to_ascii_lowercase();
    let credits = credits_url().to_ascii_lowercase();
    let team = team_url().to_ascii_lowercase();
    let dashboard = account_url().to_ascii_lowercase();
    let api_keys = api_keys_url().to_ascii_lowercase();
    lower.contains("/login rayu")
        || lower.contains("/dashboard/api-keys")
        || lower.contains("/dashboard/models/request/")
        || lower.contains("don't have permission to use model")
        || lower.contains("request access from the rayucode team")
        || lower.contains(&plans)
        || lower.contains(&plan)
        || lower.contains(&credits)
        || lower.contains(&team)
        || lower.contains(&dashboard)
        || lower.contains(&api_keys)
        || lower.contains("with /model")
        || lower.contains("run /model")
        || lower.contains("request body too large (http 413")
        || lower.contains("not your credit balance")
        || lower.contains("no credits were charged")
        || lower.contains("ask your team admin")
        || lower.contains("could not renew your rayu session")
        || lower.contains("your rayu account is ")
        || lower.contains("rayu authentication is temporarily unavailable")
        || lower.contains("the rayu gateway is temporarily at capacity")
        || lower.contains("high demand right now (http 503)")
        || lower.contains("the rayu gateway is busy")
        || lower.contains("too many requests to the rayu gateway")
        || lower.contains("rayu gateway error (http 500)")
        || lower.contains("rayu rate limit exceeded")
}
