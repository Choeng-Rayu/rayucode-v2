use super::{ApiOutputConfig, ApiThinking, catalog};

pub(crate) fn rayu_max_output_tokens(model: &str, catalog_max: Option<u32>) -> u32 {
    if let Some(tokens) = catalog_max.filter(|t| *t > 0) {
        return tokens;
    }
    let m = model.to_ascii_lowercase();
    if (m.contains("deepseek-chat") && !m.contains("reason"))
        || m.contains("claude-3-5-")
        || m.contains("claude-3.5-")
    {
        8_192
    } else if m.contains("claude-3-haiku")
        || m.contains("claude-3-sonnet")
        || m.contains("claude-3-opus")
    {
        4_096
    } else if m.contains("gpt-4o") || m.contains("gpt-4-turbo") {
        16_384
    } else if m.contains("claude-")
        || m.contains("gpt-5")
        || m.contains("gemini-2.5")
        || m.contains("gemini-3")
        || m.contains("deepseek-reason")
        || m.contains("deepseek-r1")
        || m.contains("deepseek-v4")
    {
        64_000
    } else {
        32_768
    }
}

pub(crate) fn normalize_rayu_effort(effort: &str) -> Option<&'static str> {
    match effort.trim().to_ascii_lowercase().as_str() {
        "none" | "off" | "disabled" => Some("none"),
        "minimal" => Some("minimal"),
        "low" => Some("low"),
        "medium" | "med" => Some("medium"),
        "high" => Some("high"),
        "xhigh" => Some("xhigh"),
        "max" => Some("max"),
        "swarm" => Some("swarm"),
        _ => None,
    }
}

pub(crate) fn build_thinking_and_effort(
    model: &str,
    stored_effort: Option<&str>,
    supports_reasoning: Option<bool>,
    max_tokens: u32,
) -> (Option<ApiThinking>, Option<ApiOutputConfig>) {
    if supports_reasoning == Some(false) {
        return (None, None);
    }
    let Some(raw) = stored_effort else {
        return (None, None);
    };
    let resolved = if raw.eq_ignore_ascii_case("swarm") {
        rayucode_base::prompt::swarm_root_reasoning_effort("swarm").unwrap_or("high")
    } else {
        raw
    };
    let Some(effort) = normalize_rayu_effort(resolved) else {
        return (None, None);
    };
    if effort == "none" {
        // Send only `thinking: {type: "disabled"}` (never `output_config.effort: "none"`,
        // which first-party Anthropic and Bedrock reject with HTTP 400). Every gateway
        // adapter recognizes `thinking.type == "disabled"` as explicit reasoning-off.
        return (Some(ApiThinking::Disabled), None);
    }

    let is_claude = model.to_ascii_lowercase().contains("claude-");
    if is_claude {
        let caps = rayucode_provider_core::anthropic_reasoning_caps(model);
        if caps.adaptive_thinking {
            let wire_effort = match effort {
                "minimal" => "low",
                "xhigh" if !caps.xhigh_effort => "high",
                "max" if !caps.max_effort => "high",
                other => other,
            };
            return (
                Some(ApiThinking::Adaptive {
                    display: Some("summarized"),
                    block_binding: None,
                }),
                Some(ApiOutputConfig {
                    effort: wire_effort.to_string(),
                }),
            );
        }
        let raw_budget: u32 = match effort {
            "minimal" => 1_024,
            "low" => 2_048,
            "medium" => 8_192,
            "high" => 16_384,
            "xhigh" => 24_576,
            "max" => 32_768,
            _ => 8_192,
        };
        let ceiling = max_tokens.saturating_sub(1_024).max(1_024);
        let budget_tokens = raw_budget.min(ceiling);
        let output_config = if caps.output_effort {
            let wire_effort = match effort {
                "minimal" => "low",
                "xhigh" if !caps.xhigh_effort => "high",
                "max" if !caps.max_effort => "high",
                other => other,
            };
            Some(ApiOutputConfig {
                effort: wire_effort.to_string(),
            })
        } else {
            None
        };
        return (Some(ApiThinking::Enabled { budget_tokens }), output_config);
    }

    let raw_budget: u32 = match effort {
        "minimal" => 1_024,
        "low" => 2_048,
        "medium" => 8_192,
        "high" => 16_384,
        "xhigh" => 24_576,
        "max" => 32_768,
        _ => 8_192,
    };
    // Anthropic/Bedrock/DeepSeek require `max_tokens > thinking.budget_tokens`.
    let ceiling = max_tokens.saturating_sub(1_024).max(1_024);
    let budget_tokens = raw_budget.min(ceiling);
    (
        Some(ApiThinking::Enabled { budget_tokens }),
        Some(ApiOutputConfig {
            effort: effort.to_string(),
        }),
    )
}

pub(crate) fn format_credit_multiplier(mult: f64) -> String {
    let rounded = (mult * 100.0).round() / 100.0;
    if (rounded - rounded.round()).abs() < 1e-6 {
        format!("{}", rounded.round() as i64)
    } else {
        let s = format!("{rounded:.2}");
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    }
}

pub(crate) fn format_discount_percent(discount_percent: Option<u8>) -> Option<String> {
    let pct = discount_percent.filter(|pct| *pct > 0 && *pct <= 100)?;
    Some(format!("{pct}% off"))
}

fn contains_discount_token(lower: &str, needle: &str) -> bool {
    let mut search_from = 0;
    while let Some(offset) = lower[search_from..].find(needle) {
        let start = search_from + offset;
        let prev_is_digit = lower[..start]
            .chars()
            .next_back()
            .is_some_and(|ch| ch.is_ascii_digit());
        if !prev_is_digit {
            return true;
        }
        search_from = start + needle.len();
    }
    false
}

fn description_mentions_discount(desc: &str, pct: u8) -> bool {
    let lower = desc.to_ascii_lowercase();
    let off = format!("{pct}% off");
    let discount_prefix = format!("discount {pct}%");
    contains_discount_token(&lower, &off) || lower.contains(&discount_prefix)
}

pub(crate) fn format_context_tokens(ctx: u64) -> String {
    if ctx >= 1_000_000 {
        if ctx.is_multiple_of(1_000_000) || (1_000_000..=1_060_000).contains(&ctx) {
            format!("{}M ctx", (ctx as f64 / 1_000_000.0).round() as u64)
        } else {
            let m = ctx as f64 / 1_000_000.0;
            let s = format!("{m:.1}");
            format!("{}M ctx", s.trim_end_matches(".0"))
        }
    } else if ctx >= 1_000 {
        format!("{}K ctx", ctx / 1_000)
    } else {
        format!("{ctx} ctx")
    }
}

/// Build the legacy detail and the picker copy from the same catalog fields.
pub(crate) fn format_rayu_route_details(
    model: &catalog::RayuCatalogModel,
) -> (String, rayucode_provider_core::ModelRoutePresentation) {
    let mut parts = Vec::new();
    let discount_label = format_discount_percent(model.discount_percent);
    let mut append_discount = discount_label.is_some();
    if let Some(desc) = model
        .description
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if let Some(pct) = model.discount_percent
            && description_mentions_discount(desc, pct)
        {
            append_discount = false;
        }
        parts.push(desc.to_string());
    } else if let Some(mult) = model
        .credit_multiplier
        .filter(|m| m.is_finite() && (*m > 0.0 || (*m == 0.0 && discount_label.is_some())))
    {
        parts.push(format!("Credits x{}", format_credit_multiplier(mult)));
    }
    if append_discount && let Some(discount) = discount_label {
        parts.push(discount);
    }
    let label = model
        .label
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let mut legacy = parts.clone();
    legacy.push("rayu-hosted".to_string());
    legacy.extend(label.map(str::to_string));
    if let Some(ctx) = model
        .context_window
        .or(model.max_input_tokens)
        .filter(|w| *w > 0)
    {
        let context = format_context_tokens(ctx);
        legacy.push(context.clone());
        parts.push(context);
    }
    if model.supports_tools == Some(false) {
        legacy.push("no tools".to_string());
        parts.push("no tools".to_string());
    }
    let mut detail = parts.join(" · ");
    let mut legacy = legacy.join(" · ");
    if !model.usable {
        let status = match model.access_status.as_deref() {
            Some("request_required") | Some("request_rejected") => {
                "(no permission — request RayuCode team)"
            }
            Some("request_pending") => "(access request pending RayuCode team review)",
            Some("policy_acceptance_required") => "(accept Terms & Conditions before first use)",
            Some("permission_required") | Some("denied") => {
                "(no permission — contact RayuCode team)"
            }
            _ => "(visible, not included in your plan)",
        };
        for text in [&mut legacy, &mut detail] {
            if !text.is_empty() {
                text.push(' ');
            }
            text.push_str(status);
        }
    }
    (
        legacy,
        rayucode_provider_core::ModelRoutePresentation::rayu(&model.id, label, &detail),
    )
}
