//! Rate-limit error parsing (reset/retry timing) for TUI auto-retry logic.
use std::time::Duration;

use super::parse_clock_time_to_duration;

/// Longest wait a held turn will be parked for before its automatic resume.
/// Server and body hints beyond this are clamped so a bogus or hostile value
/// cannot park a turn for days.
pub(crate) const MAX_TURN_HOLD_SECS: u64 = 24 * 60 * 60;

/// Find a JSON object embedded in a formatted provider error (for example
/// after `response:` or `OpenAI API error 429:`) and read its numeric
/// `retry_after_seconds`. Sibling limit fields such as `max_rpm` are ignored.
fn structured_retry_after_seconds(error: &str) -> Option<u64> {
    error.match_indices('{').take(8).find_map(|(idx, _)| {
        rayucode_provider_core::retry_after::retry_after_body_seconds(&error[idx..])
    })
}

/// Parse a duration following a `"retry"` or `"reset"` keyword, supporting both
/// compact unit tokens (`30d 4h 29m`, `2h 5m`) and space-separated words
/// (`in about 5 hours`, `in about 2 days`, `in about 1 minute`, `after 30 seconds`).
fn parse_keyword_duration(after: &str) -> Option<Duration> {
    let words: Vec<&str> = after.split_whitespace().take(10).collect();
    let mut unit_total = Duration::ZERO;
    let mut saw_unit = false;
    let mut i = 0;
    while i < words.len() {
        let word = words[i];
        let trimmed = word.trim_matches(|c: char| !c.is_ascii_alphanumeric());
        let digits: String = trimmed.chars().take_while(|c| c.is_ascii_digit()).collect();
        if digits.is_empty() {
            i += 1;
            continue;
        }
        let Ok(value) = digits.parse::<u64>() else {
            i += 1;
            continue;
        };
        let suffix = trimmed[digits.len()..].trim_matches(|c: char| !c.is_ascii_alphabetic());
        let (unit, consumed_next) = if !suffix.is_empty() {
            (suffix, false)
        } else if let Some(next) = words.get(i + 1) {
            let next_unit = next.trim_matches(|c: char| !c.is_ascii_alphabetic());
            (next_unit, true)
        } else {
            ("", false)
        };
        let secs = match unit {
            "d" | "day" | "days" => Some(value.saturating_mul(86_400)),
            "h" | "hr" | "hrs" | "hour" | "hours" => Some(value.saturating_mul(3_600)),
            "m" | "min" | "mins" | "minute" | "minutes" => Some(value.saturating_mul(60)),
            "s" | "sec" | "secs" | "second" | "seconds" => Some(value),
            _ => None,
        };
        if let Some(secs) = secs {
            unit_total += Duration::from_secs(secs);
            saw_unit = true;
            i += if consumed_next { 2 } else { 1 };
            continue;
        }
        i += 1;
    }
    if saw_unit {
        if unit_total > Duration::ZERO && unit_total < Duration::from_secs(86_400) {
            return Some(unit_total);
        }
        return None;
    }
    for word in words {
        if let Ok(secs) = word
            .trim_matches(|c: char| !c.is_ascii_digit())
            .parse::<u64>()
            && secs > 0
            && secs < 86_400
        {
            return Some(Duration::from_secs(secs));
        }
    }
    None
}

/// Parse rate limit reset time from error message
/// Returns the Duration until rate limit resets, if this is a transient rate limit error.
/// Hard quota, pacing, daily turn, team pool, billing, and API-key credit limits
/// return `None` so they are surfaced calmly instead of triggering an auto-retry loop.
pub(crate) fn parse_rate_limit_error(error: &str) -> Option<Duration> {
    if crate::provider::parse_failover_prompt_message(error).is_some() {
        return None;
    }
    if rayucode_provider_core::is_definitive_usage_exhaustion(error) {
        return None;
    }
    if let Some(notice) = crate::rayu::extract_turn_notice_from_text(error)
        && !notice.transient
    {
        return None;
    }
    let error_lower = error.to_lowercase();

    if !error_lower.contains("rate limit")
        && !error_lower.contains("rate_limit")
        && !error_lower.contains("429")
        && !error_lower.contains("too many requests")
        && !error_lower.contains("hit your limit")
    {
        return None;
    }

    // A compact JSON object is one whitespace token. Scanning its digits can
    // miss retry_after_seconds entirely or accidentally pick max_rpm instead.
    if error.contains("\"retry_after_seconds\"") {
        // Invalid structured delays stay invalid rather than falling through
        // to a loose numeric scan, which could mistake -1 for one second.
        return structured_retry_after_seconds(error)
            .map(|secs| Duration::from_secs(secs.min(MAX_TURN_HOLD_SECS)));
    }

    if let Some(idx) = error_lower.find("retry") {
        let after = &error_lower[idx..];
        if let Some(duration) = parse_keyword_duration(after) {
            return Some(duration);
        }
    }

    if let Some(idx) = error_lower.find("resets") {
        let after = &error_lower[idx..];
        for word in after.split_whitespace() {
            let word = word.trim_matches(|c: char| c == '·' || c == ' ');
            if (word.ends_with("am") || word.ends_with("pm"))
                && let Some(duration) = parse_clock_time_to_duration(word)
            {
                return Some(duration);
            }
        }
    }

    if let Some(idx) = error_lower.find("reset") {
        let after = &error_lower[idx..];
        return parse_keyword_duration(after);
    }

    None
}

#[cfg(test)]
mod rate_limit_parse_tests {
    use super::parse_rate_limit_error;
    use std::time::Duration;

    #[test]
    fn account_pool_failover_prompt_never_schedules_same_account_retry() {
        let prompt = rayucode_provider_core::ProviderFailoverPrompt {
            from_provider: "claude".into(),
            from_label: "Anthropic".into(),
            to_provider: "openai".into(),
            to_label: "OpenAI".into(),
            target_route: None,
            reason: "429 rate limit exceeded; retry in 60 seconds".into(),
            estimated_input_chars: 400,
            estimated_input_tokens: 100,
        };
        assert_eq!(parse_rate_limit_error(&prompt.to_error_message()), None);
        assert_eq!(
            parse_rate_limit_error("429 rate limit exceeded; retry in 60 seconds"),
            Some(Duration::from_secs(60)),
        );
    }

    #[test]
    fn usage_limit_reset_in_days_does_not_schedule_bogus_short_retry() {
        // "30d" must not be misread as 30 seconds.
        let err = "Rate limited: The usage limit has been reached. Plan: team. \
                   Resets in 30d 4h 29m (2026-08-21 04:31 UTC).";
        assert_eq!(parse_rate_limit_error(err), None);
    }

    #[test]
    fn rayu_hard_limits_with_spaced_hours_or_days_never_auto_retry_as_seconds() {
        for err in [
            "You've used this weekly credit allowance (HTTP 429). Resets in about 2 days.",
            "You've used this session credit allowance (HTTP 429). Resets in about 5 hours.",
            "You've reached your plan's daily turn limit (HTTP 429). It resets in about 5 hours.",
            "Your team's credit pool is exhausted (HTTP 429). Resets in about 2 days.",
            "You've reached your plan's credit limit for this billing period (HTTP 429). Renews in about 12 days.",
            "Rayu API key credit limit (50 credits) reached for this billing period (HTTP 429).",
            "Your team has no active credit plan (HTTP 402).",
        ] {
            assert_eq!(
                parse_rate_limit_error(err),
                None,
                "hard Rayu limit must NEVER schedule an auto-retry: {err}"
            );
        }
    }

    #[test]
    fn transient_spaced_minutes_parse_as_minutes_not_seconds() {
        let err = "Too many requests in a short window (HTTP 429) — this is a rate limit, not your credit balance. Retry in about 1 minute.";
        assert_eq!(parse_rate_limit_error(err), Some(Duration::from_secs(60)));
        let err_hrs = "429 rate limit exceeded. Resets in about 2 hours.";
        assert_eq!(
            parse_rate_limit_error(err_hrs),
            Some(Duration::from_secs(2 * 3_600))
        );
    }

    #[test]
    fn unit_suffixed_reset_within_a_day_is_parsed() {
        let err = "429 rate limit exceeded. Resets in 2h 5m.";
        assert_eq!(
            parse_rate_limit_error(err),
            Some(Duration::from_secs(2 * 3600 + 5 * 60))
        );
    }

    #[test]
    fn plain_retry_seconds_still_parse() {
        let err = "429 Too Many Requests: retry after 30 seconds";
        assert_eq!(parse_rate_limit_error(err), Some(Duration::from_secs(30)));
    }

    #[test]
    fn openference_json_retry_after_seconds_is_parsed() {
        let err = "OpenAI-compatible chat request failed\n  status: 429 Too Many Requests\n  response: {\"error\":\"Rate limit exceeded. Too many requests per minute.\",\"type\":\"rate_limit_error\",\"code\":\"rate_limit_exceeded\",\"retry_after_seconds\":2,\"max_rpm\":25}\nHint: check network connectivity";
        assert_eq!(parse_rate_limit_error(err), Some(Duration::from_secs(2)));
    }

    #[test]
    fn invalid_json_retry_after_does_not_use_max_rpm() {
        for value in ["-1", "null", "true", "\"soon\""] {
            let err = format!(
                "status: 429 Too Many Requests\n  response: {{\"retry_after_seconds\": {value}, \"max_rpm\": 25}}"
            );
            assert_eq!(parse_rate_limit_error(&err), None, "{err}");
        }
    }
}
