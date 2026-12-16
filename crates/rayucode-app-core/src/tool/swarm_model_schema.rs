use super::*;

/// Enforce the coordinator-facing swarm schema policy: worker models are
/// governed exclusively by user/admin subagent policy and explicit authenticated
/// human launches, never by coordinator tool arguments. Remove both `profile`
/// and `model` from the advertised tool schema regardless of legacy
/// `swarm_model_autoselect` or allowlist flags.
pub(super) fn apply_swarm_model_policy(
    schema: &mut Value,
    _agents: &crate::config::AgentsConfig,
) {
    let Some(properties) = schema["properties"].as_object_mut() else {
        crate::logging::error(
            "Cannot apply swarm model policy: schema properties are not an object",
        );
        return;
    };
    properties.remove("profile");
    properties.remove("model");
}

/// Short catalog of user-configured profiles, appended to `list_models` as
/// informational context only (users may select profiles via `/agent`,
/// `/subagent-model`, or `/subagent --model profile:<name>`; coordinators
/// cannot override worker models).
pub(super) fn format_profile_catalog(profiles: &[crate::config::AgentProfile]) -> String {
    if profiles.is_empty() {
        return "No agent profiles configured. Worker models follow user/admin subagent policy (users can add profiles with /agent profile add <name> <model> <when to use>).\n\n".to_string();
    }
    let mut out = String::from(
        "Agent profiles (user-selectable via /agent or /subagent --model profile:<name>; coordinator cannot override worker models):\n",
    );
    for profile in profiles {
        out.push_str(&format!("- {}: {}", profile.name, profile.model));
        if let Some(effort) = profile.effort.as_deref() {
            out.push_str(&format!(" effort={effort}"));
        }
        if !profile.description.is_empty() {
            out.push_str(&format!(" - {}", profile.description));
        }
        out.push('\n');
    }
    out.push('\n');
    out
}
