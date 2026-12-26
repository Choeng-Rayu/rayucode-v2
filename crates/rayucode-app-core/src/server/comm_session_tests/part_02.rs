use super::*;

#[test]
fn validate_agent_spawn_working_dir_confines_to_workspace_and_rejects_escapes() {
    let _guard = crate::storage::lock_test_env();
    let temp_home = tempfile::TempDir::new().expect("temp home");
    crate::env::set_var("RAYU_HOME", temp_home.path());

    let workspace = tempfile::TempDir::new().expect("workspace");
    let nested = workspace.path().join("packages").join("core");
    std::fs::create_dir_all(&nested).expect("nested dir");

    let outside = tempfile::TempDir::new().expect("outside dir");
    let coord_str = workspace.path().to_str().expect("utf8");

    let ok = super::super::validate_agent_spawn_working_dir(
        nested.to_str().expect("utf8"),
        Some(coord_str),
    )
    .expect("subdir inside coordinator workspace must be allowed");
    assert_eq!(
        std::path::PathBuf::from(ok),
        std::fs::canonicalize(&nested).expect("canonical nested")
    );

    let err_outside = super::super::validate_agent_spawn_working_dir(
        outside.path().to_str().expect("utf8"),
        Some(coord_str),
    )
    .expect_err("directory outside coordinator workspace and worktrees must be refused");
    assert!(
        err_outside
            .to_string()
            .contains("Refusing to spawn worker outside")
    );

    let err_no_coord = super::super::validate_agent_spawn_working_dir(
        outside.path().to_str().expect("utf8"),
        None,
    )
    .expect_err("validation must fail closed when coordinator working_dir is absent");
    assert!(
        err_no_coord
            .to_string()
            .contains("Refusing to spawn worker outside")
    );

    let err_ctrl = super::super::validate_agent_spawn_working_dir("/tmp\n/etc", Some(coord_str))
        .expect_err("control characters must be refused");
    assert!(err_ctrl.to_string().contains("control characters"));

    crate::env::remove_var("RAYU_HOME");
}

#[test]
fn subagent_model_decision_follows_full_five_step_precedence_and_sources() {
    use super::super::{
        LegacySubagentModelConflict, SubagentModelFallbackReason, SubagentModelResolutionInput,
        SubagentModelSource, resolve_subagent_model_decision,
    };
    use rayucode_provider_core::HostedDefaultSubagentModel;

    let rayu_coord = CoordinatorSpawnIdentity {
        model: Some("rayu-main-a".to_string()),
        provider_key: Some("rayu".to_string()),
        route_api_method: Some("rayu".to_string()),
        is_canary: false,
        client_product: rayucode_core::product::Product::Cli,
        is_rayu_hosted: true,
    };
    let profiles = vec![crate::config::AgentProfile {
        name: "fast-coder".into(),
        model: "openai-api:gpt-5.5".into(),
        description: "Fast code edits".into(),
        effort: Some("high".into()),
    }];

    // 1. Explicit human one-run profile beats session, global, and Rayu admin default,
    //    preserving profile identity and profile effort.
    let d1 = resolve_subagent_model_decision(&SubagentModelResolutionInput {
        explicit_human_model: Some("profile:fast-coder"),
        explicit_effort: None,
        session_effort_override: None,
        session_swarm_override: Some("rayu:session-d"),
        legacy_session_subagent_model: Some("rayu:legacy-x"),
        global_swarm_model: Some("rayu:global-c"),
        configured_swarm_effort: Some("medium"),
        profiles: &profiles,
        coordinator: &rayu_coord,
        rayu_admin_default: HostedDefaultSubagentModel::Configured("admin-b".into()),
    })
    .unwrap();
    assert_eq!(d1.source, SubagentModelSource::ExplicitHuman);
    assert_eq!(d1.model.as_deref(), Some("gpt-5.5"));
    assert_eq!(d1.provider_key.as_deref(), Some("openai-api-key"));
    assert_eq!(d1.route_api_method.as_deref(), Some("openai-api-key"));
    assert_eq!(d1.profile_name.as_deref(), Some("fast-coder"));
    assert_eq!(d1.effort.as_deref(), Some("high"));
    assert!(!d1.inherited_parent);
    assert_eq!(
        d1.legacy_conflict,
        Some(LegacySubagentModelConflict {
            canonical: "rayu:session-d".into(),
            legacy: "rayu:legacy-x".into(),
        })
    );

    // 2a. Canonical session override beats legacy session pin, global pin, and Rayu admin default.
    let d2a = resolve_subagent_model_decision(&SubagentModelResolutionInput {
        explicit_human_model: None,
        explicit_effort: None,
        session_effort_override: None,
        session_swarm_override: Some("rayu:session-d"),
        legacy_session_subagent_model: Some("rayu:legacy-x"),
        global_swarm_model: Some("rayu:global-c"),
        configured_swarm_effort: None,
        profiles: &profiles,
        coordinator: &rayu_coord,
        rayu_admin_default: HostedDefaultSubagentModel::Configured("admin-b".into()),
    })
    .unwrap();
    assert_eq!(d2a.source, SubagentModelSource::SessionOverride);
    assert_eq!(d2a.model.as_deref(), Some("session-d"));
    assert_eq!(d2a.route_api_method.as_deref(), Some("rayu"));
    assert!(d2a.legacy_conflict.is_some());

    // 2a (explicit inherit): session "inherit" inherits parent even when global pin & Rayu default exist.
    let d2_inherit = resolve_subagent_model_decision(&SubagentModelResolutionInput {
        explicit_human_model: None,
        explicit_effort: None,
        session_effort_override: None,
        session_swarm_override: Some("inherit"),
        legacy_session_subagent_model: None,
        global_swarm_model: Some("rayu:global-c"),
        configured_swarm_effort: None,
        profiles: &profiles,
        coordinator: &rayu_coord,
        rayu_admin_default: HostedDefaultSubagentModel::Configured("admin-b".into()),
    })
    .unwrap();
    assert_eq!(d2_inherit.source, SubagentModelSource::SessionOverride);
    assert_eq!(
        d2_inherit.fallback_reason,
        Some(SubagentModelFallbackReason::ExplicitInherit)
    );
    assert!(d2_inherit.inherited_parent);
    assert_eq!(d2_inherit.model.as_deref(), Some("rayu-main-a"));
    assert_eq!(d2_inherit.route_api_method.as_deref(), Some("rayu"));

    // 2b. Legacy session pin applies when canonical override is absent.
    let d2b = resolve_subagent_model_decision(&SubagentModelResolutionInput {
        explicit_human_model: None,
        explicit_effort: None,
        session_effort_override: None,
        session_swarm_override: None,
        legacy_session_subagent_model: Some("rayu:legacy-x"),
        global_swarm_model: Some("rayu:global-c"),
        configured_swarm_effort: None,
        profiles: &profiles,
        coordinator: &rayu_coord,
        rayu_admin_default: HostedDefaultSubagentModel::Configured("admin-b".into()),
    })
    .unwrap();
    assert_eq!(d2b.source, SubagentModelSource::LegacySessionPin);
    assert_eq!(d2b.model.as_deref(), Some("legacy-x"));
    assert_eq!(d2b.route_api_method.as_deref(), Some("rayu"));
    assert!(d2b.legacy_conflict.is_none());

    // 3. Global config pin beats Rayu admin default when session choices are absent.
    let d3 = resolve_subagent_model_decision(&SubagentModelResolutionInput {
        explicit_human_model: None,
        explicit_effort: None,
        session_effort_override: None,
        session_swarm_override: None,
        legacy_session_subagent_model: None,
        global_swarm_model: Some("rayu:global-c"),
        configured_swarm_effort: None,
        profiles: &profiles,
        coordinator: &rayu_coord,
        rayu_admin_default: HostedDefaultSubagentModel::Configured("admin-b".into()),
    })
    .unwrap();
    assert_eq!(d3.source, SubagentModelSource::GlobalConfig);
    assert_eq!(d3.model.as_deref(), Some("global-c"));
    assert_eq!(d3.route_api_method.as_deref(), Some("rayu"));

    // 4. Rayu admin default with same name as an external Anthropic model MUST resolve as a Rayu route.
    let d4 = resolve_subagent_model_decision(&SubagentModelResolutionInput {
        explicit_human_model: None,
        explicit_effort: None,
        session_effort_override: None,
        session_swarm_override: None,
        legacy_session_subagent_model: None,
        global_swarm_model: None,
        configured_swarm_effort: None,
        profiles: &profiles,
        coordinator: &rayu_coord,
        rayu_admin_default: HostedDefaultSubagentModel::Configured("claude-sonnet-4-6".into()),
    })
    .unwrap();
    assert_eq!(d4.source, SubagentModelSource::RayuAdminDefault);
    assert_eq!(d4.model.as_deref(), Some("claude-sonnet-4-6"));
    assert_eq!(d4.provider_key.as_deref(), Some("rayu"));
    assert_eq!(d4.route_api_method.as_deref(), Some("rayu"));
    assert_eq!(
        d4.switch_request().as_deref(),
        Some("rayu:claude-sonnet-4-6")
    );
    assert!(!d4.inherited_parent);
    assert!(d4.fallback_reason.is_none());

    // 5a. Rayu catalog cold falls back to inheriting parent with RayuCatalogCold reason.
    let d5_cold = resolve_subagent_model_decision(&SubagentModelResolutionInput {
        explicit_human_model: None,
        explicit_effort: None,
        session_effort_override: None,
        session_swarm_override: None,
        legacy_session_subagent_model: None,
        global_swarm_model: None,
        configured_swarm_effort: None,
        profiles: &profiles,
        coordinator: &rayu_coord,
        rayu_admin_default: HostedDefaultSubagentModel::CatalogCold,
    })
    .unwrap();
    assert_eq!(d5_cold.source, SubagentModelSource::InheritParent);
    assert_eq!(
        d5_cold.fallback_reason,
        Some(SubagentModelFallbackReason::RayuCatalogCold)
    );
    assert!(d5_cold.inherited_parent);
    assert_eq!(d5_cold.model.as_deref(), Some("rayu-main-a"));

    // 5b. Rayu admin default unset falls back to inheriting parent with RayuDefaultUnavailable.
    let d5_unset = resolve_subagent_model_decision(&SubagentModelResolutionInput {
        explicit_human_model: None,
        explicit_effort: None,
        session_effort_override: None,
        session_swarm_override: None,
        legacy_session_subagent_model: None,
        global_swarm_model: None,
        configured_swarm_effort: None,
        profiles: &profiles,
        coordinator: &rayu_coord,
        rayu_admin_default: HostedDefaultSubagentModel::Unset,
    })
    .unwrap();
    assert_eq!(d5_unset.source, SubagentModelSource::InheritParent);
    assert_eq!(
        d5_unset.fallback_reason,
        Some(SubagentModelFallbackReason::RayuDefaultUnavailable)
    );
    assert_eq!(d5_unset.model.as_deref(), Some("rayu-main-a"));

    // 5c. Non-Rayu coordinator retains its own provider and ignores RayuAdminDefault.
    let ext_coord = coordinator_identity(
        Some("claude-opus-4-6"),
        Some("claude-api"),
        Some("claude-api"),
    );
    assert!(!ext_coord.is_rayu_hosted);
    let d5_ext = resolve_subagent_model_decision(&SubagentModelResolutionInput {
        explicit_human_model: None,
        explicit_effort: None,
        session_effort_override: None,
        session_swarm_override: None,
        legacy_session_subagent_model: None,
        global_swarm_model: None,
        configured_swarm_effort: None,
        profiles: &profiles,
        coordinator: &ext_coord,
        rayu_admin_default: HostedDefaultSubagentModel::Configured("admin-b".into()),
    })
    .unwrap();
    assert_eq!(d5_ext.source, SubagentModelSource::InheritParent);
    assert_eq!(
        d5_ext.fallback_reason,
        Some(SubagentModelFallbackReason::ExternalProviderCoordinator)
    );
    assert_eq!(d5_ext.model.as_deref(), Some("claude-opus-4-6"));
    assert_eq!(d5_ext.provider_key.as_deref(), Some("claude-api"));
    assert_eq!(d5_ext.route_api_method.as_deref(), Some("claude-api"));

    // Missing profile errors cleanly without silently falling back.
    let missing_err = resolve_subagent_model_decision(&SubagentModelResolutionInput {
        explicit_human_model: None,
        explicit_effort: None,
        session_effort_override: None,
        session_swarm_override: Some("profile:does-not-exist"),
        legacy_session_subagent_model: None,
        global_swarm_model: None,
        configured_swarm_effort: None,
        profiles: &profiles,
        coordinator: &rayu_coord,
        rayu_admin_default: HostedDefaultSubagentModel::Configured("admin-b".into()),
    })
    .expect_err("missing profile must return an actionable error");
    assert!(
        missing_err.to_string().contains("fast-coder"),
        "expected available profiles in error: {missing_err}"
    );
}

struct MultiProductRayuMockProvider {
    model: std::sync::Mutex<String>,
    product: std::sync::Mutex<rayucode_core::product::Product>,
    last_set_model: Arc<std::sync::Mutex<Option<String>>>,
    defaults_by_product: HashMap<rayucode_core::product::Product, String>,
}

#[async_trait]
impl Provider for MultiProductRayuMockProvider {
    async fn complete(
        &self,
        _: &[Message],
        _: &[ToolDefinition],
        _: &str,
        _: Option<&str>,
    ) -> Result<EventStream> {
        anyhow::bail!("mock provider must not be called")
    }
    fn name(&self) -> &str {
        "rayu"
    }
    fn display_name(&self) -> String {
        crate::rayu::RAYU_PROVIDER_DISPLAY_NAME.to_string()
    }
    fn model(&self) -> String {
        self.model.lock().unwrap().clone()
    }
    fn set_model(&self, model: &str) -> Result<()> {
        *self.last_set_model.lock().unwrap() = Some(model.to_string());
        let bare = model.strip_prefix("rayu:").unwrap_or(model).to_string();
        *self.model.lock().unwrap() = bare;
        Ok(())
    }
    fn set_client_product(&self, product: rayucode_core::product::Product) {
        *self.product.lock().unwrap() = product;
    }
    fn client_product(&self) -> rayucode_core::product::Product {
        *self.product.lock().unwrap()
    }
    fn hosted_default_subagent_model(&self) -> rayucode_provider_core::HostedDefaultSubagentModel {
        self.hosted_default_subagent_model_for(self.client_product())
    }
    fn hosted_default_subagent_model_for(
        &self,
        product: rayucode_core::product::Product,
    ) -> rayucode_provider_core::HostedDefaultSubagentModel {
        match self.defaults_by_product.get(&product) {
            Some(code) => {
                rayucode_provider_core::HostedDefaultSubagentModel::Configured(code.clone())
            }
            None => rayucode_provider_core::HostedDefaultSubagentModel::Unset,
        }
    }
    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(Self {
            model: std::sync::Mutex::new(self.model()),
            product: std::sync::Mutex::new(self.client_product()),
            last_set_model: Arc::clone(&self.last_set_model),
            defaults_by_product: self.defaults_by_product.clone(),
        })
    }
}

#[tokio::test]
async fn busy_rayu_coordinator_spawn_uses_initiating_products_catalog_without_blocking() {
    use rayucode_core::product::Product;

    let _lock = crate::storage::lock_test_env();
    let temp = tempfile::TempDir::new().unwrap();
    let previous = std::env::var_os("RAYU_HOME");
    crate::env::set_var("RAYU_HOME", temp.path());
    crate::config::Config::invalidate_cache();

    let last_set_model = Arc::new(std::sync::Mutex::new(None));
    let provider_template: Arc<dyn Provider> = Arc::new(MultiProductRayuMockProvider {
        model: std::sync::Mutex::new("rayu-main-a".to_string()),
        product: std::sync::Mutex::new(Product::Cli),
        last_set_model: Arc::clone(&last_set_model),
        defaults_by_product: HashMap::from([
            (Product::Cli, "cli-worker-model".to_string()),
            (Product::Desktop, "claude-sonnet-4-6".to_string()),
        ]),
    });

    let registry = Registry::new(provider_template.clone()).await;
    let mut session = crate::session::Session::create_with_id("rayu_busy".into(), None, None);
    session.model = Some("rayu-main-a".into());
    session.provider_key = Some("rayu".into());
    session.route_api_method = Some("rayu".into());
    session.save_prepared().unwrap();

    let desktop_provider = provider_template.fork();
    desktop_provider.set_client_product(Product::Desktop);
    let agent = Arc::new(Mutex::new(Agent::new_with_session(
        desktop_provider,
        registry,
        session,
        None,
    )));
    let sessions = Arc::new(crate::server::session_manager::SessionManager::from_agents(
        HashMap::new(),
    ));
    sessions
        .register_new("rayu_busy".into(), Arc::clone(&agent))
        .await
        .unwrap();
    // Hold coordinator mutex after registration to simulate mid-turn spawn!
    let held = agent.lock().await;

    let (disconnect_tx, _disconnect_rx) = mpsc::unbounded_channel();
    let client_connections = Arc::new(RwLock::new(HashMap::from([(
        "client-desktop".to_string(),
        super::super::ClientConnectionInfo {
            client_id: "client-desktop".to_string(),
            session_id: "rayu_busy".to_string(),
            client_instance_id: None,
            debug_client_id: None,
            connected_at: Instant::now(),
            last_seen: Instant::now(),
            is_processing: true,
            current_tool_name: None,
            terminal_env: Vec::new(),
            product: Product::Desktop,
            is_transient_observer: false,
            disconnect_tx,
        },
    )])));

    let state = crate::server::SwarmState::new(
        HashMap::new(),
        HashMap::new(),
        HashMap::new(),
        HashMap::new(),
    );
    let (coord, _rx) = member("rayu_busy", Some("swarm-rayu-busy"), "coordinator");
    state
        .members
        .write()
        .await
        .insert("rayu_busy".into(), coord);
    state.swarms_by_id.write().await.insert(
        "swarm-rayu-busy".into(),
        HashSet::from(["rayu_busy".into()]),
    );
    state
        .coordinators
        .write()
        .await
        .insert("swarm-rayu-busy".into(), "rayu_busy".into());
    let mcp = Arc::new(crate::mcp::SharedMcpPool::new(Default::default()));

    let child_id = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        super::super::spawn_swarm_agent_with_policy(
            "rayu_busy",
            "swarm-rayu-busy",
            None,
            false,
            None,
            None,
            Some(crate::config::SwarmSpawnMode::Headless),
            None,
            None,
            Some("worker".into()),
            None,
            None,
            true,
            &sessions,
            &Arc::new(RwLock::new("rayu_busy".into())),
            &provider_template,
            &state.members,
            &state.swarms_by_id,
            &state.coordinators,
            &state.plans,
            &Arc::new(RwLock::new(VecDeque::new())),
            &Arc::new(AtomicU64::new(0)),
            &broadcast::channel(16).0,
            &mcp,
            &Arc::new(RwLock::new(HashMap::new())),
            &client_connections,
        ),
    )
    .await
    .expect("spawn must not block on busy coordinator lock")
    .unwrap();

    // Must have resolved Desktop's admin default ("claude-sonnet-4-6") explicitly as a Rayu route
    // rather than CLI's default or external Anthropic.
    assert_eq!(
        last_set_model.lock().unwrap().as_deref(),
        Some("rayu:claude-sonnet-4-6")
    );
    let child = sessions.read().await.get(&child_id).cloned().unwrap();
    let child_guard = child.lock().await;
    assert_eq!(child_guard.provider_model(), "claude-sonnet-4-6");
    assert_eq!(
        child_guard.provider_handle().client_product(),
        Product::Desktop
    );
    assert_eq!(child_guard.session_provider_key().as_deref(), Some("rayu"));
    drop(child_guard);
    drop(held);

    if let Some(previous) = previous {
        crate::env::set_var("RAYU_HOME", previous);
    } else {
        crate::env::remove_var("RAYU_HOME");
    }
    crate::config::Config::invalidate_cache();
}

pub(super) struct RecordingCompleteRayuProvider {
    pub(super) model: std::sync::Mutex<String>,
    pub(super) effort: std::sync::Mutex<Option<String>>,
    pub(super) admin_default: Option<String>,
    pub(super) completed_models: Arc<std::sync::Mutex<Vec<String>>>,
}

#[async_trait]
impl Provider for RecordingCompleteRayuProvider {
    async fn complete(
        &self,
        _: &[Message],
        _: &[ToolDefinition],
        _: &str,
        _: Option<&str>,
    ) -> Result<EventStream> {
        let model = self.model();
        self.completed_models.lock().unwrap().push(model);
        let stream = futures::stream::iter(vec![
            Ok(crate::message::StreamEvent::TextDelta("done".to_string())),
            Ok(crate::message::StreamEvent::MessageEnd {
                stop_reason: Some("end_turn".to_string()),
            }),
        ]);
        Ok(Box::pin(stream))
    }
    fn name(&self) -> &str {
        "rayu"
    }
    fn display_name(&self) -> String {
        crate::rayu::RAYU_PROVIDER_DISPLAY_NAME.to_string()
    }
    fn model(&self) -> String {
        self.model.lock().unwrap().clone()
    }
    fn set_model(&self, model: &str) -> Result<()> {
        let bare = model.strip_prefix("rayu:").unwrap_or(model).to_string();
        *self.model.lock().unwrap() = bare;
        Ok(())
    }
    fn reasoning_effort(&self) -> Option<String> {
        self.effort.lock().unwrap().clone()
    }
    fn set_reasoning_effort(&self, effort: &str) -> Result<()> {
        *self.effort.lock().unwrap() = Some(effort.to_string());
        Ok(())
    }
    fn hosted_default_subagent_model(&self) -> rayucode_provider_core::HostedDefaultSubagentModel {
        match &self.admin_default {
            Some(code) => {
                rayucode_provider_core::HostedDefaultSubagentModel::Configured(code.clone())
            }
            None => rayucode_provider_core::HostedDefaultSubagentModel::Unset,
        }
    }
    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(Self {
            model: std::sync::Mutex::new(self.model()),
            effort: std::sync::Mutex::new(self.reasoning_effort()),
            admin_default: self.admin_default.clone(),
            completed_models: Arc::clone(&self.completed_models),
        })
    }
}
