use super::part_02::RecordingCompleteRayuProvider;
use super::*;

#[tokio::test]
async fn all_four_launch_paths_agree_and_one_run_override_does_not_stick() {
    let _lock = crate::storage::lock_test_env();
    let temp = tempfile::TempDir::new().unwrap();
    let previous = std::env::var_os("RAYU_HOME");
    crate::env::set_var("RAYU_HOME", temp.path());
    // Configure a profile with effort = "high" to verify profile effort preservation
    // and ensure a planner `subagent_type` naming it cannot override the worker default.
    std::fs::write(
        temp.path().join("config.toml"),
        "[[agents.profiles]]\nname = \"architect\"\nmodel = \"rayu:arch-model-9\"\neffort = \"high\"\n",
    )
    .unwrap();
    crate::config::Config::invalidate_cache();

    let completed_models = Arc::new(std::sync::Mutex::new(Vec::new()));
    let provider_template: Arc<dyn Provider> = Arc::new(RecordingCompleteRayuProvider {
        model: std::sync::Mutex::new("main-a".to_string()),
        effort: std::sync::Mutex::new(None),
        admin_default: Some("admin-b".to_string()),
        completed_models: Arc::clone(&completed_models),
    });

    let registry = Registry::new(provider_template.clone()).await;
    let mut coord_session =
        crate::session::Session::create_with_id("four_paths_coord".into(), None, None);
    coord_session.model = Some("main-a".into());
    coord_session.provider_key = Some("rayu".into());
    coord_session.route_api_method = Some("rayu".into());
    coord_session.save_prepared().unwrap();
    let coord_agent = Arc::new(Mutex::new(Agent::new_with_session(
        provider_template.fork(),
        registry,
        coord_session,
        None,
    )));

    let sessions = Arc::new(crate::server::session_manager::SessionManager::from_agents(
        HashMap::new(),
    ));
    sessions
        .register_new("four_paths_coord".into(), Arc::clone(&coord_agent))
        .await
        .unwrap();

    let state = crate::server::SwarmState::new(
        HashMap::new(),
        HashMap::new(),
        HashMap::new(),
        HashMap::new(),
    );
    let (coord_member, mut coord_rx) =
        member("four_paths_coord", Some("swarm-four"), "coordinator");
    state
        .members
        .write()
        .await
        .insert("four_paths_coord".into(), coord_member);
    state.swarms_by_id.write().await.insert(
        "swarm-four".into(),
        HashSet::from(["four_paths_coord".into()]),
    );
    state
        .coordinators
        .write()
        .await
        .insert("swarm-four".into(), "four_paths_coord".into());

    let global_session_id = Arc::new(RwLock::new("four_paths_coord".to_string()));
    let mcp = Arc::new(crate::mcp::SharedMcpPool::new(Default::default()));
    let channel_subs = Arc::new(RwLock::new(HashMap::new()));
    let channel_subs_by_session = Arc::new(RwLock::new(HashMap::new()));
    let event_history = Arc::new(RwLock::new(VecDeque::new()));
    let event_counter = Arc::new(AtomicU64::new(0));
    let swarm_event_tx = broadcast::channel(16).0;
    let soft_interrupts = Arc::new(RwLock::new(HashMap::new()));
    let client_connections = Arc::new(RwLock::new(HashMap::new()));
    let shared_context = Arc::new(RwLock::new(HashMap::new()));
    let mutation_runtime = crate::server::SwarmMutationRuntime::default();

    // 1. Coordinator autonomous spawn (omitted model) -> picks Rayu admin default `admin-b`.
    let coord_spawn_id = super::super::spawn_swarm_agent_with_policy(
        "four_paths_coord",
        "swarm-four",
        None,
        false,
        None,
        None,
        Some(crate::config::SwarmSpawnMode::Headless),
        None,
        None,
        Some("coord-lane".into()),
        None,
        None,
        true,
        &sessions,
        &global_session_id,
        &provider_template,
        &state.members,
        &state.swarms_by_id,
        &state.coordinators,
        &state.plans,
        &event_history,
        &event_counter,
        &swarm_event_tx,
        &mcp,
        &soft_interrupts,
        &client_connections,
    )
    .await
    .unwrap();
    let coord_worker_model = sessions
        .read()
        .await
        .get(&coord_spawn_id)
        .unwrap()
        .lock()
        .await
        .provider_model();
    assert_eq!(coord_worker_model, "admin-b");

    // 2. Manual human `/subagent` (no `--model`) -> agrees and picks `admin-b`.
    let manual_default = super::super::spawn_human_subagent_direct(
        "four_paths_coord",
        "manual-default",
        "",
        None,
        None,
        None,
        &sessions,
        &global_session_id,
        &provider_template,
        &state.members,
        &state.swarms_by_id,
        &state.coordinators,
        &state.plans,
        &channel_subs,
        &channel_subs_by_session,
        &event_history,
        &event_counter,
        &swarm_event_tx,
        &mcp,
        &soft_interrupts,
        &mutation_runtime,
        &client_connections,
    )
    .await
    .unwrap();
    let manual_default_model = sessions
        .read()
        .await
        .get(&manual_default.session_id)
        .unwrap()
        .lock()
        .await
        .provider_model();
    assert_eq!(manual_default_model, "admin-b");

    // 3. Runtime command `/subagent` (no `--model`) -> agrees and picks `admin-b`.
    let swarm_ctx = crate::server::runtime_commands::SwarmControlContext {
        sessions: &sessions,
        global_session_id: &global_session_id,
        provider_template: &provider_template,
        mcp_pool: &mcp,
        swarm_members: &state.members,
        swarms_by_id: &state.swarms_by_id,
        swarm_coordinators: &state.coordinators,
        swarm_plans: &state.plans,
        shared_context: &shared_context,
        channel_subscriptions: &channel_subs,
        channel_subscriptions_by_session: &channel_subs_by_session,
        event_history: &event_history,
        event_counter: &event_counter,
        swarm_event_tx: &swarm_event_tx,
        soft_interrupt_queues: &soft_interrupts,
        client_connections: &client_connections,
        swarm_mutation_runtime: &mutation_runtime,
    };
    let (rt_default_data, _) =
        crate::server::runtime_commands::execute_role_launch_with_swarm_context(
            &swarm_ctx,
            "four_paths_coord",
            None,
            rayucode_harness_api::RuntimeCommand::Subagent,
            &["inspect".into(), "routing".into()],
        )
        .await
        .unwrap();
    let rt_default_id = rt_default_data["spawned_session_id"].as_str().unwrap();
    let rt_default_model = sessions
        .read()
        .await
        .get(rt_default_id)
        .unwrap()
        .lock()
        .await
        .provider_model();
    assert_eq!(rt_default_model, "admin-b");

    // 4. Separate swarm task runner (`run_swarm_task`) -> agrees and picks `admin-b`,
    //    even when `subagent_type` names the "architect" profile!
    completed_models.lock().unwrap().clear();
    let task_out = crate::server::swarm::run_swarm_task(
        Arc::clone(&coord_agent),
        "background task",
        "architect",
        "do work",
    )
    .await
    .unwrap();
    assert_eq!(task_out, "done");
    assert_eq!(
        completed_models.lock().unwrap().as_slice(),
        &["admin-b".to_string()],
        "run_swarm_task must use shared policy and ignore planner subagent_type profile"
    );

    // 5. Explicit human one-run `--model profile:architect` preserves profile effort ("high")
    //    and applies to ONLY that launch (does not mutate saved session choice).
    let (rt_override_data, _) =
        crate::server::runtime_commands::execute_role_launch_with_swarm_context(
            &swarm_ctx,
            "four_paths_coord",
            None,
            rayucode_harness_api::RuntimeCommand::Subagent,
            &[
                "--model".into(),
                "profile:architect".into(),
                "one-off".into(),
            ],
        )
        .await
        .unwrap();
    let rt_override_id = rt_override_data["spawned_session_id"].as_str().unwrap();
    {
        let child = sessions.read().await.get(rt_override_id).cloned().unwrap();
        let guard = child.lock().await;
        assert_eq!(guard.provider_model(), "arch-model-9");
        assert_eq!(
            guard.provider_handle().reasoning_effort().as_deref(),
            Some("high"),
            "profile effort must be preserved on one-run human override"
        );
    }
    // Session preference was NOT mutated by the one-run override; next spawn returns to `admin-b`.
    assert_eq!(coord_agent.lock().await.subagent_model(), None);
    let after_override = super::super::spawn_human_subagent_direct(
        "four_paths_coord",
        "after-override",
        "",
        None,
        None,
        None,
        &sessions,
        &global_session_id,
        &provider_template,
        &state.members,
        &state.swarms_by_id,
        &state.coordinators,
        &state.plans,
        &channel_subs,
        &channel_subs_by_session,
        &event_history,
        &event_counter,
        &swarm_event_tx,
        &mcp,
        &soft_interrupts,
        &mutation_runtime,
        &client_connections,
    )
    .await
    .unwrap();
    assert_eq!(
        sessions
            .read()
            .await
            .get(&after_override.session_id)
            .unwrap()
            .lock()
            .await
            .provider_model(),
        "admin-b"
    );

    // 6. `/review` retains independent `review` role model (including profile effort) and Plan mode.
    coord_agent
        .lock()
        .await
        .set_agent_model_override("review", Some("profile:architect".into()))
        .unwrap();
    let (review_data, _) = crate::server::runtime_commands::execute_role_launch_with_swarm_context(
        &swarm_ctx,
        "four_paths_coord",
        None,
        rayucode_harness_api::RuntimeCommand::Review,
        &["check".into(), "diff".into()],
    )
    .await
    .unwrap();
    let review_id = review_data["spawned_session_id"].as_str().unwrap();
    {
        let child = sessions.read().await.get(review_id).cloned().unwrap();
        let guard = child.lock().await;
        assert_eq!(guard.provider_model(), "arch-model-9");
        assert_eq!(
            guard.provider_handle().reasoning_effort().as_deref(),
            Some("high")
        );
    }
    assert_eq!(
        crate::tool::permission_modes::effective_mode(review_id),
        Some(crate::protocol::PermissionMode::Plan)
    );

    // 7. Resuming an existing worker via `handle_run_subagent_with_swarm_context`
    //    targets that worker directly without reselecting its model even after
    //    the coordinator's session worker pin changes.
    coord_agent
        .lock()
        .await
        .set_agent_model_override("swarm", Some("arch-model-9".into()))
        .unwrap();
    let member_count_before_resume = state.members.read().await.len();
    let owned_ctx = crate::server::client_actions::OwnedSwarmControlContext {
        sessions: Arc::clone(&sessions),
        global_session_id: Arc::clone(&global_session_id),
        provider_template: Arc::clone(&provider_template),
        mcp_pool: Arc::clone(&mcp),
        swarm_members: Arc::clone(&state.members),
        swarms_by_id: Arc::clone(&state.swarms_by_id),
        swarm_coordinators: Arc::clone(&state.coordinators),
        swarm_plans: Arc::clone(&state.plans),
        channel_subscriptions: Arc::clone(&channel_subs),
        channel_subscriptions_by_session: Arc::clone(&channel_subs_by_session),
        event_history: Arc::clone(&event_history),
        event_counter: Arc::clone(&event_counter),
        swarm_event_tx: swarm_event_tx.clone(),
        soft_interrupt_queues: Arc::clone(&soft_interrupts),
        client_connections: Arc::clone(&client_connections),
        swarm_mutation_runtime: mutation_runtime.clone(),
    };
    while coord_rx.try_recv().is_ok() {}
    completed_models.lock().unwrap().clear();
    let (resume_tx, _resume_fallback_rx) = mpsc::unbounded_channel();
    crate::server::client_actions::handle_run_subagent_with_swarm_context(
        99,
        "continue the earlier inspection".into(),
        "manual-default".into(),
        Some("arch-model-9".into()),
        Some(manual_default.session_id.clone()),
        &coord_agent,
        &state.members,
        Some(owned_ctx),
        &resume_tx,
    );
    let mut saw_done = false;
    let mut saw_tool_ok = false;
    while let Ok(Some(ev)) =
        tokio::time::timeout(std::time::Duration::from_secs(5), coord_rx.recv()).await
    {
        let inner = match ev {
            ServerEvent::TurnEvent { event, .. } => *event,
            other => other,
        };
        match inner {
            ServerEvent::ToolDone { error, .. } => {
                assert!(error.is_none(), "resume tool error: {error:?}");
                saw_tool_ok = true;
            }
            ServerEvent::Done { id: 99 } => {
                saw_done = true;
                break;
            }
            ServerEvent::Error {
                id: 99, message, ..
            } => {
                panic!("resume run_subagent errored: {message}");
            }
            _ => {}
        }
    }
    assert!(
        saw_tool_ok,
        "resume run_subagent should emit successful ToolDone"
    );
    assert!(saw_done, "resume run_subagent should finish with Done");
    assert_eq!(
        state.members.read().await.len(),
        member_count_before_resume,
        "resume must not spawn a new worker"
    );
    assert_eq!(
        sessions
            .read()
            .await
            .get(&manual_default.session_id)
            .unwrap()
            .lock()
            .await
            .provider_model(),
        "admin-b",
        "resumed worker must keep its original route"
    );

    if let Some(previous) = previous {
        crate::env::set_var("RAYU_HOME", previous);
    } else {
        crate::env::remove_var("RAYU_HOME");
    }
    crate::config::Config::invalidate_cache();
}

#[tokio::test]
async fn server_ignores_agent_supplied_model_and_profile_while_preserving_user_profiles_and_restrictions()
 {
    let _lock = crate::storage::lock_test_env();
    let temp = tempfile::TempDir::new().unwrap();
    let workspace = temp.path().join("repo");
    let outside = temp.path().join("outside");
    std::fs::create_dir_all(&workspace).unwrap();
    std::fs::create_dir_all(&outside).unwrap();

    let previous = std::env::var_os("RAYU_HOME");
    crate::env::set_var("RAYU_HOME", temp.path());
    // Default config leaves `swarm_model_autoselect = true`; verify the server
    // STILL blocks coordinator-supplied raw models and profiles.
    std::fs::write(
        temp.path().join("config.toml"),
        "[[agents.profiles]]\nname = \"architect\"\nmodel = \"rayu:arch-model-9\"\neffort = \"high\"\n",
    )
    .unwrap();
    crate::config::Config::invalidate_cache();
    assert!(
        crate::config::Config::load().agents.swarm_model_autoselect,
        "test must exercise default config with swarm_model_autoselect = true"
    );

    let completed_models = Arc::new(std::sync::Mutex::new(Vec::new()));
    let provider_template: Arc<dyn Provider> = Arc::new(RecordingCompleteRayuProvider {
        model: std::sync::Mutex::new("main-a".to_string()),
        effort: std::sync::Mutex::new(None),
        admin_default: Some("admin-b".to_string()),
        completed_models: Arc::clone(&completed_models),
    });

    let registry = Registry::new(provider_template.clone()).await;
    let mut coord_session = crate::session::Session::create_with_id(
        "policy_enforce_coord".into(),
        Some(workspace.display().to_string()),
        None,
    );
    coord_session.model = Some("main-a".into());
    coord_session.provider_key = Some("rayu".into());
    coord_session.route_api_method = Some("rayu".into());
    coord_session.save_prepared().unwrap();
    let coord_agent = Arc::new(Mutex::new(Agent::new_with_session(
        provider_template.fork(),
        registry,
        coord_session,
        None,
    )));

    let sessions = Arc::new(crate::server::session_manager::SessionManager::from_agents(
        HashMap::new(),
    ));
    sessions
        .register_new("policy_enforce_coord".into(), Arc::clone(&coord_agent))
        .await
        .unwrap();

    let state = crate::server::SwarmState::new(
        HashMap::new(),
        HashMap::new(),
        HashMap::new(),
        HashMap::new(),
    );
    let (coord_member, _rx) = member("policy_enforce_coord", Some("swarm-policy"), "coordinator");
    state
        .members
        .write()
        .await
        .insert("policy_enforce_coord".into(), coord_member);
    state.swarms_by_id.write().await.insert(
        "swarm-policy".into(),
        HashSet::from(["policy_enforce_coord".into()]),
    );
    state
        .coordinators
        .write()
        .await
        .insert("swarm-policy".into(), "policy_enforce_coord".into());

    let global_session_id = Arc::new(RwLock::new("policy_enforce_coord".to_string()));
    let mcp = Arc::new(crate::mcp::SharedMcpPool::new(Default::default()));
    let event_history = Arc::new(RwLock::new(VecDeque::new()));
    let event_counter = Arc::new(AtomicU64::new(0));
    let swarm_event_tx = broadcast::channel(16).0;
    let soft_interrupts = Arc::new(RwLock::new(HashMap::new()));
    let client_connections = Arc::new(RwLock::new(HashMap::new()));

    // 1. Agent spawn attempting raw model, `profile:architect`, and bare profile + effort
    //    cannot replace the Rayu admin default `admin-b`.
    for (idx, (raw_model, raw_effort)) in [
        (Some("openai-api:gpt-5.5".to_string()), None),
        (Some("profile:architect".to_string()), None),
        (Some("architect".to_string()), Some("max".to_string())),
    ]
    .into_iter()
    .enumerate()
    {
        let worker_id = super::super::spawn_swarm_agent_with_policy(
            "policy_enforce_coord",
            "swarm-policy",
            None,
            false,
            None,
            None,
            Some(crate::config::SwarmSpawnMode::Headless),
            raw_model,
            raw_effort,
            Some(format!("agent-attempt-{idx}")),
            None,
            None,
            true,
            &sessions,
            &global_session_id,
            &provider_template,
            &state.members,
            &state.swarms_by_id,
            &state.coordinators,
            &state.plans,
            &event_history,
            &event_counter,
            &swarm_event_tx,
            &mcp,
            &soft_interrupts,
            &client_connections,
        )
        .await
        .unwrap();
        let child = sessions.read().await.get(&worker_id).cloned().unwrap();
        let guard = child.lock().await;
        assert_eq!(
            guard.provider_model(),
            "admin-b",
            "agent attempt {idx} must not beat effective worker model"
        );
        assert_ne!(
            guard.provider_handle().reasoning_effort().as_deref(),
            Some("high"),
            "agent-suggested profile effort must not be applied"
        );
        assert_ne!(
            guard.provider_handle().reasoning_effort().as_deref(),
            Some("max"),
            "agent-supplied effort must not be applied"
        );
    }

    // 2. `handle_comm_list_models` reports the effective worker model including Rayu default.
    let mut list_models_response = None;
    super::super::handle_comm_list_models(
        77,
        "policy_enforce_coord",
        &sessions,
        &provider_template,
        &client_connections,
        |ev| list_models_response = Some(ev),
    )
    .await;
    match list_models_response.expect("CommListModelsResponse") {
        ServerEvent::CommListModelsResponse {
            current_model,
            configured_swarm_model,
            ..
        } => {
            assert_eq!(current_model.as_deref(), Some("main-a"));
            assert_eq!(
                configured_swarm_model.as_deref(),
                Some("admin-b (Rayu default)")
            );
        }
        other => panic!("expected CommListModelsResponse, got {other:?}"),
    }

    // 3. Existing workspace confinement restriction on agent spawns remains enforced.
    let escape_err = super::super::spawn_swarm_agent_with_policy(
        "policy_enforce_coord",
        "swarm-policy",
        None,
        false,
        Some(outside.display().to_string()),
        None,
        Some(crate::config::SwarmSpawnMode::Headless),
        None,
        None,
        Some("escape-attempt".into()),
        None,
        None,
        true,
        &sessions,
        &global_session_id,
        &provider_template,
        &state.members,
        &state.swarms_by_id,
        &state.coordinators,
        &state.plans,
        &event_history,
        &event_counter,
        &swarm_event_tx,
        &mcp,
        &soft_interrupts,
        &client_connections,
    )
    .await
    .expect_err("workspace escape must still be rejected");
    assert!(
        escape_err
            .to_string()
            .contains("outside the coordinator workspace"),
        "unexpected escape error: {escape_err}"
    );

    // 4. User-selected profile in session override IS honored on agent spawns,
    //    and an agent-supplied raw model still cannot override the user's profile.
    coord_agent
        .lock()
        .await
        .set_agent_model_override("swarm", Some("profile:architect".into()))
        .unwrap();
    let user_profile_worker = super::super::spawn_swarm_agent_with_policy(
        "policy_enforce_coord",
        "swarm-policy",
        None,
        false,
        None,
        None,
        Some(crate::config::SwarmSpawnMode::Headless),
        Some("openai-api:gpt-5.5".into()),
        None,
        Some("user-profile-worker".into()),
        None,
        None,
        true,
        &sessions,
        &global_session_id,
        &provider_template,
        &state.members,
        &state.swarms_by_id,
        &state.coordinators,
        &state.plans,
        &event_history,
        &event_counter,
        &swarm_event_tx,
        &mcp,
        &soft_interrupts,
        &client_connections,
    )
    .await
    .unwrap();
    {
        let child = sessions
            .read()
            .await
            .get(&user_profile_worker)
            .cloned()
            .unwrap();
        let guard = child.lock().await;
        assert_eq!(guard.provider_model(), "arch-model-9");
        assert_eq!(
            guard.provider_handle().reasoning_effort().as_deref(),
            Some("high")
        );
    }

    if let Some(previous) = previous {
        crate::env::set_var("RAYU_HOME", previous);
    } else {
        crate::env::remove_var("RAYU_HOME");
    }
    crate::config::Config::invalidate_cache();
}

/// A worker takes the name of its latest task. A chat that a person started
/// or forked keeps its title, also when it gets a task from a swarm.
#[tokio::test]
async fn only_spawned_chats_are_named_after_their_task() {
    let _env = crate::storage::lock_test_env();
    let provider: Arc<dyn Provider> =
        Arc::new(RoutingProvider(std::sync::Mutex::new("model".into())));
    for (parent, is_debug, title) in [
        (Some("main"), true, "Write the docs"),
        (Some("main"), false, "Old title"),
        (None, true, "Old title"),
        (None, false, "Old title"),
    ] {
        let mut session = crate::session::Session::create_with_id(
            "session_owl_1".into(),
            parent.map(str::to_string),
            Some("Old title".into()),
        );
        session.set_debug(is_debug);
        let registry = crate::tool::Registry::new(Arc::clone(&provider)).await;
        let mut agent = Agent::new_with_session(Arc::clone(&provider), registry, session, None);
        agent.name_worker_chat("\n## Write the docs:\nAll of them.");
        assert_eq!(agent.session_display_title_or_name(), title);
        agent.name_worker_chat("  ");
        assert_eq!(agent.session_display_title_or_name(), title);
    }
}
