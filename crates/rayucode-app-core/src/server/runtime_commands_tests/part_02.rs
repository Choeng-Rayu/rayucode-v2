use super::*;

#[test]
fn leading_swarm_scope_flags_preserve_flags_inside_message_text() {
    let args: Vec<String> = vec![
        "--swarm".into(),
        "swm_alpha".into(),
        "worker-1".into(),
        "please".into(),
        "verify".into(),
        "--swarm".into(),
        "and".into(),
        "--all-swarms".into(),
    ];
    let (swarm_id, all_swarms, rest) =
        extract_leading_swarm_scope_flags(&args).expect("leading flags should parse");
    assert_eq!(swarm_id.as_deref(), Some("swm_alpha"));
    assert!(!all_swarms);
    assert_eq!(
        rest,
        vec![
            "worker-1",
            "please",
            "verify",
            "--swarm",
            "and",
            "--all-swarms"
        ]
    );

    let missing = extract_leading_swarm_scope_flags(&["--swarm".into()]);
    assert!(missing.is_err());

    let (_, _, after_sep) = extract_swarm_scope_flags(&[
        "--swarm".into(),
        "swm_beta".into(),
        "--".into(),
        "--all-swarms".into(),
    ])
    .expect("double-dash stops option parsing");
    assert_eq!(after_sep, vec!["--all-swarms"]);
}

#[test]
fn skills_install_args_parse_source_filters_and_scope() {
    let (src, skills, scope) = parse_skills_install_args(&[
        "https://obsidian.md/help/connectors".into(),
        "--skill".into(),
        "obsidian-markdown".into(),
        "--scope".into(),
        "project".into(),
    ])
    .expect("parse install args");
    assert_eq!(src, "https://obsidian.md/help/connectors");
    assert_eq!(skills, vec!["obsidian-markdown".to_string()]);
    assert_eq!(scope, crate::skill::install::SkillInstallScope::Project);

    let (src2, skills2, scope2) =
        parse_skills_install_args(&["obsidian".into()]).expect("default scope");
    assert_eq!(src2, "obsidian");
    assert!(skills2.is_empty());
    assert_eq!(scope2, crate::skill::install::SkillInstallScope::Global);

    assert!(parse_skills_install_args(&[]).is_err());
    assert!(
        parse_skills_install_args(&["obsidian".into(), "--scope".into(), "bogus".into()]).is_err()
    );
}

#[tokio::test]
async fn unified_subagent_model_handles_legacy_conflict_restart_and_two_clients() {
    let _lock = crate::storage::lock_test_env();
    let home = tempfile::TempDir::new().unwrap();
    let previous = std::env::var_os("RAYU_HOME");
    crate::env::set_var("RAYU_HOME", home.path());
    crate::config::Config::invalidate_cache();

    let provider: Arc<dyn crate::provider::Provider> = Arc::new(NoInferenceProvider::default());
    let registry = crate::tool::Registry::new(provider.clone()).await;

    // 1. Legacy-only session (no sidecar or sync marker).
    let mut session = crate::session::Session::create_with_id("unify_clients".into(), None, None);
    session.subagent_model = Some("rayu:legacy-only".into());
    session.save_prepared().unwrap();

    let mut agent = crate::agent::Agent::new_with_session(
        provider.clone(),
        registry.clone(),
        crate::session::Session::load("unify_clients").unwrap(),
        None,
    );
    let (sub_legacy, _) = execute(
        &mut agent,
        RuntimeCommand::SubagentModel,
        &["show".into()],
        true,
        Value::Null,
    )
    .await
    .unwrap();
    assert_eq!(sub_legacy["model"], "rayu:legacy-only");
    assert_eq!(sub_legacy["decision"]["source"], "legacy_session_pin");
    assert!(sub_legacy["legacy_conflict"].is_null());

    // 2. Conflicting pins (old sidecar written without sync marker vs legacy session field).
    let meta_path = crate::session::session_path("unify_clients")
        .unwrap()
        .with_file_name("unify_clients.agent-models.meta");
    std::fs::write(&meta_path, r#"{"swarm":"rayu:canonical-wins"}"#).unwrap();

    let (sub_conflict, conflict_msg) = execute(
        &mut agent,
        RuntimeCommand::SubagentModel,
        &["show".into()],
        true,
        Value::Null,
    )
    .await
    .unwrap();
    assert_eq!(sub_conflict["decision"]["source"], "session_override");
    assert_eq!(sub_conflict["decision"]["model"], "canonical-wins");
    assert_eq!(
        sub_conflict["legacy_conflict"]["canonical"],
        "rayu:canonical-wins"
    );
    assert_eq!(
        sub_conflict["legacy_conflict"]["legacy"],
        "rayu:legacy-only"
    );
    assert!(
        conflict_msg.contains("takes precedence over legacy pin"),
        "{conflict_msg}"
    );

    let (agents_conflict, _) = execute(&mut agent, RuntimeCommand::Agents, &[], true, Value::Null)
        .await
        .unwrap();
    assert_eq!(
        agents_conflict["legacy_conflict"]["canonical"],
        "rayu:canonical-wins"
    );

    // 3. Two attached clients observe updates from legacy SetSubagentModel and clear.
    let agent_arc = Arc::new(tokio::sync::Mutex::new(agent));
    let (tx1, mut rx1) = tokio::sync::mpsc::unbounded_channel();
    let (tx2, mut rx2) = tokio::sync::mpsc::unbounded_channel();
    let mut member = crate::server::SwarmMember {
        session_id: "unify_clients".into(),
        event_tx: tx1.clone(),
        event_txs: std::collections::HashMap::from([
            ("client-a".into(), tx1.clone()),
            ("client-b".into(), tx2.clone()),
        ]),
        working_dir: None,
        swarm_id: None,
        swarm_enabled: false,
        status: "ready".into(),
        detail: None,
        task_label: None,
        friendly_name: Some("unify".into()),
        report_back_to_session_id: None,
        latest_completion_report: None,
        role: "agent".into(),
        joined_at: std::time::Instant::now(),
        last_status_change: std::time::Instant::now(),
        is_headless: false,
        output_tail: None,
        todo_progress: None,
        todo_items: Vec::new(),
        runtime: crate::protocol::SwarmMemberRuntime::default(),
    };
    member.event_tx = tx1.clone();
    let swarm_members = Arc::new(tokio::sync::RwLock::new(std::collections::HashMap::from([
        ("unify_clients".to_string(), member),
    ])));

    crate::server::client_actions::handle_set_subagent_model(
        77,
        "unify_clients",
        Some("rayu:shared-worker".into()),
        &agent_arc,
        &swarm_members,
        &tx1,
    )
    .await;

    // Caller gets Done { id: 77 } AND both clients receive AgentModelsChanged.
    let mut saw_done_1 = false;
    let mut saw_changed_1 = false;
    while let Ok(ev) = rx1.try_recv() {
        match ev {
            crate::protocol::ServerEvent::Done { id: 77 } => saw_done_1 = true,
            crate::protocol::ServerEvent::AgentModelsChanged { overrides, .. }
                if overrides.get("swarm").map(String::as_str) == Some("rayu:shared-worker") =>
            {
                saw_changed_1 = true;
            }
            _ => {}
        }
    }
    assert!(
        saw_done_1,
        "legacy SetSubagentModel caller must receive Done"
    );
    assert!(saw_changed_1, "caller must receive AgentModelsChanged");
    assert!(matches!(
        rx2.try_recv(),
        Ok(crate::protocol::ServerEvent::AgentModelsChanged { overrides, .. })
            if overrides.get("swarm").map(String::as_str) == Some("rayu:shared-worker")
    ));

    // Conflict is resolved after migration write!
    let (sub_after_migrate, _) = execute_subagent_model_lock_free(
        "unify_clients",
        &provider,
        rayucode_core::product::Product::Cli,
        &["show".into()],
    )
    .unwrap();
    assert!(sub_after_migrate["legacy_conflict"].is_null());
    assert_eq!(sub_after_migrate["model"], "rayu:shared-worker");

    // 4. Legacy reset (None) clears both canonical and legacy even across restart/reload.
    crate::server::client_actions::handle_set_subagent_model(
        78,
        "unify_clients",
        None,
        &agent_arc,
        &swarm_members,
        &tx1,
    )
    .await;
    assert!(matches!(
        rx2.try_recv(),
        Ok(crate::protocol::ServerEvent::AgentModelsChanged { overrides, .. })
            if !overrides.contains_key("swarm")
    ));
    let reloaded = crate::session::Session::load("unify_clients").unwrap();
    assert_eq!(reloaded.subagent_model, None);
    assert_eq!(reloaded.agent_model_overrides.get("swarm"), None);
    assert_eq!(reloaded.effective_subagent_model(), None);

    if let Some(previous) = previous {
        crate::env::set_var("RAYU_HOME", previous);
    } else {
        crate::env::remove_var("RAYU_HOME");
    }
    crate::config::Config::invalidate_cache();
}

#[test]
fn command_mutates_agent_models_distinguishes_reads_from_writes() {
    assert!(!command_mutates_agent_models(RuntimeCommand::Agents, &[]));
    assert!(!command_mutates_agent_models(
        RuntimeCommand::Agents,
        &["show".into()]
    ));
    assert!(!command_mutates_agent_models(
        RuntimeCommand::Agents,
        &["global".into(), "status".into()]
    ));
    assert!(!command_mutates_agent_models(
        RuntimeCommand::Agents,
        &["profile".into(), "list".into()]
    ));
    assert!(command_mutates_agent_models(
        RuntimeCommand::Agents,
        &["swarm".into(), "rayu:worker-b".into()]
    ));
    assert!(command_mutates_agent_models(
        RuntimeCommand::Agents,
        &["global".into(), "swarm".into(), "default".into()]
    ));
    assert!(command_mutates_agent_models(
        RuntimeCommand::Agents,
        &[
            "profile".into(),
            "add".into(),
            "coder".into(),
            "rayu:worker-b".into()
        ]
    ));

    assert!(!command_mutates_agent_models(
        RuntimeCommand::SubagentModel,
        &[]
    ));
    assert!(!command_mutates_agent_models(
        RuntimeCommand::SubagentModel,
        &["show".into()]
    ));
    assert!(!command_mutates_agent_models(
        RuntimeCommand::SubagentModel,
        &["global".into(), "status".into()]
    ));
    assert!(command_mutates_agent_models(
        RuntimeCommand::SubagentModel,
        &["rayu:worker-b".into()]
    ));
    assert!(command_mutates_agent_models(
        RuntimeCommand::SubagentModel,
        &["global".into(), "default".into()]
    ));
}

struct ProductScopedRayuTestProvider {
    product: std::sync::Mutex<rayucode_core::product::Product>,
}

#[async_trait::async_trait]
impl crate::provider::Provider for ProductScopedRayuTestProvider {
    async fn complete(
        &self,
        _messages: &[crate::message::Message],
        _tools: &[crate::message::ToolDefinition],
        _system: &str,
        _resume_session_id: Option<&str>,
    ) -> anyhow::Result<crate::provider::EventStream> {
        anyhow::bail!("unused")
    }
    fn name(&self) -> &str {
        "rayu"
    }
    fn display_name(&self) -> String {
        "Rayu".to_string()
    }
    fn model(&self) -> String {
        "main-a".to_string()
    }
    fn client_product(&self) -> rayucode_core::product::Product {
        *self.product.lock().unwrap()
    }
    fn set_client_product(&self, product: rayucode_core::product::Product) {
        *self.product.lock().unwrap() = product;
    }
    fn hosted_default_subagent_model_for(
        &self,
        product: rayucode_core::product::Product,
    ) -> rayucode_provider_core::HostedDefaultSubagentModel {
        match product {
            rayucode_core::product::Product::Cli => {
                rayucode_provider_core::HostedDefaultSubagentModel::Configured("cli-worker".into())
            }
            rayucode_core::product::Product::Desktop => {
                rayucode_provider_core::HostedDefaultSubagentModel::Configured(
                    "desktop-worker".into(),
                )
            }
            rayucode_core::product::Product::Vscode => {
                rayucode_provider_core::HostedDefaultSubagentModel::Unset
            }
        }
    }
    fn fork(&self) -> Arc<dyn crate::provider::Provider> {
        Arc::new(Self {
            product: std::sync::Mutex::new(self.client_product()),
        })
    }
}

#[test]
fn global_snapshots_respect_calling_client_product_and_format_global_with_session_override() {
    let _guard = crate::storage::lock_test_env();
    let home = tempfile::TempDir::new().unwrap();
    let previous = std::env::var_os("RAYU_HOME");
    crate::env::set_var("RAYU_HOME", home.path());
    crate::config::Config::invalidate_cache();

    let cli_template: Arc<dyn crate::provider::Provider> =
        Arc::new(ProductScopedRayuTestProvider {
            product: std::sync::Mutex::new(rayucode_core::product::Product::Cli),
        });

    // Desktop calling sessionless `/subagent-model` or `/agents` on a CLI-initialized
    // shared daemon must observe Desktop's Rayu default, not CLI's.
    let desktop_sub = global_subagent_model_snapshot_json(
        &cli_template,
        rayucode_core::product::Product::Desktop,
    );
    assert_eq!(desktop_sub["rayu_default_subagent_model"], "desktop-worker");
    assert_eq!(desktop_sub["decision"]["model"], "desktop-worker");

    let desktop_agents =
        global_agents_snapshot_json(&cli_template, rayucode_core::product::Product::Desktop);
    assert_eq!(
        desktop_agents["rayu_default_subagent_model"],
        "desktop-worker"
    );
    assert_eq!(
        desktop_agents["subagent_decision"]["model"],
        "desktop-worker"
    );

    let vscode_sub =
        global_subagent_model_snapshot_json(&cli_template, rayucode_core::product::Product::Vscode);
    assert!(vscode_sub["rayu_default_subagent_model"].is_null());
    assert_eq!(vscode_sub["decision"]["source"], "inherit_parent");

    // When updating global scope while a session override exists, the summary
    // reports both the global save and the active session override.
    let msg = format_subagent_model_snapshot_message(&json!({
        "scope": "global",
        "configured_default": "rayu:global-c",
        "effective_model": "rayu:session-d",
        "source": "session_override",
        "source_label": "session override",
    }));
    assert!(
        msg.contains("Global subagent model: rayu:global-c"),
        "{msg}"
    );
    assert!(
        msg.contains("Active in this session: rayu:session-d"),
        "{msg}"
    );

    if let Some(previous) = previous {
        crate::env::set_var("RAYU_HOME", previous);
    } else {
        crate::env::remove_var("RAYU_HOME");
    }
    crate::config::Config::invalidate_cache();
}
