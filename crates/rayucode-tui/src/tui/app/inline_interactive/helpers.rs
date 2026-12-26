use super::*;
use crate::tui::{AgentModelTarget, PickerEntry, PickerOption};

pub(super) fn model_names_match_for_route(
    route_model: &str,
    current_model: &str,
    api_method: &str,
) -> bool {
    if route_model == current_model {
        return true;
    }
    if api_method.eq_ignore_ascii_case(crate::rayu::RAYU_ROUTE_API_METHOD) {
        let bare_route = route_model.strip_prefix("rayu:").unwrap_or(route_model);
        let bare_current = current_model.strip_prefix("rayu:").unwrap_or(current_model);
        return bare_route == bare_current;
    }
    false
}

pub(super) fn extend_rayu_remote_routes(
    remote_available_entries: &[String],
    routes: &mut Vec<crate::provider::ModelRoute>,
) {
    // If the server already sent structured Rayu routes (standalone
    // RayuProvider or MultiProvider with Rayu + other providers), keep them
    // authoritative. Never clear routes and rebrand third-party OpenRouter
    // model IDs (e.g. `deepseek/deepseek-v4.1-flash:batch`) as fake Rayu
    // hosted routes.
    let has_authoritative_rayu_routes = routes.iter().any(|route| {
        route
            .api_method
            .eq_ignore_ascii_case(crate::rayu::RAYU_ROUTE_API_METHOD)
    });
    if has_authoritative_rayu_routes {
        return;
    }
    // Names-only Rayu snapshot or stale non-Rayu cache: synthesize Rayu routes
    // only for explicit `rayu:` entries when present, or bare Rayu model IDs
    // (never slash-namespaced OpenRouter IDs).
    let has_prefixed_rayu = remote_available_entries
        .iter()
        .any(|entry| entry.starts_with("rayu:"));
    let rayu_entries: Vec<String> = remote_available_entries
        .iter()
        .filter(|entry| {
            if has_prefixed_rayu {
                entry.starts_with("rayu:")
            } else {
                !entry.contains('/')
            }
        })
        .cloned()
        .collect();
    routes.clear();
    for route in crate::provider::remote_model_routes_fallback(
        Some(crate::rayu::RAYU_PROVIDER_DISPLAY_NAME),
        &rayu_entries,
    ) {
        routes.push(route);
    }
}

pub(super) fn slash_command_preview_filter(input: &str, commands: &[&str]) -> Option<String> {
    let trimmed = input.trim_start();
    for command in commands {
        if let Some(rest) = trimmed.strip_prefix(command) {
            if rest.is_empty() {
                return Some(String::new());
            }
            if rest
                .chars()
                .next()
                .map(|ch| ch.is_whitespace())
                .unwrap_or(false)
            {
                return Some(rest.trim_start().to_string());
            }
        }
    }
    None
}

pub(super) fn catchup_candidates(
    current_session_id: &str,
) -> Vec<crate::tui::session_picker::SessionInfo> {
    session_picker::load_sessions()
        .unwrap_or_default()
        .into_iter()
        .filter(|session| session.id != current_session_id && session.needs_catchup)
        .collect()
}

pub(super) fn catchup_queue_position(
    current_session_id: &str,
    session_id: &str,
) -> Option<(usize, usize)> {
    let candidates = catchup_candidates(current_session_id);
    let total = candidates.len();
    candidates
        .iter()
        .position(|session| session.id == session_id)
        .map(|idx| (idx + 1, total))
}

pub(super) fn agent_model_target_label(target: AgentModelTarget) -> &'static str {
    match target {
        AgentModelTarget::Swarm => "Subagent Model",
        AgentModelTarget::Review => "Code review",
        AgentModelTarget::Judge => "Judge",
        AgentModelTarget::Memory => "Memory extraction",
        AgentModelTarget::Ambient => "Ambient",
    }
}

pub(super) fn agent_model_target_slug(target: AgentModelTarget) -> &'static str {
    match target {
        AgentModelTarget::Swarm => "swarm",
        AgentModelTarget::Review => "review",
        AgentModelTarget::Judge => "judge",
        AgentModelTarget::Memory => "memory",
        AgentModelTarget::Ambient => "ambient",
    }
}

pub(super) fn agent_model_target_config_path(target: AgentModelTarget) -> &'static str {
    match target {
        AgentModelTarget::Swarm => "agents.swarm_model",
        AgentModelTarget::Review => "autoreview.model",
        AgentModelTarget::Judge => "autojudge.model",
        AgentModelTarget::Memory => "agents.memory_model",
        AgentModelTarget::Ambient => "ambient.model",
    }
}

pub(super) fn load_agent_model_override(target: AgentModelTarget) -> Option<String> {
    let cfg = crate::config::Config::load();
    match target {
        AgentModelTarget::Swarm => cfg.agents.swarm_model,
        AgentModelTarget::Review => cfg.autoreview.model,
        AgentModelTarget::Judge => cfg.autojudge.model,
        AgentModelTarget::Memory => cfg.agents.memory_model,
        AgentModelTarget::Ambient => cfg.ambient.model,
    }
}

pub(super) fn save_agent_model_override(
    target: AgentModelTarget,
    model: Option<&str>,
) -> anyhow::Result<()> {
    crate::config::Config::set_agent_model_default(agent_model_target_slug(target), model)
}

pub(super) fn model_entry_base_name(entry: &PickerEntry) -> String {
    if entry.effort.is_some() {
        entry
            .name
            .rsplit_once(" (")
            .map(|(base, _)| base.to_string())
            .unwrap_or_else(|| entry.name.clone())
    } else {
        entry.name.clone()
    }
}

pub(super) fn openrouter_route_model_id(model: &str) -> String {
    crate::provider::openrouter_catalog_model_id(model).unwrap_or_else(|| model.to_string())
}

pub(super) fn picker_route_model_spec(entry: &PickerEntry, route: &PickerOption) -> String {
    if rayucode_provider_core::oauth_account_label(&route.api_method).is_some() {
        return picker_route_selection(entry, route).routed_model_spec();
    }
    let bare_name = model_entry_base_name(entry);
    let api_method = crate::provider::ModelRouteApiMethod::parse(&route.api_method);
    match api_method {
        crate::provider::ModelRouteApiMethod::Copilot => format!("copilot:{}", bare_name),
        crate::provider::ModelRouteApiMethod::GrokBuild => {
            crate::provider::grok_build_model_spec(&bare_name)
        }
        crate::provider::ModelRouteApiMethod::Rayu => {
            format!(
                "rayu:{}",
                bare_name.strip_prefix("rayu:").unwrap_or(&bare_name)
            )
        }
        crate::provider::ModelRouteApiMethod::ClaudeOAuth => {
            format!("claude-oauth:{}", bare_name)
        }
        crate::provider::ModelRouteApiMethod::AnthropicApiKey if route.provider == "Anthropic" => {
            format!("claude-api:{}", bare_name)
        }
        crate::provider::ModelRouteApiMethod::Cursor => format!("cursor:{}", bare_name),
        crate::provider::ModelRouteApiMethod::Bedrock => format!("bedrock:{}", bare_name),
        crate::provider::ModelRouteApiMethod::OpenAIApiKey => format!("openai-api:{}", bare_name),
        crate::provider::ModelRouteApiMethod::OpenAIOAuth => {
            format!("openai-oauth:{}", bare_name)
        }
        _ if route.provider == "Antigravity" => format!("antigravity:{}", bare_name),
        crate::provider::ModelRouteApiMethod::OpenAiCompatible { .. } => {
            if let Some(profile_id) = openai_compatible_profile_id_for_route(route) {
                format!("{}:{}", profile_id, bare_name)
            } else {
                bare_name
            }
        }
        crate::provider::ModelRouteApiMethod::OpenRouter if route.provider != "auto" => format!(
            "{}@{}",
            openrouter_route_model_id(&bare_name),
            route.provider
        ),
        _ => bare_name,
    }
}

pub(super) fn picker_route_selection(
    entry: &PickerEntry,
    route: &PickerOption,
) -> crate::provider::RouteSelection {
    crate::provider::RouteSelection::from_model_route(&crate::provider::ModelRoute {
        model: model_entry_base_name(entry),
        provider: route.provider.clone(),
        api_method: route.api_method.clone(),
        available: route.available,
        presentation: route.presentation.clone(),
        detail: route.detail.clone(),
        usage: None,
        cheapness: None,
        access: None,
    })
}

pub(super) fn openai_compatible_profile_id_for_route(route: &PickerOption) -> Option<String> {
    match crate::provider::ModelRouteApiMethod::parse(&route.api_method) {
        crate::provider::ModelRouteApiMethod::OpenAiCompatible {
            profile_id: Some(profile_id),
        } => Some(profile_id),
        crate::provider::ModelRouteApiMethod::OpenAiCompatible { profile_id: None } => {
            crate::provider_catalog::openai_compatible_profile_id_for_display_name(&route.provider)
                .map(ToOwned::to_owned)
        }
        _ => None,
    }
}

pub(super) fn model_entry_saved_spec(entry: &PickerEntry) -> String {
    let route = entry.options.get(entry.selected_option);
    if entry.name == "inherit coordinator"
        || entry.name == "Inherit main model"
        || route.is_some_and(|option| option.provider == "inherit")
    {
        return "inherit".to_string();
    }
    if route.is_some_and(|option| option.api_method == "agent_profile") {
        return entry.name.clone();
    }
    let bare_name = model_entry_base_name(entry);
    if let Some(route) = route {
        picker_route_model_spec(entry, route)
    } else {
        bare_name
    }
}

pub(super) fn agent_model_inherit_fallback_label(target: AgentModelTarget) -> &'static str {
    match target {
        AgentModelTarget::Memory => "extraction auto-select",
        AgentModelTarget::Swarm
        | AgentModelTarget::Review
        | AgentModelTarget::Judge
        | AgentModelTarget::Ambient => "provider default",
    }
}

pub(super) fn normalize_agent_model_summary(
    target: AgentModelTarget,
    summary: Option<String>,
) -> String {
    let fallback = agent_model_inherit_fallback_label(target);
    let Some(summary) = summary.map(|value| value.trim().to_string()) else {
        return fallback.to_string();
    };
    if summary.is_empty() {
        return fallback.to_string();
    }

    match summary.to_ascii_lowercase().as_str() {
        "unknown" | "(unknown)" | "unknown model" => fallback.to_string(),
        "(provider default)" => "provider default".to_string(),
        "sidecar auto-select" | "(sidecar auto-select)" | "(extraction auto-select)" => {
            "extraction auto-select".to_string()
        }
        _ => summary,
    }
}

pub(in crate::tui::app) fn tui_coordinator_identity(
    app: &App,
) -> crate::server::CoordinatorSpawnIdentity {
    let provider_name = app
        .remote_provider_name
        .as_deref()
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(|| app.provider.name());
    let model = app
        .remote_provider_model
        .clone()
        .filter(|m| !m.trim().is_empty() && !m.eq_ignore_ascii_case("unknown"))
        .or_else(|| {
            app.session
                .model
                .clone()
                .filter(|m| !m.trim().is_empty() && !m.eq_ignore_ascii_case("unknown"))
        })
        .or_else(|| {
            let live = app.provider.model();
            (!live.trim().is_empty() && !live.eq_ignore_ascii_case("unknown")).then_some(live)
        });
    let provider_key = app.session.provider_key.clone();
    let route_api_method = app.session.route_api_method.clone();
    let is_rayu_hosted = provider_name.eq_ignore_ascii_case("rayu")
        || provider_key
            .as_deref()
            .is_some_and(|k| k.eq_ignore_ascii_case("rayu"))
        || route_api_method
            .as_deref()
            .is_some_and(|r| r.eq_ignore_ascii_case("rayu"));
    crate::server::CoordinatorSpawnIdentity {
        model,
        provider_key,
        route_api_method,
        is_canary: false,
        client_product: crate::product::Product::current(),
        is_rayu_hosted,
    }
}

pub(in crate::tui::app) fn resolve_tui_subagent_model_decision(
    app: &App,
    global_scope: bool,
    clear_current_scope: bool,
) -> (
    anyhow::Result<crate::server::SubagentModelDecision>,
    Option<crate::server::LegacySubagentModelConflict>,
) {
    let coordinator = tui_coordinator_identity(app);
    let config = crate::config::Config::load();
    let session_id = app.agent_models_session_id();
    let clear_session = global_scope || clear_current_scope;
    let clear_global = global_scope && clear_current_scope;
    let profiles = if global_scope {
        config.agents.profiles.clone()
    } else {
        crate::session::effective_agent_profiles_for(&session_id)
    };
    // Read raw saved choices without pre-resolving profile references so
    // profile names, profile effort, and conflict comparisons stay exact.
    let session_override = if clear_session {
        None
    } else {
        app.session
            .raw_agent_model_override_for(&session_id, "swarm")
    };
    let legacy_session =
        if clear_session || crate::session::Session::swarm_override_is_synced(&session_id) {
            None
        } else {
            app.session
                .subagent_model
                .clone()
                .map(|m| m.trim().to_string())
                .filter(|m| !m.is_empty())
        };
    let conflict = match (session_override.as_deref(), legacy_session.as_deref()) {
        (Some(canonical), Some(legacy)) if canonical != legacy => {
            Some(crate::server::LegacySubagentModelConflict {
                canonical: canonical.to_string(),
                legacy: legacy.to_string(),
            })
        }
        _ => None,
    };
    let global_swarm_model = if clear_global {
        None
    } else {
        config.agents.swarm_model.clone()
    };
    let rayu_admin_default = crate::server::hosted_default_subagent_model_for_provider(
        app.provider.as_ref(),
        coordinator.client_product,
    );
    let decision = crate::server::resolve_subagent_model_decision(
        &crate::server::SubagentModelResolutionInput {
            explicit_human_model: None,
            explicit_effort: None,
            session_effort_override: crate::session::Session::read_subagent_effort(&app.session.id).as_deref(),
            session_swarm_override: session_override.as_deref(),
            legacy_session_subagent_model: legacy_session.as_deref(),
            global_swarm_model: global_swarm_model.as_deref(),
            configured_swarm_effort: config.agents.swarm_effort.as_deref(),
            profiles: &profiles,
            coordinator: &coordinator,
            rayu_admin_default,
        },
    );
    (decision, conflict)
}

pub(in crate::tui::app) fn format_subagent_decision_short(
    decision: &crate::server::SubagentModelDecision,
) -> String {
    let Some(model) = decision.model.as_deref().filter(|m| !m.trim().is_empty()) else {
        return "provider default".to_string();
    };
    let source = decision.source.label();
    match (decision.profile_name.as_deref(), decision.fallback_reason) {
        (Some(profile), _) => format!("{model} (profile:{profile}, {source})"),
        (None, Some(reason)) => format!("{model} ({source}; {})", reason.summary()),
        (None, None) => format!("{model} ({source})"),
    }
}

pub(in crate::tui::app) fn format_subagent_decision_status(
    app: &App,
    global_scope: bool,
) -> String {
    let (result, conflict) = resolve_tui_subagent_model_decision(app, global_scope, false);
    let scope_label = if global_scope { "global" } else { "session" };
    let mut lines = Vec::new();
    match result {
        Ok(decision) => {
            let effective = format_subagent_decision_short(&decision);
            lines.push(format!(
                "Effective subagent model [{scope_label}]: {effective}"
            ));
            if let Some(effort) = decision.effort.as_deref() {
                lines.push(format!("Reasoning effort: {effort}"));
            }
            if let Some(reason) = decision.fallback_reason {
                lines.push(format!("Fallback: {}", reason.summary()));
            }
        }
        Err(error) => {
            lines.push(format!(
                "Subagent model [{scope_label}] is invalid or inaccessible: {error}"
            ));
        }
    }
    if let Some(conflict) = conflict {
        lines.push(format!(
            "Conflict detected: session swarm override `{}` overrides legacy subagent_model `{}` (saving or clearing will unify both).",
            conflict.canonical, conflict.legacy
        ));
    }
    lines.push(
        "Use /subagent-model to open the picker, /subagent-model default to clear, /subagent-model inherit to inherit main model, or /subagent-model global to edit global default.".to_string(),
    );
    lines.join("\n")
}

pub(super) fn agent_model_default_summary(target: AgentModelTarget, app: &App) -> String {
    if target == AgentModelTarget::Swarm {
        let (result, _) =
            resolve_tui_subagent_model_decision(app, app.agent_models_global_scope, true);
        return match result {
            Ok(decision) => format_subagent_decision_short(&decision),
            Err(error) => format!("invalid ({error})"),
        };
    }
    let summary = match target {
        AgentModelTarget::Swarm => unreachable!(),
        AgentModelTarget::Review => load_agent_model_override(target)
            .or_else(|| super::commands::preferred_one_shot_review_override().map(|(m, _)| m))
            .or_else(|| app.session.model.clone())
            .or_else(|| Some(app.provider.model())),
        AgentModelTarget::Judge => load_agent_model_override(target)
            .or_else(|| super::commands::preferred_one_shot_review_override().map(|(m, _)| m))
            .or_else(|| app.session.model.clone())
            .or_else(|| Some(app.provider.model())),
        AgentModelTarget::Memory => load_agent_model_override(target),
        AgentModelTarget::Ambient => load_agent_model_override(target),
    };

    normalize_agent_model_summary(target, summary)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::{PickerAction, PickerEntry, PickerOption};

    #[test]
    fn memory_model_picker_describes_extraction_not_recall() {
        let target = AgentModelTarget::Memory;
        assert_eq!(agent_model_target_label(target), "Memory extraction");
        assert_eq!(
            agent_model_target_config_path(target),
            "agents.memory_model"
        );
        assert_eq!(agent_model_target_slug(target), "memory");
        for summary in [
            None,
            Some(""),
            Some("unknown"),
            Some("(sidecar auto-select)"),
        ] {
            assert_eq!(
                normalize_agent_model_summary(target, summary.map(str::to_string)),
                "extraction auto-select"
            );
        }
    }

    fn entry(model: &str, route: PickerOption) -> PickerEntry {
        PickerEntry {
            name: model.to_string(),
            options: vec![route],
            action: PickerAction::Model,
            selected_option: 0,
            is_current: false,
            is_default: false,
            is_favorite: false,
            recommended: false,
            recommendation_rank: 0,
            usage_score: 0,
            old: false,
            created_date: None,
            effort: None,
        }
    }

    fn route(provider: &str, api_method: &str) -> PickerOption {
        PickerOption {
            provider: provider.to_string(),
            api_method: api_method.to_string(),
            available: true,
            presentation: None,
            detail: String::new(),
            estimated_reference_cost_micros: None,
            access: None,
        }
    }

    #[test]
    fn saved_account_picker_specs_preserve_exact_account_and_effort() {
        for (provider, base, model) in [
            ("Anthropic", "claude-oauth", "claude-sonnet-4-6"),
            ("OpenAI", "openai-oauth", "gpt-5.5"),
        ] {
            for label in ["work", "personal", "research"] {
                let option = route(provider, &format!("{base}@{label}"));
                let mut entry = entry(model, option.clone());
                entry.name = format!("{model} (high)");
                entry.effort = Some("high".into());
                let expected = format!("{base}@{label}:{model}");
                assert_eq!(picker_route_model_spec(&entry, &option), expected);
                assert_eq!(model_entry_saved_spec(&entry), expected);
                assert_eq!(
                    picker_route_selection(&entry, &option).account_label(),
                    Some(label)
                );
            }
        }
    }

    #[test]
    fn model_picker_specs_preserve_provider_and_openai_auth_state_space() {
        for (model, route, expected) in [
            (
                "gpt-5.5",
                route("OpenAI", "openai-oauth"),
                "openai-oauth:gpt-5.5",
            ),
            (
                "gpt-5.5",
                route("OpenAI", "openai-api-key"),
                "openai-api:gpt-5.5",
            ),
            (
                "claude-opus-4-6",
                route("Anthropic", "claude-oauth"),
                "claude-oauth:claude-opus-4-6",
            ),
            (
                "claude-opus-4-6",
                route("Anthropic", "claude-api"),
                "claude-api:claude-opus-4-6",
            ),
            (
                "glm-51-nvfp4",
                route("Comtegra GPU Cloud", "openai-compatible:comtegra"),
                "comtegra:glm-51-nvfp4",
            ),
            (
                "claude-sonnet-4-6",
                route("Copilot", "copilot"),
                "copilot:claude-sonnet-4-6",
            ),
            (
                "grok-4.6",
                route("Grok Build", "grok-build-acp"),
                "grok-build:grok-4.6",
            ),
            (
                "grok-build:grok-4.6",
                route("Grok Build", "grok-build-acp"),
                "grok-build:grok-4.6",
            ),
        ] {
            let entry = entry(model, route.clone());
            assert_eq!(picker_route_model_spec(&entry, &route), expected);
        }
    }

    #[test]
    fn model_picker_route_selection_preserves_runtime_key() {
        let route = route("NVIDIA NIM", "openai-compatible:nvidia-nim");
        let entry = entry("nvidia/example", route.clone());
        let selection = picker_route_selection(&entry, &route);
        assert_eq!(selection.model, "nvidia/example");
        assert_eq!(selection.provider_label, "NVIDIA NIM");
        assert_eq!(selection.api_method, "openai-compatible:nvidia-nim");
        assert_eq!(
            selection.runtime_key,
            crate::provider::RuntimeKey::OpenAiCompatible {
                profile_id: Some("nvidia-nim".to_string())
            }
        );
    }

    #[test]
    fn model_picker_grok_build_route_selection_is_wire_safe() {
        let route = route("Grok Build", "grok-build-acp");
        let entry = entry("grok-build:grok-4.6", route.clone());
        let selection = picker_route_selection(&entry, &route);
        assert_eq!(
            selection.runtime_key,
            crate::provider::RuntimeKey::GrokBuild
        );
        assert_eq!(selection.routed_model_spec(), "grok-build:grok-4.6");
        serde_json::to_string(&selection).expect("Grok Build route selection must serialize");
    }
}
