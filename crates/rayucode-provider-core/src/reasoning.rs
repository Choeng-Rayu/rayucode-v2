//! Shared reasoning-effort ladders.
//!
//! Keep these in provider-core so provider runtimes and UI clients expose the
//! same ordered values. `swarm` is a RayuCode UI sentinel rather than a
//! wire-level provider value, but it belongs in the selectable ladder.

/// OpenAI Responses API effort levels, followed by RayuCode's swarm mode.
pub const OPENAI_SELECTABLE_EFFORTS: &[&str] = &[
    "none", "minimal", "low", "medium", "high", "xhigh", "max", "swarm",
];

/// OpenRouter's unified reasoning effort levels.
///
/// OpenRouter currently treats `max` as an alias for `xhigh`, so it is not a
/// separate rung in this ladder.
pub const OPENROUTER_SELECTABLE_EFFORTS: &[&str] =
    &["none", "minimal", "low", "medium", "high", "xhigh", "swarm"];

/// Direct DeepSeek effort levels, followed by RayuCode's swarm mode.
pub const DEEPSEEK_SELECTABLE_EFFORTS: &[&str] = &["none", "low", "medium", "high", "max", "swarm"];

/// Rayu hosted gateway effort levels (translated per upstream model family by the gateway).
pub const RAYU_SELECTABLE_EFFORTS: &[&str] = &[
    "none", "minimal", "low", "medium", "high", "xhigh", "max", "swarm",
];

/// Convert a provider-advertised OpenAI/OpenRouter effort into the canonical
/// static value used by the provider trait.
pub fn canonical_reasoning_effort(value: &str) -> Option<&'static str> {
    match value.trim().to_ascii_lowercase().as_str() {
        "none" => Some("none"),
        "minimal" => Some("minimal"),
        "low" => Some("low"),
        "medium" => Some("medium"),
        "high" => Some("high"),
        "xhigh" => Some("xhigh"),
        "max" => Some("max"),
        _ => None,
    }
}

fn is_non_effort_provider(provider: &str) -> bool {
    provider.contains("cursor")
        || provider.contains("antigravity")
        || provider.contains("gemini")
        || provider.contains("grok")
        || provider.contains("bedrock")
}

fn openai_inferred_efforts(model: &str) -> Vec<&'static str> {
    let canonical = crate::model_id::canonical(model);
    // Platform-API-only GPT Pro models match OpenAIProvider::available_efforts:
    // gpt-5-pro accepts only `high`; newer pro generations accept medium/high/xhigh.
    if crate::is_openai_api_only_pro_model(&canonical) {
        return if canonical.starts_with("gpt-5-pro") {
            vec!["high", "swarm"]
        } else {
            vec!["medium", "high", "xhigh", "swarm"]
        };
    }
    OPENAI_SELECTABLE_EFFORTS.to_vec()
}

/// Infer the selectable effort ladder when only provider/model identity is
/// available, such as in a remote TUI session.
pub fn inferred_reasoning_efforts(
    provider_name: Option<&str>,
    model_name: Option<&str>,
) -> Vec<&'static str> {
    let provider = provider_name
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    let model = model_name.unwrap_or_default().trim().to_ascii_lowercase();

    // Providers that do not dispatch `set_reasoning_effort` in `MultiProvider`
    // must never fall through to model-name heuristics (`claude-*`, `gpt-*`, etc.).
    if is_non_effort_provider(&provider) {
        return Vec::new();
    }

    if provider.contains("rayu") {
        return RAYU_SELECTABLE_EFFORTS.to_vec();
    }

    if provider.contains("openrouter") {
        return OPENROUTER_SELECTABLE_EFFORTS.to_vec();
    }

    if provider.contains("deepseek") || model.contains("deepseek") {
        return DEEPSEEK_SELECTABLE_EFFORTS.to_vec();
    }

    if provider.contains("z.ai") || provider == "zai" || model.starts_with("glm-") {
        return OPENAI_SELECTABLE_EFFORTS.to_vec();
    }

    let is_openai_model = model.starts_with("gpt-")
        || model.starts_with("o1")
        || model.starts_with("o3")
        || model.starts_with("o4")
        || model.starts_with("o5");
    if provider.contains("openai-compatible") {
        return if is_openai_model {
            openai_inferred_efforts(&model)
        } else {
            Vec::new()
        };
    }

    let is_anthropic = provider.contains("anthropic")
        || provider.contains("claude")
        || model.starts_with("claude-");
    if is_anthropic {
        let caps = crate::anthropic_reasoning_caps(&model);
        if !caps.supports_reasoning_effort() {
            return Vec::new();
        }
        let mut efforts = vec!["none", "low", "medium", "high"];
        if caps.xhigh_effort {
            efforts.push("xhigh");
        }
        if caps.max_effort {
            efforts.push("max");
        }
        efforts.push("swarm");
        return efforts;
    }

    let is_openai = provider.contains("openai") || provider.contains("codex") || is_openai_model;
    if is_openai {
        return openai_inferred_efforts(&model);
    }

    Vec::new()
}

/// Compute the selectable wire effort ladder (excluding `swarm*` sentinels) and
/// default effort for a route. Shared by wire `ModelRouteInfo` enrichment and
/// subagent spawn effort normalization so both use identical defaults.
pub fn model_effort_ladder_and_default(
    provider_hint: &str,
    model: &str,
    anthropic_config_default: Option<&str>,
    openai_config_default: Option<&str>,
) -> (Vec<String>, Option<String>) {
    let efforts: Vec<String> = inferred_reasoning_efforts(Some(provider_hint), Some(model))
        .into_iter()
        .filter(|effort| !effort.starts_with("swarm"))
        .map(str::to_string)
        .collect();

    let default_effort = if efforts.is_empty() {
        None
    } else {
        let lower_provider = provider_hint.trim().to_ascii_lowercase();
        let lower_model = model.trim().to_ascii_lowercase();

        let is_rayu = lower_provider.contains("rayu");
        let is_openrouter_or_compat = lower_provider.contains("openrouter")
            || lower_provider.contains("deepseek")
            || lower_provider.contains("copilot")
            || lower_provider.contains("openai-compatible")
            || lower_provider.contains("z.ai")
            || lower_provider == "zai";
        let is_anthropic = !is_rayu
            && !is_openrouter_or_compat
            && (lower_provider.contains("anthropic")
                || lower_provider.contains("claude")
                || (lower_provider.is_empty() && lower_model.starts_with("claude-")));
        let is_openai = !is_rayu
            && !is_openrouter_or_compat
            && (lower_provider.contains("openai")
                || lower_provider.contains("codex")
                || (lower_provider.is_empty()
                    && (lower_model.starts_with("gpt-")
                        || lower_model.starts_with("o1")
                        || lower_model.starts_with("o3")
                        || lower_model.starts_with("o4")
                        || lower_model.starts_with("o5"))));

        let configured = if is_anthropic {
            anthropic_config_default
        } else if is_openai {
            openai_config_default
        } else {
            None
        };

        // DeepSeek thinks at "high" when no level is sent, which is what the CLI
        // does. The apps always send one, so they start at the same level.
        let default_order: &[&str] = if is_rayu && lower_model.contains("deepseek") {
            &["high", "medium"]
        } else if is_rayu || is_anthropic || is_openai {
            &["low", "medium"]
        } else {
            &["medium", "low"]
        };

        configured
            .and_then(|value| {
                efforts
                    .iter()
                    .find(|candidate| candidate.eq_ignore_ascii_case(value))
                    .cloned()
            })
            .or_else(|| {
                default_order.iter().find_map(|target| {
                    efforts
                        .iter()
                        .find(|candidate| candidate.as_str() == *target)
                        .cloned()
                })
            })
            .or_else(|| efforts.first().cloned())
    };

    (efforts, default_effort)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_ladders_preserve_distinct_max_semantics() {
        assert_eq!(
            inferred_reasoning_efforts(Some("openai"), Some("gpt-5.4")),
            OPENAI_SELECTABLE_EFFORTS
        );
        assert!(OPENAI_SELECTABLE_EFFORTS.contains(&"max"));
        assert!(OPENAI_SELECTABLE_EFFORTS.contains(&"minimal"));
        assert!(OPENROUTER_SELECTABLE_EFFORTS.contains(&"minimal"));
        assert!(!OPENROUTER_SELECTABLE_EFFORTS.contains(&"max"));
        assert!(DEEPSEEK_SELECTABLE_EFFORTS.contains(&"max"));
        assert_eq!(
            inferred_reasoning_efforts(Some("openai-compatible:custom"), Some("gpt-5.6")),
            OPENAI_SELECTABLE_EFFORTS,
            "direct OpenAI-compatible runtimes use the OpenAI reasoning_effort vocabulary"
        );
    }

    #[test]
    fn zai_and_glm_identities_expose_openai_efforts() {
        assert_eq!(
            inferred_reasoning_efforts(Some("Z.AI"), Some("glm-5.3")),
            OPENAI_SELECTABLE_EFFORTS
        );
        assert_eq!(
            inferred_reasoning_efforts(Some("openai-compatible:zai"), Some("glm-5.3-flash")),
            OPENAI_SELECTABLE_EFFORTS
        );
    }

    #[test]
    fn anthropic_ladder_comes_from_model_capabilities() {
        assert_eq!(
            inferred_reasoning_efforts(Some("anthropic"), Some("claude-sonnet-4-6")),
            vec!["none", "low", "medium", "high", "max", "swarm"]
        );
        assert_eq!(
            inferred_reasoning_efforts(Some("anthropic"), Some("claude-opus-4-7")),
            vec!["none", "low", "medium", "high", "xhigh", "max", "swarm"]
        );
        assert!(
            inferred_reasoning_efforts(Some("anthropic"), Some("claude-haiku-4-5")).is_empty(),
            "Haiku 4.5 does not support reasoning effort"
        );
    }

    #[test]
    fn non_effort_providers_never_fall_through_to_model_heuristics() {
        for provider in [
            "cursor",
            "Cursor",
            "antigravity",
            "Antigravity",
            "bedrock",
            "AWS Bedrock",
            "gemini",
            "Gemini",
            "grok",
            "Grok Build",
        ] {
            for model in [
                "claude-opus-4-7",
                "gpt-5.4",
                "gpt-5-pro",
                "deepseek-r1",
                "glm-5.3",
                "gemini-2.5-pro",
            ] {
                assert!(
                    inferred_reasoning_efforts(Some(provider), Some(model)).is_empty(),
                    "provider `{provider}` with model `{model}` must not advertise reasoning efforts"
                );
            }
        }
    }

    #[test]
    fn openai_pro_models_match_runtime_validation_ladders() {
        assert_eq!(
            inferred_reasoning_efforts(Some("openai"), Some("gpt-5-pro")),
            vec!["high", "swarm"]
        );
        assert_eq!(
            inferred_reasoning_efforts(Some("OpenAI"), Some("gpt-5-pro-2025-10-06")),
            vec!["high", "swarm"]
        );
        for pro_model in [
            "gpt-5.2-pro",
            "gpt-5.4-pro",
            "gpt-5.5-pro",
            "gpt-5.5-pro-2026-04-23",
            "gpt-5.6-pro",
        ] {
            assert_eq!(
                inferred_reasoning_efforts(Some("openai"), Some(pro_model)),
                vec!["medium", "high", "xhigh", "swarm"],
                "newer pro model `{pro_model}` should match OpenAIProvider::available_efforts"
            );
        }
        assert_eq!(
            inferred_reasoning_efforts(Some("openai-compatible:custom"), Some("gpt-5-pro")),
            vec!["high", "swarm"]
        );
        assert_eq!(
            inferred_reasoning_efforts(Some("openai"), Some("gpt-6.1-sol")),
            OPENAI_SELECTABLE_EFFORTS
        );
    }

    #[test]
    fn rayu_and_openrouter_hosted_routes_keep_expected_ladders() {
        assert_eq!(
            inferred_reasoning_efforts(Some("Rayu"), Some("claude-opus-4-7")),
            RAYU_SELECTABLE_EFFORTS
        );
        assert_eq!(
            inferred_reasoning_efforts(Some("rayu"), Some("gpt-5.4")),
            RAYU_SELECTABLE_EFFORTS
        );
        assert_eq!(
            inferred_reasoning_efforts(Some("OpenRouter"), Some("x-ai/grok-4")),
            OPENROUTER_SELECTABLE_EFFORTS
        );
        assert_eq!(
            inferred_reasoning_efforts(Some("openrouter"), Some("google/gemini-2.5-pro")),
            OPENROUTER_SELECTABLE_EFFORTS
        );
    }

    #[test]
    fn shared_ladder_matches_defaults() {
        let (pro, pro_default) = model_effort_ladder_and_default("openai", "gpt-5-pro", None, None);
        assert_eq!(pro, vec!["high"]);
        assert_eq!(pro_default.as_deref(), Some("high"));

        let (gpt, gpt_default) =
            model_effort_ladder_and_default("openai", "gpt-5.4", None, Some("medium"));
        assert!(gpt.contains(&"xhigh".to_string()));
        assert_eq!(gpt_default.as_deref(), Some("medium"));

        let (rayu, rayu_default) = model_effort_ladder_and_default("rayu", "rayu:model", None, None);
        assert!(!rayu.iter().any(|e| e.starts_with("swarm")));
        assert_eq!(rayu_default.as_deref(), Some("low"));

        let (none, none_default) =
            model_effort_ladder_and_default("anthropic", "claude-haiku-4-5", None, None);
        assert!(none.is_empty());
        assert_eq!(none_default, None);
    }
}
