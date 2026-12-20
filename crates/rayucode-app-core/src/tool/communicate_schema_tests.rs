use super::*;

#[test]
fn model_facing_swarm_definition_stays_compact() {
    fn description_bytes(value: &serde_json::Value) -> usize {
        match value {
            serde_json::Value::Object(fields) => fields
                .iter()
                .map(|(key, value)| {
                    if key == "description" && value.is_string() {
                        value.as_str().unwrap().len()
                    } else {
                        description_bytes(value)
                    }
                })
                .sum(),
            serde_json::Value::Array(values) => values.iter().map(description_bytes).sum(),
            _ => 0,
        }
    }

    let tool = CommunicateTool::new();
    let mut schema = tool.parameters_schema();
    // Budget schema prose, not user-owned prompt overrides or model allowlists.
    super::super::apply_swarm_model_policy(&mut schema, &crate::config::AgentsConfig::default());
    let prose_bytes = description_bytes(&schema);
    let definition_bytes = serde_json::to_vec(&json!({
        "name": tool.name(), "description": tool.description(), "parameters": schema
    }))
    .unwrap()
    .len();
    println!(
        "swarm: schema description bytes={prose_bytes}, default prompt bytes={}, definition bytes={definition_bytes}",
        crate::prompt::DEFAULT_SWARM_PROMPT.trim().len()
    );
    assert!(
        prose_bytes < 1_150,
        "swarm field descriptions grew to {prose_bytes} bytes"
    );
    for field in ["action", "working_dir", "session_ids", "delivery"] {
        assert!(
            schema["properties"][field].get("description").is_none(),
            "{field}"
        );
    }
}

#[test]
fn schema_still_requires_action() {
    let schema = CommunicateTool::new().parameters_schema();
    assert_eq!(schema["required"], json!(["action"]));
}

#[test]
fn schema_hides_model_and_profile_overrides_and_keeps_effort_user_configured() {
    let base_schema = CommunicateTool::new().parameters_schema();
    let props = base_schema["properties"]
        .as_object()
        .expect("swarm schema should have properties");

    // Default config has `swarm_model_autoselect = true`; coordinator still must
    // NOT be offered `model`, `profile`, or `effort` override parameters.
    let mut default_schema = base_schema.clone();
    let default_agents = crate::config::AgentsConfig::default();
    assert!(
        default_agents.swarm_model_autoselect,
        "default config keeps autoselect flag enabled"
    );
    super::super::apply_swarm_model_policy(&mut default_schema, &default_agents);
    assert!(default_schema["properties"].get("model").is_none());
    assert!(default_schema["properties"].get("profile").is_none());
    assert!(!props.contains_key("effort"));
    assert!(
        default_schema["properties"]["action"]["enum"]
            .as_array()
            .expect("action enum")
            .contains(&json!("list_models"))
    );

    let mut off_schema = base_schema.clone();
    let agents = crate::config::AgentsConfig {
        swarm_model_autoselect: false,
        ..Default::default()
    };
    super::super::apply_swarm_model_policy(&mut off_schema, &agents);
    assert!(off_schema["properties"].get("model").is_none());
    assert!(off_schema["properties"].get("profile").is_none());
}

#[test]
fn schema_hides_worker_model_even_when_legacy_allowlist_is_configured() {
    let mut schema = CommunicateTool::new().parameters_schema();
    let agents = crate::config::AgentsConfig {
        swarm_model_selection: true,
        swarm_model_allowlist: vec!["openai:gpt-5.5".to_string()],
        swarm_model_autoselect: true,
        ..Default::default()
    };
    super::super::apply_swarm_model_policy(&mut schema, &agents);
    assert!(schema["properties"].get("model").is_none());
    assert!(schema["properties"].get("profile").is_none());
}

#[test]
fn spawning_actions_cannot_bypass_worker_model_policy() {
    let mut agents = crate::config::AgentsConfig {
        swarm_model_allowlist: vec!["claude:claude-opus-4-8".to_string()],
        swarm_model_autoselect: false,
        ..Default::default()
    };
    for action in ["spawn", "assign_task", "assign_next", "retry", "resume"] {
        let input: CommunicateInput = serde_json::from_value(json!({
            "action": action, "model": "claude:claude-opus-4-8"
        }))
        .unwrap();
        assert!(
            agents
                .validate_swarm_model_request(input.model.as_deref())
                .is_err()
        );
        agents.swarm_model_selection = true;
        assert!(
            agents
                .validate_swarm_model_request(input.model.as_deref())
                .is_ok()
        );
        assert!(
            agents
                .validate_swarm_model_request(Some("claude-api:claude-opus-4-8"))
                .is_err()
        );
        agents.swarm_model_selection = false;
    }
}

#[test]
fn coordinator_tool_calls_strip_raw_model_and_profile_overrides() {
    let raw_model_input: CommunicateInput = serde_json::from_value(json!({
        "action": "spawn",
        "label": "worker",
        "model": "claude-api:claude-opus-4-8"
    }))
    .unwrap();
    let profile_input: CommunicateInput = serde_json::from_value(json!({
        "action": "spawn",
        "label": "worker",
        "profile": "architect"
    }))
    .unwrap();
    // Agent/LLM execution mode strips both raw models and suggested profiles.
    assert_eq!(
        super::super::effective_tool_spawn_model(
            crate::tool::ToolExecutionMode::AgentTurn,
            &raw_model_input,
        ),
        None
    );
    assert_eq!(
        super::super::effective_tool_spawn_model(
            crate::tool::ToolExecutionMode::AgentTurn,
            &profile_input,
        ),
        None
    );
    // Direct execution still preserves explicit input for local callers
    // (server-side policy remains authoritative over socket boundaries).
    assert_eq!(
        super::super::effective_tool_spawn_model(
            crate::tool::ToolExecutionMode::Direct,
            &profile_input,
        )
        .as_deref(),
        Some("profile:architect")
    );
}

#[test]
fn schema_hides_profile_and_model_by_default_even_with_autoselect_enabled() {
    let mut schema = CommunicateTool::new().parameters_schema();
    let defaults = crate::config::AgentsConfig::default();
    assert!(defaults.swarm_model_autoselect);
    super::super::apply_swarm_model_policy(&mut schema, &defaults);
    assert!(schema["properties"].get("profile").is_none());
    assert!(schema["properties"].get("model").is_none());
}

#[test]
fn profile_travels_as_profile_reference_and_wins_over_model() {
    let input: CommunicateInput = serde_json::from_value(
        json!({"action": "spawn", "profile": " research ", "model": "openai:gpt-5.5"}),
    )
    .unwrap();
    assert_eq!(input.spawn_model().as_deref(), Some("profile:research"));
    let input: CommunicateInput =
        serde_json::from_value(json!({"action": "spawn", "model": "openai:gpt-5.5"})).unwrap();
    assert_eq!(input.spawn_model().as_deref(), Some("openai:gpt-5.5"));
}

#[test]
fn profile_catalog_lists_profiles_or_explains_fallback() {
    let empty = super::super::format_profile_catalog(&[]);
    assert!(empty.contains("No agent profiles configured"));
    let listed = super::super::format_profile_catalog(&[crate::config::AgentProfile {
        name: "coder".into(),
        model: "claude:sonnet".into(),
        description: "Code edits".into(),
        effort: Some("medium".into()),
    }]);
    assert!(listed.contains("- coder: claude:sonnet effort=medium - Code edits"));
    // It leads the list_models output, so it must not start with a blank line.
    assert!(listed.starts_with("Agent profiles"));
    assert!(listed.ends_with("\n\n"));
}

#[test]
fn schema_requires_a_nonblank_label_for_spawn() {
    let schema = CommunicateTool::new().parameters_schema();
    assert_eq!(schema["properties"]["label"]["minLength"], json!(1));
    assert!(
        schema["properties"]["label"]["description"]
            .as_str()
            .expect("label description")
            .contains("Required for spawn")
    );
    assert!(schema["properties"]["action"].get("description").is_none());

    let branches = schema["anyOf"]
        .as_array()
        .expect("swarm schema should declare action-specific branches");
    let spawn_branch = branches
        .iter()
        .find(|branch| branch["properties"]["action"]["enum"] == json!(["spawn"]))
        .expect("spawn schema branch");
    assert_eq!(spawn_branch["required"], json!(["action", "label"]));
    let prompt_description = schema["properties"]["prompt"]["description"]
        .as_str()
        .expect("prompt description");
    assert!(prompt_description.contains("Extra spawn context"));
    assert!(prompt_description.contains("not lane tasks"));
    assert!(
        schema["properties"]["label"]["description"]
            .as_str()
            .expect("label description")
            .contains("source of truth")
    );

    let non_spawn_branch = branches
        .iter()
        .find(|branch| {
            branch["properties"]["action"]["enum"]
                .as_array()
                .is_some_and(|actions| !actions.contains(&json!("spawn")))
        })
        .expect("non-spawn schema branch");
    assert_eq!(non_spawn_branch["required"], json!(["action"]));
}

#[test]
fn schema_branches_only_require_properties_they_declare() {
    // Gemini rejects the entire request when a `required` entry names a property
    // the same object does not define, which made every tool-enabled Gemini call
    // fail on this tool's spawn branch (issue #655).
    let schema = CommunicateTool::new().parameters_schema();
    for branch in schema["anyOf"].as_array().expect("schema branches") {
        let declared = branch["properties"]
            .as_object()
            .expect("branch properties")
            .keys()
            .cloned()
            .collect::<Vec<_>>();
        for required in branch["required"].as_array().expect("branch required") {
            let name = required.as_str().expect("required name");
            assert!(
                declared.iter().any(|known| known == name),
                "branch requires '{name}' without declaring it: {branch}"
            );
        }
    }
}

#[test]
fn spawn_label_validation_rejects_missing_or_blank_labels() {
    let missing: CommunicateInput =
        serde_json::from_value(json!({"action": "spawn"})).expect("spawn input");
    assert_eq!(
        missing
            .required_spawn_label()
            .expect_err("missing label must fail")
            .to_string(),
        "'label' is required for spawn action"
    );

    let blank: CommunicateInput = serde_json::from_value(json!({
        "action": "spawn",
        "label": "  \n\t "
    }))
    .expect("spawn input");
    assert_eq!(
        blank
            .required_spawn_label()
            .expect_err("blank label must fail")
            .to_string(),
        "'label' must not be blank for spawn action"
    );
}

#[test]
fn spawn_label_validation_trims_valid_labels() {
    let params: CommunicateInput = serde_json::from_value(json!({
        "action": "spawn",
        "label": "  api reviewer  "
    }))
    .expect("spawn input");
    assert_eq!(
        params.required_spawn_label().expect("valid label"),
        "api reviewer"
    );
}

#[tokio::test]
async fn spawn_execute_rejects_missing_label_before_sending_request() {
    let working_dir = tempfile::tempdir().expect("working dir");
    let error = CommunicateTool::new()
        .execute(
            json!({"action": "spawn", "prompt": "review the API"}),
            test_ctx("session-parent", working_dir.path()),
        )
        .await
        .expect_err("missing spawn label must fail locally");

    assert_eq!(error.to_string(), "'label' is required for spawn action");
}

#[test]
fn description_includes_swarm_prompt_guidance() {
    let tool = CommunicateTool::new();
    let description = tool.description();
    assert!(
        description.starts_with("Coordinate agents"),
        "description should lead with the short coordination summary"
    );
    assert!(
        description.contains("Swarm prompt"),
        "description should embed the swarm prompt section"
    );
}

#[test]
fn existing_tool_keeps_prompt_while_new_tool_loads_edit() {
    let _guard = crate::storage::lock_test_env();
    let prev_home = std::env::var_os("RAYU_HOME");
    let rayu_home = tempfile::tempdir().unwrap();
    crate::env::set_var("RAYU_HOME", rayu_home.path());

    let project = tempfile::tempdir().unwrap();
    let prompt_dir = project.path().join(".rayu");
    std::fs::create_dir_all(&prompt_dir).unwrap();
    let prompt_path = prompt_dir.join("swarm-prompt.md");
    std::fs::write(&prompt_path, "first routing version").unwrap();

    // Untrusted workspace must ignore repo-local .rayu/swarm-prompt.md.
    let untrusted = CommunicateTool::new_for_working_dir(Some(project.path()));
    assert!(!untrusted.description().contains("first routing version"));

    crate::config::Config::trust_workspace(project.path()).unwrap();
    let existing = CommunicateTool::new_for_working_dir(Some(project.path()));
    std::fs::write(&prompt_path, "second routing version").unwrap();
    let newly_created = CommunicateTool::new_for_working_dir(Some(project.path()));

    assert!(existing.description().contains("first routing version"));
    assert!(!existing.description().contains("second routing version"));
    assert!(
        newly_created
            .description()
            .contains("second routing version")
    );

    if let Some(prev_home) = prev_home {
        crate::env::set_var("RAYU_HOME", prev_home);
    } else {
        crate::env::remove_var("RAYU_HOME");
    }
}

#[test]
fn spawning_action_inputs_preserve_requested_model() {
    for action in ["spawn", "assign_task", "assign_next"] {
        for model in [
            "z-ai/glm-5.2:free",
            "openai-api:gpt-5.5",
            "inherit",
            "coordinator",
            "  ",
        ] {
            let input: CommunicateInput = serde_json::from_value(json!({
                "action": action,
                "label": "reviewer",
                "model": model
            }))
            .unwrap();
            assert_eq!(input.model.as_deref(), Some(model));
        }
    }
}

#[test]
fn spawning_action_inputs_allow_omitted_or_null_model() {
    for action in ["spawn", "assign_task", "assign_next"] {
        let without_model: CommunicateInput =
            serde_json::from_value(json!({"action": action, "label": "reviewer"})).unwrap();
        assert!(without_model.model.is_none());
        let null_model: CommunicateInput = serde_json::from_value(json!({
            "action": action,
            "label": "reviewer",
            "model": null
        }))
        .unwrap();
        assert!(null_model.model.is_none());
    }
}

#[test]
fn format_swarm_model_list_renders_routes_and_default() {
    let routes = vec![
        rayucode_provider_core::ModelRoute {
            model: "gpt-5.5".to_string(),
            provider: "OpenAI".to_string(),
            api_method: "openai-api-key".to_string(),
            available: true,
            presentation: None,
            detail: "API key".to_string(),
            usage: None,
            cheapness: None,
            access: None,
        },
        rayucode_provider_core::ModelRoute {
            model: "claude-fable-5".to_string(),
            provider: "Anthropic".to_string(),
            api_method: "anthropic-api-key".to_string(),
            available: false,
            presentation: None,
            detail: String::new(),
            usage: None,
            cheapness: None,
            access: None,
        },
    ];
    let output =
        format_swarm_model_list(Some("claude-fable-5"), Some("openai-api:gpt-5.5"), &routes);
    assert!(output.contains("Current coordinator model: claude-fable-5"));
    assert!(output.contains("Effective subagent worker model: openai-api:gpt-5.5"));
    assert!(output.contains("informational only"));
    assert!(output.contains("cannot be overridden by the coordinator"));
    assert!(output.contains("gpt-5.5 via OpenAI [openai-api-key] (API key)"));
    assert!(output.contains("claude-fable-5 via Anthropic [anthropic-api-key] [unavailable]"));
    assert!(!output.contains("pass `model`"));
    assert!(!output.contains("pass effort"));
}

#[test]
fn format_swarm_model_list_caps_huge_catalogs_and_filters() {
    let route = |model: String, available: bool| rayucode_provider_core::ModelRoute {
        model,
        provider: "OpenRouter".to_string(),
        api_method: "openrouter".to_string(),
        available,
        presentation: None,
        detail: String::new(),
        usage: None,
        cheapness: None,
        access: None,
    };
    let mut routes: Vec<_> = (0..3000)
        .map(|i| route(format!("vendor/model-{i}"), i % 2 == 0))
        .collect();
    routes.push(route("anthropic/claude-future-9".into(), true));
    let output = format_swarm_model_list_filtered(None, None, &routes, None);
    let listed = output.lines().filter(|l| l.starts_with("- ")).count();
    assert_eq!(listed, super::super::MAX_LISTED_ROUTES);
    assert!(output.contains("more route(s) not shown"));
    // Bounded well under the 50k-token single-output guard.
    assert!(output.len() < 20_000, "{}", output.len());
    // Available routes are listed before unavailable ones.
    assert!(!output.contains("[unavailable]"));
    let output = format_swarm_model_list_filtered(None, None, &routes, Some("CLAUDE"));
    assert!(output.contains("anthropic/claude-future-9"));
    assert!(!output.contains("not shown"));
    let output = format_swarm_model_list_filtered(None, None, &routes, Some("zzz"));
    assert!(output.contains("No routes match \"zzz\""));
}

#[test]
fn format_swarm_model_list_handles_empty_catalog() {
    let output = format_swarm_model_list(None, None, &[]);
    assert!(output.contains("Current coordinator model: unknown"));
    assert!(output.contains("Subagent worker model follows user/admin policy"));
    assert!(!output.contains("unless model is passed"));
    assert!(output.contains("No model routes reported"));
}

#[test]
fn schema_does_not_advertise_explicit_completion_reporting() {
    let tool = CommunicateTool::new();
    let schema = tool.parameters_schema();
    let serialized = schema.to_string();
    assert!(!serialized.contains("report"), "{serialized}");
    assert!(!serialized.contains("validation"), "{serialized}");
    assert!(!serialized.contains("follow_up"), "{serialized}");
}

#[test]
fn legacy_report_input_remains_compatible() {
    let input: super::CommunicateInput = serde_json::from_value(json!({
        "action": "report",
        "message": "Implemented the change.",
        "status": "completed",
        "validation": "Tests passed.",
        "follow_up": "None."
    }))
    .expect("old transcripts and scripts can still deserialize reports");
    assert_eq!(input.action, "report");
    assert_eq!(input.status.as_deref(), Some("completed"));
    assert_eq!(input.validation.as_deref(), Some("Tests passed."));
    assert_eq!(input.follow_up.as_deref(), Some("None."));
}

#[test]
fn schema_advertises_a_lean_lane_first_action_set() {
    let schema = CommunicateTool::new().parameters_schema();
    let props = schema["properties"]
        .as_object()
        .expect("swarm schema should have properties");
    let actions: Vec<&str> = schema["properties"]["action"]["enum"]
        .as_array()
        .expect("action enum")
        .iter()
        .filter_map(|a| a.as_str())
        .collect();
    for kept in [
        "spawn",
        "message",
        "status",
        "plan_status",
        "list",
        "summary",
        "await_members",
        "stop",
        "resume",
        "retry",
        "list_models",
    ] {
        assert!(
            actions.contains(&kept),
            "{kept} should be offered: {actions:?}"
        );
    }
    for hidden in [
        "report",
        "propose_plan",
        "approve_plan",
        "reject_plan",
        "assign_task",
        "assign_next",
        "launch",
        "fill_slots",
        "run_plan",
        "resync_plan",
        "share",
        "read",
        "start_task",
        "salvage",
        "subscribe_channel",
        "task_graph",
    ] {
        assert!(!actions.contains(&hidden), "{hidden} should not be offered");
    }
    assert!(
        actions.len() <= 16,
        "keep the swarm tool small: {actions:?}"
    );
    for kept in [
        "message",
        "to_session",
        "target_session",
        "channel",
        "label",
        "phase",
        "prompt",
        "session_ids",
        "delivery",
        "wake",
    ] {
        assert!(props.contains_key(kept), "{kept} param should be offered");
    }
    for dropped in [
        "status",
        "validation",
        "follow_up",
        "key",
        "value",
        "proposer_session",
        "reason",
        "role",
        "plan_items",
    ] {
        assert!(
            !props.contains_key(dropped),
            "{dropped} belongs to hidden actions"
        );
    }
}
