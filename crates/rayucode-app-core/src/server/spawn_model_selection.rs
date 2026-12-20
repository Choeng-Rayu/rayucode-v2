use super::*;
use rayucode_core::product::Product;
use rayucode_provider_core::HostedDefaultSubagentModel;
use serde::{Deserialize, Serialize};

pub(super) fn provider_key_for_spawn_model(
    model: Option<&str>,
    provider_key_override: Option<&str>,
) -> Option<String> {
    if let Some(provider_key) = provider_key_override
        .map(str::trim)
        .filter(|provider_key| !provider_key.is_empty())
    {
        return Some(provider_key.to_string());
    }

    let model = model?.trim();
    if model.is_empty() {
        return None;
    }

    if let Some((prefix, _rest)) = model.split_once(':') {
        let prefix = prefix.trim();
        if prefix.eq_ignore_ascii_case(crate::rayu::RAYU_ROUTE_API_METHOD) {
            return Some(crate::rayu::RAYU_ROUTE_API_METHOD.to_string());
        }
        if crate::provider::provider_from_model_key(prefix).is_some()
            || crate::provider_catalog::resolve_openai_compatible_profile_selection(prefix)
                .is_some()
            || crate::config::config().providers.contains_key(prefix)
        {
            return Some(prefix.to_string());
        }
    }

    crate::provider::provider_for_model(model).map(str::to_string)
}

/// True when `provider` is currently serving Rayu-hosted models.
pub fn provider_is_rayu_hosted(provider: &dyn Provider) -> bool {
    provider
        .display_name()
        .eq_ignore_ascii_case(crate::rayu::RAYU_PROVIDER_DISPLAY_NAME)
        || provider
            .name()
            .eq_ignore_ascii_case(crate::rayu::RAYU_ROUTE_API_METHOD)
}

/// Determine whether a coordinator session is Rayu-hosted from its persisted or
/// live route metadata, falling back to `provider_fallback_is_rayu` only when
/// no explicit route/provider key/prefix is recorded.
pub fn is_rayu_hosted_route(
    model: Option<&str>,
    provider_key: Option<&str>,
    route_api_method: Option<&str>,
    provider_fallback_is_rayu: bool,
) -> bool {
    if let Some(method) = route_api_method.map(str::trim).filter(|m| !m.is_empty()) {
        return matches!(
            crate::provider::ModelRouteApiMethod::parse(method),
            crate::provider::ModelRouteApiMethod::Rayu
        );
    }
    if let Some(key) = provider_key.map(str::trim).filter(|k| !k.is_empty()) {
        return key.eq_ignore_ascii_case(crate::rayu::RAYU_ROUTE_API_METHOD)
            || key.eq_ignore_ascii_case(crate::rayu::RAYU_PROVIDER_DISPLAY_NAME);
    }
    if let Some(model) = model.map(str::trim).filter(|m| !m.is_empty()) {
        if let Some((prefix, rest)) = model.split_once(':')
            && !rest.trim().is_empty()
            && prefix
                .trim()
                .eq_ignore_ascii_case(crate::rayu::RAYU_ROUTE_API_METHOD)
        {
            return true;
        }
        if let Some((_, prefix, _)) = crate::provider::explicit_model_provider_prefix(model) {
            return prefix.eq_ignore_ascii_case(crate::rayu::RAYU_ROUTE_API_METHOD);
        }
        if model.contains('@') {
            return false;
        }
    }
    provider_fallback_is_rayu
}

/// Read the cached Rayu hosted default subagent model for `product` without
/// blocking on network I/O or taking session mutexes.
pub fn hosted_default_subagent_model_for_provider(
    provider: &dyn Provider,
    product: Product,
) -> HostedDefaultSubagentModel {
    match provider.hosted_default_subagent_model_for(product) {
        HostedDefaultSubagentModel::NotApplicable => {
            // In a shared daemon serving CLI, Desktop, and VS Code at once,
            // `provider_template` may belong to a signed-out product (e.g. CLI)
            // without a live Rayu sub-provider even though the initiating
            // product has valid Rayu credentials and a warm catalog.
            if crate::rayu::has_credentials_for(product) {
                rayucode_provider_rayu_runtime::default_subagent_model_for(product)
            } else {
                HostedDefaultSubagentModel::NotApplicable
            }
        }
        other => other,
    }
}

/// The model/auth identity a spawned swarm agent should inherit from its
/// coordinator. Resolved with a persisted-session fallback so it stays correct
/// even when the coordinator agent is mid-turn (its mutex held), which is the
/// common case because spawns are issued from inside the coordinator's turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoordinatorSpawnIdentity {
    pub model: Option<String>,
    pub provider_key: Option<String>,
    pub route_api_method: Option<String>,
    pub is_canary: bool,
    pub client_product: Product,
    pub is_rayu_hosted: bool,
}

impl Default for CoordinatorSpawnIdentity {
    fn default() -> Self {
        Self {
            model: None,
            provider_key: None,
            route_api_method: None,
            is_canary: false,
            client_product: Product::current(),
            is_rayu_hosted: false,
        }
    }
}

impl CoordinatorSpawnIdentity {
    pub fn from_agent(agent: &crate::agent::Agent) -> Self {
        let provider = agent.provider_handle();
        let model = Some(agent.provider_model());
        let provider_key = agent.session_provider_key();
        let route_api_method = agent.session_route_api_method();
        let is_rayu_hosted = is_rayu_hosted_route(
            model.as_deref(),
            provider_key.as_deref(),
            route_api_method.as_deref(),
            provider_is_rayu_hosted(provider.as_ref()),
        );
        Self {
            model,
            provider_key,
            route_api_method,
            is_canary: agent.is_canary(),
            client_product: provider.client_product(),
            is_rayu_hosted,
        }
    }

    pub fn from_session_and_provider(
        session: &Session,
        provider: &dyn Provider,
        client_product: Product,
    ) -> Self {
        let model = session
            .model
            .clone()
            .filter(|m| !m.trim().is_empty())
            .or_else(|| {
                let live = provider.model();
                (!live.trim().is_empty()).then_some(live)
            });
        let provider_key = session.provider_key.clone();
        let route_api_method = session.route_api_method.clone();
        let is_rayu_hosted = is_rayu_hosted_route(
            model.as_deref(),
            provider_key.as_deref(),
            route_api_method.as_deref(),
            provider_is_rayu_hosted(provider),
        );
        Self {
            model,
            provider_key,
            route_api_method,
            is_canary: session.is_canary,
            client_product,
            is_rayu_hosted,
        }
    }

    pub fn from_provider(provider: &dyn Provider) -> Self {
        let model = {
            let live = provider.model();
            (!live.trim().is_empty()).then_some(live)
        };
        let is_rayu_hosted = provider_is_rayu_hosted(provider);
        Self {
            model,
            provider_key: is_rayu_hosted.then(|| crate::rayu::RAYU_ROUTE_API_METHOD.to_string()),
            route_api_method: is_rayu_hosted
                .then(|| crate::rayu::RAYU_ROUTE_API_METHOD.to_string()),
            is_canary: false,
            client_product: provider.client_product(),
            is_rayu_hosted,
        }
    }
}

/// The resolved model + auth route a spawned swarm agent should be created
/// with, after reconciling configuration against the coordinator's identity.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(in crate::server) struct SwarmSpawnSelection {
    pub model: Option<String>,
    pub provider_key: Option<String>,
    pub route_api_method: Option<String>,
}

/// Authoritative decision source for a resolved worker route.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubagentModelSource {
    /// Explicit human one-run choice (e.g. `/subagent --model ...`).
    ExplicitHuman,
    /// Canonical session swarm override (`agent_model_overrides["swarm"]`).
    SessionOverride,
    /// Legacy session field (`Session.subagent_model`), compatibility fallback only.
    LegacySessionPin,
    /// User global worker choice (`config.agents.swarm_model`, respecting `RAYU_SWARM_MODEL`).
    GlobalConfig,
    /// Admin-configured hosted default from the initiating product's Rayu catalog.
    RayuAdminDefault,
    /// Fallback to the parent/coordinator route.
    InheritParent,
}

impl SubagentModelSource {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ExplicitHuman => "explicit_human",
            Self::SessionOverride => "session_override",
            Self::LegacySessionPin => "legacy_session_pin",
            Self::GlobalConfig => "global_config",
            Self::RayuAdminDefault => "rayu_admin_default",
            Self::InheritParent => "inherit_parent",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::ExplicitHuman => "one-run override",
            Self::SessionOverride => "session override",
            Self::LegacySessionPin => "session pin (legacy)",
            Self::GlobalConfig => "global default",
            Self::RayuAdminDefault => "Rayu default",
            Self::InheritParent => "inherit main model",
        }
    }
}

/// Explains why a worker decision inherited the parent/coordinator route.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubagentModelFallbackReason {
    /// User explicitly selected `inherit` / `coordinator` at this scope.
    ExplicitInherit,
    /// Rayu-hosted coordinator, but the initiating product's catalog has not loaded yet.
    RayuCatalogCold,
    /// Rayu-hosted coordinator, catalog is loaded, and no eligible admin default is set.
    RayuDefaultUnavailable,
    /// Coordinator runs on a non-Rayu provider and retains it unless explicitly overridden.
    ExternalProviderCoordinator,
}

impl SubagentModelFallbackReason {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ExplicitInherit => "explicit_inherit",
            Self::RayuCatalogCold => "rayu_catalog_cold",
            Self::RayuDefaultUnavailable => "rayu_default_unavailable",
            Self::ExternalProviderCoordinator => "external_provider_coordinator",
        }
    }

    pub const fn summary(self) -> &'static str {
        match self {
            Self::ExplicitInherit => "explicitly set to inherit main model",
            Self::RayuCatalogCold => "Rayu model catalog not yet loaded",
            Self::RayuDefaultUnavailable => "no eligible Rayu default subagent model",
            Self::ExternalProviderCoordinator => "coordinator uses a non-Rayu provider",
        }
    }
}

/// Recorded when canonical `agent_model_overrides["swarm"]` and legacy
/// `Session.subagent_model` both exist and disagree. The canonical value wins.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LegacySubagentModelConflict {
    pub canonical: String,
    pub legacy: String,
}

/// Complete typed routing decision shared by pickers, status commands, manual
/// launches, swarm spawns, and the separate swarm task runner.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubagentModelDecision {
    pub model: Option<String>,
    pub provider_key: Option<String>,
    pub route_api_method: Option<String>,
    pub effort: Option<String>,
    pub profile_name: Option<String>,
    pub source: SubagentModelSource,
    pub fallback_reason: Option<SubagentModelFallbackReason>,
    pub inherited_parent: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub legacy_conflict: Option<LegacySubagentModelConflict>,
}

impl SubagentModelDecision {
    /// True when the winning decision came from an explicit user pin (one-run,
    /// session, or global) to a concrete model rather than inheriting or using
    /// the Rayu admin default. Explicit pins must fail with an actionable error
    /// rather than silently switching providers or billing routes.
    pub fn is_explicit_user_pin(&self) -> bool {
        !self.inherited_parent
            && matches!(
                self.source,
                SubagentModelSource::ExplicitHuman
                    | SubagentModelSource::SessionOverride
                    | SubagentModelSource::LegacySessionPin
                    | SubagentModelSource::GlobalConfig
            )
    }

    /// True when the resolved route explicitly targets Rayu-hosted models and
    /// must never fall back to another provider with a same-named model.
    pub fn is_rayu_route(&self) -> bool {
        self.route_api_method
            .as_deref()
            .is_some_and(|m| m.eq_ignore_ascii_case(crate::rayu::RAYU_ROUTE_API_METHOD))
            || self
                .provider_key
                .as_deref()
                .is_some_and(|k| k.eq_ignore_ascii_case(crate::rayu::RAYU_ROUTE_API_METHOD))
    }

    /// Model-switch request string preserving provider and auth route (e.g.
    /// `"rayu:claude-sonnet-4-6"`, `"openai-api:gpt-5.5"`).
    pub fn switch_request(&self) -> Option<String> {
        let model = self.model.as_deref()?.trim();
        if model.is_empty() {
            return None;
        }
        let req = crate::provider::MultiProvider::model_switch_request_for_session_route(
            model,
            self.provider_key.as_deref(),
            self.route_api_method.as_deref(),
        );
        (!req.is_empty()).then_some(req)
    }

    /// Concise model string suitable for UI and status display.
    pub fn display_model(&self) -> String {
        if let Some(model) = self
            .model
            .as_deref()
            .map(str::trim)
            .filter(|m| !m.is_empty())
        {
            if self.is_rayu_route() && !model.starts_with("rayu:") {
                format!("rayu:{model}")
            } else {
                model.to_string()
            }
        } else {
            "provider default".to_string()
        }
    }

    /// Human-readable source + optional profile / fallback reason label.
    pub fn source_summary(&self) -> String {
        let mut out = if self.inherited_parent && self.source != SubagentModelSource::InheritParent
        {
            format!("inherit main model ({})", self.source.label())
        } else {
            self.source.label().to_string()
        };
        if let Some(profile) = self.profile_name.as_deref() {
            out.push_str(&format!(" · profile:{profile}"));
        }
        if let Some(reason) = self.fallback_reason
            && reason != SubagentModelFallbackReason::ExplicitInherit
        {
            out.push_str(&format!(" · {}", reason.summary()));
        }
        out
    }

    /// Compatibility string for legacy clients expecting a single `effective.swarm`
    /// or `subagent_model` value.
    pub fn legacy_effective_model(&self) -> Option<String> {
        if self.inherited_parent
            && self.fallback_reason == Some(SubagentModelFallbackReason::ExplicitInherit)
        {
            return Some("inherit".to_string());
        }
        self.switch_request().or_else(|| self.model.clone())
    }
}

/// All inputs required to compute a deterministic [`SubagentModelDecision`].
#[derive(Debug, Clone)]
pub struct SubagentModelResolutionInput<'a> {
    /// Explicit human one-run choice (including `profile:<name>`). Never populate
    /// from an LLM/agent tool argument.
    pub explicit_human_model: Option<&'a str>,
    /// Explicit effort override (direct human/SDK only).
    pub explicit_effort: Option<&'a str>,
    /// Canonical session swarm override (`agent_model_overrides["swarm"]`).
    pub session_swarm_override: Option<&'a str>,
    /// Legacy session field (`Session.subagent_model`), read as fallback only.
    pub legacy_session_subagent_model: Option<&'a str>,
    /// Global user choice (`config.agents.swarm_model`, already includes `RAYU_SWARM_MODEL`).
    pub global_swarm_model: Option<&'a str>,
    /// Configured global worker effort (`config.agents.swarm_effort`).
    pub configured_swarm_effort: Option<&'a str>,
    /// Effective agent profiles (global overlaid with session profiles).
    pub profiles: &'a [crate::config::AgentProfile],
    /// Coordinator model, provider, auth route, and initiating product.
    pub coordinator: &'a CoordinatorSpawnIdentity,
    /// Cached admin default from the initiating product's Rayu catalog.
    pub rayu_admin_default: HostedDefaultSubagentModel,
}

fn clean_opt(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|v| !v.is_empty())
}

fn resolve_explicit_user_choice(
    raw: &str,
    source: SubagentModelSource,
    input: &SubagentModelResolutionInput<'_>,
    legacy_conflict: Option<LegacySubagentModelConflict>,
) -> anyhow::Result<SubagentModelDecision> {
    if is_inherit_sentinel(raw) {
        let inherited = inherit_coordinator_selection(input.coordinator);
        return Ok(SubagentModelDecision {
            model: inherited.model,
            provider_key: inherited.provider_key,
            route_api_method: inherited.route_api_method,
            effort: resolve_swarm_spawn_effort(
                input.explicit_effort,
                input.configured_swarm_effort,
            ),
            profile_name: None,
            source,
            fallback_reason: Some(SubagentModelFallbackReason::ExplicitInherit),
            inherited_parent: true,
            legacy_conflict,
        });
    }

    let (resolved_model, profile_effort, profile_name) =
        resolve_requested_profile(Some(raw.to_string()), input.profiles)?;
    let effort = resolve_swarm_spawn_effort(
        input.explicit_effort.or(profile_effort.as_deref()),
        input.configured_swarm_effort,
    );

    let Some(model_str) = resolved_model
        .map(|m| m.trim().to_string())
        .filter(|m| !m.is_empty())
    else {
        let inherited = inherit_coordinator_selection(input.coordinator);
        return Ok(SubagentModelDecision {
            model: inherited.model,
            provider_key: inherited.provider_key,
            route_api_method: inherited.route_api_method,
            effort,
            profile_name,
            source,
            fallback_reason: Some(SubagentModelFallbackReason::ExplicitInherit),
            inherited_parent: true,
            legacy_conflict,
        });
    };

    if is_inherit_sentinel(&model_str) {
        let inherited = inherit_coordinator_selection(input.coordinator);
        return Ok(SubagentModelDecision {
            model: inherited.model,
            provider_key: inherited.provider_key,
            route_api_method: inherited.route_api_method,
            effort,
            profile_name,
            source,
            fallback_reason: Some(SubagentModelFallbackReason::ExplicitInherit),
            inherited_parent: true,
            legacy_conflict,
        });
    }

    let selection = selection_for_concrete_model(model_str, input.coordinator);
    Ok(SubagentModelDecision {
        model: selection.model,
        provider_key: selection.provider_key,
        route_api_method: selection.route_api_method,
        effort,
        profile_name,
        source,
        fallback_reason: None,
        inherited_parent: false,
        legacy_conflict,
    })
}

/// Resolve the worker routing decision once according to the 5-step precedence:
/// 1. Explicit human one-run choice (including an explicitly requested profile).
/// 2. Session worker choice: canonical `agent_model_overrides["swarm"]`, falling
///    back to legacy `Session.subagent_model`.
/// 3. User global worker choice (`config.agents.swarm_model`, respecting env).
/// 4. For a Rayu-hosted coordinator, the eligible admin default from the
///    initiating product/credential catalog (always pinned as a Rayu route).
/// 5. Fallback to the parent/coordinator route with an explicit fallback reason.
pub fn resolve_subagent_model_decision(
    input: &SubagentModelResolutionInput<'_>,
) -> anyhow::Result<SubagentModelDecision> {
    let canonical_session =
        clean_opt(input.session_swarm_override).filter(|v| !is_clear_default_sentinel(v));
    let legacy_session =
        clean_opt(input.legacy_session_subagent_model).filter(|v| !is_clear_default_sentinel(v));
    let legacy_conflict = match (canonical_session, legacy_session) {
        (Some(canonical), Some(legacy)) if canonical != legacy => {
            Some(LegacySubagentModelConflict {
                canonical: canonical.to_string(),
                legacy: legacy.to_string(),
            })
        }
        _ => None,
    };

    // 1. Explicit human one-run choice.
    if let Some(human) =
        clean_opt(input.explicit_human_model).filter(|v| !is_clear_default_sentinel(v))
    {
        return resolve_explicit_user_choice(
            human,
            SubagentModelSource::ExplicitHuman,
            input,
            legacy_conflict,
        );
    }

    // 2a. Canonical session swarm override.
    if let Some(session_override) = canonical_session {
        return resolve_explicit_user_choice(
            session_override,
            SubagentModelSource::SessionOverride,
            input,
            legacy_conflict,
        );
    }

    // 2b. Legacy session pin fallback.
    if let Some(legacy_pin) = legacy_session {
        return resolve_explicit_user_choice(
            legacy_pin,
            SubagentModelSource::LegacySessionPin,
            input,
            legacy_conflict,
        );
    }

    // 3. Global user choice (already incorporates `RAYU_SWARM_MODEL`).
    if let Some(global) =
        clean_opt(input.global_swarm_model).filter(|v| !is_clear_default_sentinel(v))
    {
        return resolve_explicit_user_choice(
            global,
            SubagentModelSource::GlobalConfig,
            input,
            legacy_conflict,
        );
    }

    // 4. Rayu-hosted coordinator: use eligible admin default as a Rayu route.
    let fallback_reason = if input.coordinator.is_rayu_hosted {
        match &input.rayu_admin_default {
            HostedDefaultSubagentModel::Configured(code) => {
                let bare = code
                    .trim()
                    .strip_prefix("rayu:")
                    .unwrap_or(code.trim())
                    .trim();
                if !bare.is_empty() {
                    return Ok(SubagentModelDecision {
                        model: Some(bare.to_string()),
                        provider_key: Some(crate::rayu::RAYU_ROUTE_API_METHOD.to_string()),
                        route_api_method: Some(crate::rayu::RAYU_ROUTE_API_METHOD.to_string()),
                        effort: resolve_swarm_spawn_effort(
                            input.explicit_effort,
                            input.configured_swarm_effort,
                        ),
                        profile_name: None,
                        source: SubagentModelSource::RayuAdminDefault,
                        fallback_reason: None,
                        inherited_parent: false,
                        legacy_conflict,
                    });
                }
                SubagentModelFallbackReason::RayuDefaultUnavailable
            }
            HostedDefaultSubagentModel::CatalogCold => SubagentModelFallbackReason::RayuCatalogCold,
            HostedDefaultSubagentModel::Unset | HostedDefaultSubagentModel::NotApplicable => {
                SubagentModelFallbackReason::RayuDefaultUnavailable
            }
        }
    } else {
        SubagentModelFallbackReason::ExternalProviderCoordinator
    };

    // 5. Inherit parent route with explicit fallback reason.
    let inherited = inherit_coordinator_selection(input.coordinator);
    Ok(SubagentModelDecision {
        model: inherited.model,
        provider_key: inherited.provider_key,
        route_api_method: inherited.route_api_method,
        effort: resolve_swarm_spawn_effort(input.explicit_effort, input.configured_swarm_effort),
        profile_name: None,
        source: SubagentModelSource::InheritParent,
        fallback_reason: Some(fallback_reason),
        inherited_parent: true,
        legacy_conflict,
    })
}

/// Look up the initiating client product for `session_id` without locking its
/// `Agent` mutex.
async fn client_product_for_session(
    session_id: &str,
    client_connections: &ClientConnections,
) -> Option<Product> {
    let connections = client_connections.read().await;
    connections
        .values()
        .filter(|info| info.session_id == session_id)
        .max_by_key(|info| info.last_seen)
        .map(|info| info.product)
}

/// Live-or-persisted context needed to resolve a session's worker route without
/// blocking on the coordinator's `Agent` mutex.
pub(super) struct CoordinatorRoutingContext {
    pub coordinator: CoordinatorSpawnIdentity,
    pub session_swarm_override: Option<String>,
    pub legacy_session_subagent_model: Option<String>,
    pub rayu_admin_default: HostedDefaultSubagentModel,
}

/// Resolve coordinator identity, saved session choices, and the initiating
/// product's cached Rayu admin default without blocking on the coordinator lock.
pub(super) async fn resolve_coordinator_routing_context(
    req_session_id: &str,
    sessions: &SessionAgents,
    provider_template: &Arc<dyn Provider>,
    client_connections: &ClientConnections,
) -> CoordinatorRoutingContext {
    let sidecar_swarm = Session::read_agent_model_overrides(req_session_id)
        .get("swarm")
        .cloned();

    if let Some(agent) = {
        let agent_sessions = sessions.read().await;
        agent_sessions.get(req_session_id).cloned()
    } && let Ok(agent_guard) = agent.try_lock()
    {
        let coordinator = CoordinatorSpawnIdentity::from_agent(&agent_guard);
        let session = agent_guard.session_for_split();
        let session_swarm_override = sidecar_swarm.or_else(|| {
            (!Session::swarm_override_is_synced(req_session_id))
                .then(|| session.agent_model_overrides.get("swarm").cloned())
                .flatten()
        });
        let legacy_session_subagent_model = (!Session::swarm_override_is_synced(req_session_id))
            .then(|| session.subagent_model.clone())
            .flatten();
        let rayu_admin_default = if coordinator.is_rayu_hosted {
            hosted_default_subagent_model_for_provider(
                agent_guard.provider_handle().as_ref(),
                coordinator.client_product,
            )
        } else {
            HostedDefaultSubagentModel::NotApplicable
        };
        return CoordinatorRoutingContext {
            coordinator,
            session_swarm_override,
            legacy_session_subagent_model,
            rayu_admin_default,
        };
    }

    // Coordinator agent is busy (mid-turn) or not resident: resolve product from
    // attached client connections (falling back to provider_template) and read
    // the persisted session stub + sidecar metadata lock-free.
    let client_product = client_product_for_session(req_session_id, client_connections)
        .await
        .unwrap_or_else(|| provider_template.client_product());

    let (coordinator, session_swarm_override, legacy_session_subagent_model) =
        match Session::load_startup_stub(req_session_id) {
            Ok(session) => {
                let is_rayu_hosted = is_rayu_hosted_route(
                    session.model.as_deref(),
                    session.provider_key.as_deref(),
                    session.route_api_method.as_deref(),
                    provider_is_rayu_hosted(provider_template.as_ref()),
                );
                let identity = CoordinatorSpawnIdentity {
                    model: session.model.clone(),
                    provider_key: session.provider_key.clone(),
                    route_api_method: session.route_api_method.clone(),
                    is_canary: session.is_canary,
                    client_product,
                    is_rayu_hosted,
                };
                crate::logging::info(&format!(
                    "Swarm spawn: coordinator {} agent busy/unavailable, inheriting identity from persisted session (model={:?} provider_key={:?} route={:?} product={} rayu={} canary={})",
                    req_session_id,
                    identity.model,
                    identity.provider_key,
                    identity.route_api_method,
                    identity.client_product.as_str(),
                    identity.is_rayu_hosted,
                    identity.is_canary,
                ));
                let canonical =
                    sidecar_swarm.or_else(|| session.agent_model_overrides.get("swarm").cloned());
                (identity, canonical, session.subagent_model.clone())
            }
            Err(error) => {
                crate::logging::warn(&format!(
                    "Swarm spawn: failed to load persisted coordinator session {} for model inheritance: {} (spawned agent will use server defaults)",
                    req_session_id, error
                ));
                let is_rayu_hosted = provider_is_rayu_hosted(provider_template.as_ref());
                (
                    CoordinatorSpawnIdentity {
                        client_product,
                        is_rayu_hosted,
                        ..CoordinatorSpawnIdentity::default()
                    },
                    sidecar_swarm,
                    None,
                )
            }
        };

    let rayu_admin_default = if coordinator.is_rayu_hosted {
        hosted_default_subagent_model_for_provider(
            provider_template.as_ref(),
            coordinator.client_product,
        )
    } else {
        HostedDefaultSubagentModel::NotApplicable
    };

    CoordinatorRoutingContext {
        coordinator,
        session_swarm_override,
        legacy_session_subagent_model,
        rayu_admin_default,
    }
}

/// Resolve the coordinator's model/auth identity without blocking on its agent
/// mutex. Kept as a convenience wrapper for read-only callers and unit tests.
#[cfg(test)]
pub(super) async fn resolve_coordinator_spawn_identity(
    req_session_id: &str,
    sessions: &SessionAgents,
) -> CoordinatorSpawnIdentity {
    if let Some(agent) = {
        let agent_sessions = sessions.read().await;
        agent_sessions.get(req_session_id).cloned()
    } && let Ok(agent_guard) = agent.try_lock()
    {
        return CoordinatorSpawnIdentity::from_agent(&agent_guard);
    }

    match Session::load_startup_stub(req_session_id) {
        Ok(session) => {
            let is_rayu_hosted = is_rayu_hosted_route(
                session.model.as_deref(),
                session.provider_key.as_deref(),
                session.route_api_method.as_deref(),
                false,
            );
            CoordinatorSpawnIdentity {
                model: session.model.clone(),
                provider_key: session.provider_key.clone(),
                route_api_method: session.route_api_method.clone(),
                is_canary: session.is_canary,
                client_product: Product::current(),
                is_rayu_hosted,
            }
        }
        Err(error) => {
            crate::logging::warn(&format!(
                "Swarm spawn: failed to load persisted coordinator session {} for model inheritance: {} (spawned agent will use server defaults)",
                req_session_id, error
            ));
            CoordinatorSpawnIdentity::default()
        }
    }
}

/// Split a configured swarm model that carries an explicit auth-route prefix
/// (`openai-api:`, `openai-oauth:`, `claude-api:`, `claude-oauth:`, `rayu:`)
/// into a structured selection so spawned sessions pin the exact provider +
/// auth method instead of guessing from the bare model name.
pub(super) fn explicit_route_for_configured_model(model: &str) -> Option<SwarmSpawnSelection> {
    if let Some((prefix, rest)) = model.trim().split_once(':')
        && prefix
            .trim()
            .eq_ignore_ascii_case(crate::rayu::RAYU_ROUTE_API_METHOD)
    {
        let bare = rest.trim();
        if !bare.is_empty() {
            return Some(SwarmSpawnSelection {
                model: Some(bare.to_string()),
                provider_key: Some(crate::rayu::RAYU_ROUTE_API_METHOD.to_string()),
                route_api_method: Some(crate::rayu::RAYU_ROUTE_API_METHOD.to_string()),
            });
        }
    }
    let (_, prefix, bare) = crate::provider::explicit_model_provider_prefix(model)?;
    let bare = bare.trim();
    if bare.is_empty() {
        return None;
    }
    // Only the dual-auth (Anthropic/OpenAI OAuth-vs-API) prefixes carry an
    // explicit credential decision worth pinning. The canonical parser maps the
    // prefix to its stable route id, which `ModelRouteApiMethod::parse` round-
    // trips back to the exact auth method when the spawned session is restored.
    let route_id = rayucode_provider_core::AuthRoute::parse_explicit_credential_prefix(prefix)?
        .route_api_method();
    Some(SwarmSpawnSelection {
        model: Some(bare.to_string()),
        provider_key: Some(route_id.to_string()),
        route_api_method: Some(route_id.to_string()),
    })
}

/// Selection for a concrete model string (optionally route-prefixed like
/// `openai-api:gpt-5.5` or `rayu:example-model-b`), reconciled against the
/// coordinator's identity.
pub(super) fn selection_for_concrete_model(
    model: String,
    coordinator: &CoordinatorSpawnIdentity,
) -> SwarmSpawnSelection {
    // A model may pin an explicit provider + auth route via a prefix
    // (e.g. "openai-api:gpt-5.5", "rayu:claude-sonnet-4-6"). Honor it directly
    // so spawned agents do NOT inherit the coordinator's model/auth and instead
    // use the requested model on the requested route.
    if let Some(selection) = explicit_route_for_configured_model(&model) {
        return selection;
    }

    // A concrete model only inherits the coordinator's provider_key/route
    // when it targets the same model; otherwise the route would point at
    // the wrong provider/auth mode.
    if coordinator.model.as_deref() == Some(model.as_str()) {
        SwarmSpawnSelection {
            model: Some(model.clone()),
            provider_key: coordinator
                .provider_key
                .clone()
                .or_else(|| provider_key_for_spawn_model(Some(&model), None)),
            route_api_method: coordinator.route_api_method.clone(),
        }
    } else {
        let inferred_provider_key = provider_key_for_spawn_model(Some(&model), None);
        if coordinator.is_rayu_hosted
            && inferred_provider_key.is_none()
            && !model.contains('@')
            && crate::provider::explicit_model_provider_prefix(&model).is_none()
        {
            SwarmSpawnSelection {
                model: Some(model),
                provider_key: Some(crate::rayu::RAYU_ROUTE_API_METHOD.to_string()),
                route_api_method: Some(crate::rayu::RAYU_ROUTE_API_METHOD.to_string()),
            }
        } else {
            SwarmSpawnSelection {
                provider_key: inferred_provider_key,
                model: Some(model),
                route_api_method: None,
            }
        }
    }
}

#[cfg(test)]
pub(super) async fn session_swarm_model(
    req_session_id: &str,
    sessions: &SessionAgents,
    global: Option<String>,
) -> Option<String> {
    let agent = sessions.read().await.get(req_session_id).cloned();
    if let Some(agent) = agent
        && let Ok(guard) = agent.try_lock()
    {
        let session = guard.session_for_split();
        let fallback = session
            .subagent_model
            .clone()
            .filter(|m| !m.trim().is_empty())
            .or(global);
        return session.effective_agent_model("swarm", fallback);
    }
    Session::load_startup_stub(req_session_id)
        .map(|session| {
            let fallback = session
                .subagent_model
                .clone()
                .filter(|m| !m.trim().is_empty())
                .or_else(|| global.clone());
            session.effective_agent_model("swarm", fallback)
        })
        .unwrap_or(global)
}

/// Map a requested spawn model that names an agent profile to the profile's
/// model. Returns `(model, profile_effort, profile_name)`. An explicit
/// `profile:` prefix that matches nothing is an error listing the valid
/// names. A bare value that is not a profile passes through unchanged.
pub fn resolve_requested_profile(
    requested_model: Option<String>,
    profiles: &[crate::config::AgentProfile],
) -> anyhow::Result<(Option<String>, Option<String>, Option<String>)> {
    let Some(raw) = requested_model
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    else {
        return Ok((requested_model, None, None));
    };
    if let Some(profile) = crate::config::find_agent_profile(profiles, raw) {
        return Ok((
            Some(profile.model.clone()),
            profile.effort.clone(),
            Some(profile.name.clone()),
        ));
    }
    if let Some(name) = raw.strip_prefix("profile:") {
        let known: Vec<&str> = profiles.iter().map(|p| p.name.as_str()).collect();
        anyhow::bail!(
            "Unknown agent profile '{}'. Available profiles: {}",
            name.trim(),
            if known.is_empty() {
                "(none configured)".to_string()
            } else {
                known.join(", ")
            }
        );
    }
    Ok((requested_model, None, None))
}

/// Resolve a worker decision for a live `Agent` (used by pickers, status
/// commands, and local/runtime launches).
pub fn resolve_agent_subagent_model_decision(
    agent: &crate::agent::Agent,
    explicit_human_model: Option<&str>,
    explicit_effort: Option<&str>,
) -> anyhow::Result<SubagentModelDecision> {
    let config = crate::config::Config::load();
    let coordinator = CoordinatorSpawnIdentity::from_agent(agent);
    let session = agent.session_for_split();
    let sidecar = Session::read_agent_model_overrides(&session.id);
    let synced = Session::swarm_override_is_synced(&session.id);
    let canonical = sidecar.get("swarm").cloned().or_else(|| {
        (!synced)
            .then(|| session.agent_model_overrides.get("swarm").cloned())
            .flatten()
    });
    let legacy = (!synced).then(|| session.subagent_model.clone()).flatten();
    let profiles = session.effective_agent_profiles();
    let rayu_admin_default = if coordinator.is_rayu_hosted {
        hosted_default_subagent_model_for_provider(
            agent.provider_handle().as_ref(),
            coordinator.client_product,
        )
    } else {
        HostedDefaultSubagentModel::NotApplicable
    };
    resolve_subagent_model_decision(&SubagentModelResolutionInput {
        explicit_human_model,
        explicit_effort,
        session_swarm_override: canonical.as_deref(),
        legacy_session_subagent_model: legacy.as_deref(),
        global_swarm_model: config.agents.swarm_model.as_deref(),
        configured_swarm_effort: config.agents.swarm_effort.as_deref(),
        profiles: &profiles,
        coordinator: &coordinator,
        rayu_admin_default,
    })
}

/// Resolve a worker decision from a session + provider without needing an
/// `Agent` handle (used by lock-free runtime commands and TUI pickers).
pub fn resolve_session_subagent_model_decision(
    session: &Session,
    session_id_override: Option<&str>,
    provider: &dyn Provider,
    client_product: Product,
    explicit_human_model: Option<&str>,
    explicit_effort: Option<&str>,
) -> anyhow::Result<SubagentModelDecision> {
    let config = crate::config::Config::load();
    let effective_id = session_id_override.unwrap_or(&session.id);
    let coordinator =
        CoordinatorSpawnIdentity::from_session_and_provider(session, provider, client_product);
    let sidecar = Session::read_agent_model_overrides(effective_id);
    let synced = Session::swarm_override_is_synced(effective_id);
    let canonical = sidecar.get("swarm").cloned().or_else(|| {
        (!synced)
            .then(|| session.agent_model_overrides.get("swarm").cloned())
            .flatten()
    });
    let legacy = if synced {
        None
    } else if effective_id == session.id {
        session.subagent_model.clone()
    } else {
        let from_stub = match Session::load_startup_stub(effective_id) {
            Ok(stub) => stub.subagent_model,
            Err(err) => {
                crate::logging::debug(&format!(
                    "spawn_model_selection startup stub load failed for {effective_id}: {err}"
                ));
                None
            }
        };
        from_stub.or_else(|| session.subagent_model.clone())
    };
    let profiles = crate::session::effective_agent_profiles_for(effective_id);
    let rayu_admin_default = if coordinator.is_rayu_hosted {
        hosted_default_subagent_model_for_provider(provider, client_product)
    } else {
        HostedDefaultSubagentModel::NotApplicable
    };
    resolve_subagent_model_decision(&SubagentModelResolutionInput {
        explicit_human_model,
        explicit_effort,
        session_swarm_override: canonical.as_deref(),
        legacy_session_subagent_model: legacy.as_deref(),
        global_swarm_model: config.agents.swarm_model.as_deref(),
        configured_swarm_effort: config.agents.swarm_effort.as_deref(),
        profiles: &profiles,
        coordinator: &coordinator,
        rayu_admin_default,
    })
}

/// Resolve a global-scope worker decision (when no session is attached).
pub fn resolve_global_subagent_model_decision(
    provider: &dyn Provider,
    client_product: Product,
) -> anyhow::Result<SubagentModelDecision> {
    let config = crate::config::Config::load();
    let mut coordinator = CoordinatorSpawnIdentity::from_provider(provider);
    coordinator.client_product = client_product;
    let rayu_admin_default = if coordinator.is_rayu_hosted {
        hosted_default_subagent_model_for_provider(provider, client_product)
    } else {
        HostedDefaultSubagentModel::NotApplicable
    };
    resolve_subagent_model_decision(&SubagentModelResolutionInput {
        explicit_human_model: None,
        explicit_effort: None,
        session_swarm_override: None,
        legacy_session_subagent_model: None,
        global_swarm_model: config.agents.swarm_model.as_deref(),
        configured_swarm_effort: config.agents.swarm_effort.as_deref(),
        profiles: &config.agents.profiles,
        coordinator: &coordinator,
        rayu_admin_default,
    })
}

#[cfg(test)]
pub(in crate::server) fn resolve_swarm_spawn_selection(
    requested_model: Option<String>,
    configured_swarm_model: Option<String>,
    coordinator: &CoordinatorSpawnIdentity,
) -> SwarmSpawnSelection {
    // An explicit per-worker choice overrides the configured default. The
    // inheritance sentinels bypass even a concrete configured model.
    if let Some(model) = requested_model
        .map(|model| model.trim().to_string())
        .filter(|model| !model.is_empty())
    {
        return if is_inherit_sentinel(&model) {
            inherit_coordinator_selection(coordinator)
        } else {
            selection_for_concrete_model(model, coordinator)
        };
    }
    let configured_swarm_model = configured_swarm_model
        .map(|model| model.trim().to_string())
        .filter(|model| !model.trim().is_empty() && !is_inherit_sentinel(model));

    match configured_swarm_model {
        Some(model) => selection_for_concrete_model(model, coordinator),
        None => inherit_coordinator_selection(coordinator),
    }
}
