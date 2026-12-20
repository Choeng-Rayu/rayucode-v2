use super::*;

fn profile(name: &str, model: &str) -> AgentProfile {
    AgentProfile {
        name: name.into(),
        model: model.into(),
        description: String::new(),
        effort: None,
    }
}

#[test]
fn profiles_parse_from_toml_and_default_on_autoselect() {
    let agents: AgentsConfig = serde_json::from_str(
        r#"{"profiles":[{"name":"Coder","model":"claude:sonnet","description":"edits","effort":"high"}]}"#,
    )
    .unwrap();
    assert!(agents.swarm_model_autoselect);
    assert!(agents.profile_setup_hint);
    assert_eq!(agents.profiles.len(), 1);
    assert_eq!(agents.profiles[0].effort.as_deref(), Some("high"));
    let merged = merge_agent_profiles([agents.profiles.as_slice()]);
    assert_eq!(merged[0].name, "coder");
    assert!(find_agent_profile(&merged, "profile:CODER").is_some());
    assert!(find_agent_profile(&merged, "claude:sonnet").is_none());
}

#[test]
fn session_layer_overrides_global_and_skips_invalid() {
    let global = vec![
        profile("coder", "a"),
        profile("bad name", "x"),
        profile("r", ""),
    ];
    let session = vec![profile("CODER", "b"), profile("research", "c")];
    let merged = merge_agent_profiles([global.as_slice(), session.as_slice()]);
    let pairs: Vec<_> = merged
        .iter()
        .map(|p| (p.name.as_str(), p.model.as_str()))
        .collect();
    assert_eq!(pairs, vec![("coder", "b"), ("research", "c")]);
    assert!(AgentProfile::normalize_name("inherit").is_err());
}

#[test]
fn raw_model_policy_autoselect_vs_strict_allowlist() {
    let mut agents = AgentsConfig::default();
    // Default: the coordinator may choose any concrete route.
    assert!(
        agents
            .validate_swarm_model_request(Some("openai:gpt-x"))
            .is_ok()
    );
    assert!(agents.validate_swarm_model_request(Some(" ")).is_err());
    // Strict allowlist wins over autoselect.
    agents.swarm_model_selection = true;
    agents.swarm_model_allowlist = vec!["claude:opus".into()];
    assert!(
        agents
            .validate_swarm_model_request(Some("claude:opus"))
            .is_ok()
    );
    assert!(
        agents
            .validate_swarm_model_request(Some("openai:gpt-x"))
            .is_err()
    );
    // Autoselect off and no strict list denies raw models.
    let agents = AgentsConfig {
        swarm_model_autoselect: false,
        ..Default::default()
    };
    assert!(
        agents
            .validate_swarm_model_request(Some("openai:gpt-x"))
            .is_err()
    );
    assert!(agents.validate_swarm_model_request(None).is_ok());
}
