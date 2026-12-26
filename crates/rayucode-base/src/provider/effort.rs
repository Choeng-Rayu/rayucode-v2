//! Shared route reasoning-effort capabilities for wire route enrichment and
//! subagent spawn normalization, so both compute identical ladders and defaults.

/// Resolve the canonical provider hint for effort metadata: explicit provider
/// (or provider key) first unless empty/`auto`, falling back to the API method.
pub fn route_effort_provider_hint<'a>(
    provider: Option<&'a str>,
    api_method: Option<&'a str>,
) -> &'a str {
    match provider.map(str::trim).filter(|value| !value.is_empty()) {
        Some(value) if !value.eq_ignore_ascii_case("auto") => value,
        _ => api_method.map(str::trim).unwrap_or(""),
    }
}

/// Return `(supported_efforts, default_effort)` for a route from the shared
/// inferred reasoning ladder (no per-model catalog disk reads), matching wire
/// `ModelRouteInfo.supported_efforts` and `default_effort` exactly.
pub fn model_route_effort_capabilities(
    provider: Option<&str>,
    api_method: Option<&str>,
    model: &str,
) -> (Vec<String>, Option<String>) {
    let provider_hint = route_effort_provider_hint(provider, api_method);
    let cfg = crate::config::config();
    rayucode_provider_core::model_effort_ladder_and_default(
        provider_hint,
        model,
        cfg.provider.anthropic_reasoning_effort.as_deref(),
        cfg.provider.openai_reasoning_effort.as_deref(),
    )
}
