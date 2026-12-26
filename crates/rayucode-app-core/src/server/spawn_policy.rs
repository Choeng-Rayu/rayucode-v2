use super::*;

/// Resolve the effective subagent spawn effort: the single highest-priority
/// configured pin (explicit spawn > chat override > persona > global), falling
/// back to the target model default when that pin is unsupported (or unset for
/// Desktop/VS Code with route metadata), never a lower-priority pin.
pub(in crate::server) fn resolve_subagent_effort_for_model(
    explicit_effort: Option<&str>,
    session_effort_override: Option<&str>,
    persona_effort: Option<&str>,
    configured_swarm_effort: Option<&str>,
    provider_key: Option<&str>,
    route_api_method: Option<&str>,
    model: Option<&str>,
    product: rayucode_core::product::Product,
) -> Option<String> {
    let requested = [
        explicit_effort,
        session_effort_override,
        persona_effort,
        configured_swarm_effort,
    ]
    .into_iter()
    .flatten()
    .map(str::trim)
    .find(|value| !value.is_empty());
    let (supported, default_effort) = crate::provider::model_route_effort_capabilities(
        provider_key,
        route_api_method,
        model.unwrap_or_default(),
    );
    // CLI historically accepts pins on unknown routes and defaults to low.
    if product == rayucode_core::product::Product::Cli
        && (supported.is_empty() || requested.is_none())
    {
        return Some(requested.unwrap_or("low").to_owned());
    }
    requested
        .and_then(rayucode_provider_core::canonical_reasoning_effort)
        .filter(|level| supported.iter().any(|candidate| candidate == *level))
        .map(str::to_owned)
        .or(default_effort)
}

/// Spawn mode for one swarm spawn. An explicit per-call mode wins, except
/// `auto`: a model passing `auto` expresses no preference, so the user's
/// configured `agents.swarm_spawn_mode` (inline by default) decides. Without
/// this, `auto` tried a visible window first and, from terminals rayu cannot
/// target (VS Code, Cursor), opened a separate terminal app instead of the
/// inline gallery the user configured. Configuring `auto` still works.
pub(in crate::server) fn resolve_swarm_spawn_mode(
    requested: Option<SwarmSpawnMode>,
    configured: SwarmSpawnMode,
) -> SwarmSpawnMode {
    match requested {
        Some(SwarmSpawnMode::Auto) | None => configured,
        Some(mode) => mode,
    }
}

pub fn is_inherit_sentinel(model: &str) -> bool {
    let trimmed = model.trim();
    trimmed.eq_ignore_ascii_case("inherit") || trimmed.eq_ignore_ascii_case("coordinator")
}

/// True when a saved or command value explicitly asks to clear a saved pin
/// (returning to the next precedence layer: global config or Rayu default).
/// Note: `"inherit"` is intentionally NOT a clear sentinel — it is an explicit
/// choice to inherit the parent/coordinator model even when a global pin or
/// Rayu admin default exists.
pub fn is_clear_default_sentinel(model: &str) -> bool {
    matches!(
        model.trim().to_ascii_lowercase().as_str(),
        "default" | "reset" | "clear" | "none"
    )
}

/// Selection that inherits the coordinator's model, provider key, and route.
pub(super) fn inherit_coordinator_selection(
    coordinator: &CoordinatorSpawnIdentity,
) -> SwarmSpawnSelection {
    SwarmSpawnSelection {
        model: coordinator.model.clone(),
        provider_key: coordinator
            .provider_key
            .clone()
            .or_else(|| provider_key_for_spawn_model(coordinator.model.as_deref(), None)),
        route_api_method: coordinator.route_api_method.clone(),
    }
}
