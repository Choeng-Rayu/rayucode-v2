#![cfg_attr(test, allow(clippy::await_holding_lock))]

use super::{
    CoordinatorSpawnIdentity, ensure_spawn_coordinator_swarm, prepare_visible_spawn_session,
    register_visible_spawned_member, resolve_coordinator_spawn_identity, resolve_spawn_working_dir,
    resolve_stop_target_session, resolve_swarm_spawn_selection, spawn_admission_lock,
    swarm_stop_allowed_by_owner,
};
use crate::agent::Agent;
use crate::message::{Message, ToolDefinition};
use crate::protocol::{NotificationType, ServerEvent};
use crate::provider::{EventStream, Provider};
use crate::server::{SwarmEventType, SwarmMember, VersionedPlan};
use crate::tool::Registry;
use anyhow::Result;
use async_trait::async_trait;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::time::Instant;
use tokio::sync::{Mutex, RwLock, broadcast, mpsc};

struct MockProvider;

struct RoutingProvider(std::sync::Mutex<String>);

#[async_trait]
impl Provider for RoutingProvider {
    async fn complete(
        &self,
        _: &[Message],
        _: &[ToolDefinition],
        _: &str,
        _: Option<&str>,
    ) -> Result<EventStream> {
        anyhow::bail!("routing regression must not make model calls")
    }
    fn name(&self) -> &str {
        "mock"
    }
    fn model(&self) -> String {
        self.0.lock().unwrap().clone()
    }
    fn set_model(&self, model: &str) -> Result<()> {
        *self.0.lock().unwrap() = model
            .rsplit_once(':')
            .map(|(_, model)| model)
            .unwrap_or(model)
            .to_string();
        Ok(())
    }
    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(Self(std::sync::Mutex::new(self.model())))
    }
}

#[async_trait]
impl Provider for MockProvider {
    async fn complete(
        &self,
        _messages: &[Message],
        _tools: &[ToolDefinition],
        _system: &str,
        _resume_session_id: Option<&str>,
    ) -> Result<EventStream> {
        Err(anyhow::anyhow!("mock provider should not be called"))
    }

    fn name(&self) -> &str {
        "mock"
    }

    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(MockProvider)
    }
}

fn member(
    session_id: &str,
    swarm_id: Option<&str>,
    role: &str,
) -> (SwarmMember, mpsc::UnboundedReceiver<ServerEvent>) {
    let (event_tx, event_rx) = mpsc::unbounded_channel();
    (
        SwarmMember {
            session_id: session_id.to_string(),
            event_tx,
            event_txs: HashMap::new(),
            working_dir: None,
            swarm_id: swarm_id.map(|id| id.to_string()),
            swarm_enabled: true,
            status: "ready".to_string(),
            detail: None,
            friendly_name: Some(session_id.to_string()),
            report_back_to_session_id: None,
            latest_completion_report: None,
            role: role.to_string(),
            joined_at: Instant::now(),
            last_status_change: Instant::now(),
            is_headless: false,
            output_tail: None,
            todo_progress: None,
            todo_items: Vec::new(),
            runtime: crate::protocol::SwarmMemberRuntime::default(),
            task_label: None,
        },
        event_rx,
    )
}

async fn test_agent_with_working_dir(session_id: &str, working_dir: &str) -> Arc<Mutex<Agent>> {
    let provider: Arc<dyn Provider> = Arc::new(MockProvider);
    let registry = Registry::new(provider.clone()).await;
    let mut session = crate::session::Session::create_with_id(session_id.to_string(), None, None);
    session.model = Some("mock".to_string());
    session.working_dir = Some(working_dir.to_string());
    let mut agent = Agent::new_with_session(provider, registry, session, None);
    agent.set_working_dir(working_dir);
    Arc::new(Mutex::new(agent))
}

#[tokio::test]
async fn resolve_spawn_working_dir_prefers_explicit_then_spawner_agent_dir() {
    let sessions = Arc::new(crate::server::session_manager::SessionManager::from_agents(
        HashMap::new(),
    ));
    sessions
        .register_new(
            "req".to_string(),
            test_agent_with_working_dir("req", "/tmp/spawner-agent").await,
        )
        .await
        .unwrap();
    let swarm_members = Arc::new(RwLock::new(HashMap::new()));

    assert_eq!(
        resolve_spawn_working_dir(
            Some("/tmp/explicit".to_string()),
            "req",
            &sessions,
            &swarm_members,
        )
        .await
        .as_deref(),
        Some("/tmp/explicit")
    );
    assert_eq!(
        resolve_spawn_working_dir(None, "req", &sessions, &swarm_members)
            .await
            .as_deref(),
        Some("/tmp/spawner-agent")
    );
}

#[tokio::test]
async fn resolve_spawn_working_dir_falls_back_to_member_dir() {
    let sessions = Arc::new(crate::server::session_manager::SessionManager::from_agents(
        HashMap::new(),
    ));
    let swarm_members = Arc::new(RwLock::new(HashMap::new()));
    let (mut req_member, _rx) = member("req", Some("swarm-1"), "coordinator");
    req_member.working_dir = Some(std::path::PathBuf::from("/tmp/member-dir"));
    swarm_members
        .write()
        .await
        .insert("req".to_string(), req_member);

    assert_eq!(
        resolve_spawn_working_dir(None, "req", &sessions, &swarm_members)
            .await
            .as_deref(),
        Some("/tmp/member-dir")
    );
}

#[test]
fn stop_permission_defaults_to_sessions_spawned_by_requesting_coordinator() {
    let (mut owned, _owned_rx) = member("worker-owned", Some("swarm-1"), "agent");
    owned.report_back_to_session_id = Some("coord".to_string());
    let (mut user_created, _user_rx) = member("worker-user", Some("swarm-1"), "agent");
    user_created.report_back_to_session_id = None;
    let (mut other_owned, _other_rx) = member("worker-other", Some("swarm-1"), "agent");
    other_owned.report_back_to_session_id = Some("other-coord".to_string());

    assert!(swarm_stop_allowed_by_owner("coord", &owned, false, true));
    assert!(!swarm_stop_allowed_by_owner(
        "coord",
        &user_created,
        false,
        true
    ));
    assert!(!swarm_stop_allowed_by_owner(
        "coord",
        &other_owned,
        false,
        true
    ));
    assert!(swarm_stop_allowed_by_owner(
        "coord",
        &user_created,
        true,
        true
    ));
    // Non-root workers cannot bypass ownership checks with force=true (SEC-01).
    assert!(!swarm_stop_allowed_by_owner(
        "worker-a",
        &user_created,
        true,
        false
    ));
    assert!(!swarm_stop_allowed_by_owner(
        "worker-a",
        &other_owned,
        true,
        false
    ));
}

#[tokio::test]
async fn stop_target_resolves_unique_friendly_name_and_suffix() {
    let swarm_members = Arc::new(RwLock::new(HashMap::new()));
    let (mut worker, _worker_rx) = member("session_jellyfish_1234_abcd", Some("swarm-1"), "agent");
    worker.friendly_name = Some("jellyfish".to_string());
    swarm_members
        .write()
        .await
        .insert(worker.session_id.clone(), worker);

    assert_eq!(
        resolve_stop_target_session("swarm-1", "jellyfish", &swarm_members)
            .await
            .as_deref(),
        Ok("session_jellyfish_1234_abcd")
    );
    assert_eq!(
        resolve_stop_target_session("swarm-1", "abcd", &swarm_members)
            .await
            .as_deref(),
        Ok("session_jellyfish_1234_abcd")
    );
}

#[tokio::test]
async fn stop_target_rejects_ambiguous_friendly_name() {
    let swarm_members = Arc::new(RwLock::new(HashMap::new()));
    let (mut first, _first_rx) = member("session_bear_1", Some("swarm-1"), "agent");
    first.friendly_name = Some("bear".to_string());
    let (mut second, _second_rx) = member("session_bear_2", Some("swarm-1"), "agent");
    second.friendly_name = Some("bear".to_string());
    let mut members = swarm_members.write().await;
    members.insert(first.session_id.clone(), first);
    members.insert(second.session_id.clone(), second);
    drop(members);

    let err = resolve_stop_target_session("swarm-1", "bear", &swarm_members)
        .await
        .expect_err("ambiguous friendly names should be rejected");
    assert!(err.contains("Ambiguous swarm session 'bear'"));
}

#[tokio::test]
async fn register_visible_spawned_member_marks_startup_as_running() {
    let swarm_members = Arc::new(RwLock::new(HashMap::new()));
    let swarms_by_id = Arc::new(RwLock::new(HashMap::new()));
    let event_history = Arc::new(RwLock::new(VecDeque::new()));
    let event_counter = Arc::new(AtomicU64::new(0));
    let (swarm_event_tx, _swarm_event_rx) = broadcast::channel(8);

    register_visible_spawned_member(
        "child-1",
        "swarm-1",
        Some("/tmp/worktree"),
        true,
        Some("owner"),
        &swarm_members,
        &swarms_by_id,
        &event_history,
        &event_counter,
        &swarm_event_tx,
    )
    .await;

    let members = swarm_members.read().await;
    let member = members.get("child-1").expect("spawned member should exist");
    assert_eq!(member.status, "running");
    assert_eq!(member.detail.as_deref(), Some("startup queued"));
    assert_eq!(member.swarm_id.as_deref(), Some("swarm-1"));
    assert_eq!(
        member.working_dir.as_deref(),
        Some(std::path::Path::new("/tmp/worktree"))
    );
    drop(members);

    assert!(
        swarms_by_id
            .read()
            .await
            .get("swarm-1")
            .is_some_and(|members| members.contains("child-1"))
    );

    let history = event_history.read().await;
    assert!(history.iter().any(|event| {
            event.session_id == "child-1"
                && matches!(event.event, SwarmEventType::MemberChange { ref action } if action == "joined")
        }));
}

#[test]
fn prepare_visible_spawn_session_persists_startup_before_launch() {
    let _guard = crate::storage::lock_test_env();
    let temp_home = tempfile::TempDir::new().expect("temp home");
    crate::env::set_var("RAYU_HOME", temp_home.path());

    let worktree = tempfile::TempDir::new().expect("temp worktree");
    let startup = "Please start by auditing prompt delivery.";

    let (session_id, launched) = prepare_visible_spawn_session(
        Some(worktree.path().to_str().expect("utf8 worktree path")),
        None,
        None,
        None,
        None,
        false,
        Some(startup),
        |session_id, _cwd: &std::path::Path, _selfdev, provider_key| {
            assert_eq!(provider_key, None);
            let path = crate::storage::rayu_dir()
                .expect("rayu dir")
                .join(format!("client-input-{}", session_id));
            let data = std::fs::read_to_string(&path).expect("startup file should exist");
            assert!(
                data.contains(startup),
                "startup payload should be written before launch"
            );
            assert!(
                data.contains(r#""submit_on_restore":true"#),
                "startup payload should auto-submit on restore"
            );
            Ok(true)
        },
    )
    .expect("visible spawn preparation should succeed");

    assert!(launched);
    let path = crate::storage::rayu_dir()
        .expect("rayu dir")
        .join(format!("client-input-{}", session_id));
    assert!(
        path.exists(),
        "startup file should remain for launched visible session"
    );

    crate::env::remove_var("RAYU_HOME");
}

#[test]
fn prepare_visible_spawn_session_cleans_startup_when_launch_not_started() {
    let _guard = crate::storage::lock_test_env();
    let temp_home = tempfile::TempDir::new().expect("temp home");
    crate::env::set_var("RAYU_HOME", temp_home.path());

    let worktree = tempfile::TempDir::new().expect("temp worktree");

    let (session_id, launched) = prepare_visible_spawn_session(
        Some(worktree.path().to_str().expect("utf8 worktree path")),
        None,
        None,
        None,
        None,
        false,
        Some("Do the thing."),
        |session_id, _cwd: &std::path::Path, _selfdev, _provider_key| {
            crate::session_env::set_session_env(
                session_id,
                HashMap::from([("SPAWN_SECRET".into(), "test-only".into())]),
            )
            .unwrap();
            Ok(false)
        },
    )
    .expect("visible spawn preparation should succeed even when launch is skipped");

    assert!(!launched);
    assert!(crate::session_env::session_env(&session_id).is_empty());
    let path = crate::storage::rayu_dir()
        .expect("rayu dir")
        .join(format!("client-input-{}", session_id));
    assert!(
        !path.exists(),
        "startup file should be removed when visible launch does not start"
    );
    assert!(
        !crate::session::session_exists(&session_id),
        "prepared session should be cleaned up when visible launch does not start"
    );

    crate::env::remove_var("RAYU_HOME");
}

#[test]
fn prepare_visible_spawn_session_cleans_session_when_launch_errors() {
    let _guard = crate::storage::lock_test_env();
    let temp_home = tempfile::TempDir::new().expect("temp home");
    crate::env::set_var("RAYU_HOME", temp_home.path());

    let worktree = tempfile::TempDir::new().expect("temp worktree");

    let error = prepare_visible_spawn_session(
        Some(worktree.path().to_str().expect("utf8 worktree path")),
        None,
        None,
        None,
        None,
        false,
        Some("Do the thing."),
        |_session_id, _cwd: &std::path::Path, _selfdev, _provider_key| {
            Err(anyhow::anyhow!("launch failed"))
        },
    )
    .expect_err("visible spawn preparation should surface launch error");

    assert!(error.to_string().contains("launch failed"));
    let sessions_dir = crate::storage::rayu_dir()
        .expect("rayu dir")
        .join("sessions");
    let remaining_sessions = std::fs::read_dir(&sessions_dir)
        .map(|entries| entries.count())
        .unwrap_or(0);
    assert_eq!(
        remaining_sessions, 0,
        "failed visible launch should not leave orphan prepared sessions"
    );

    crate::env::remove_var("RAYU_HOME");
}

#[test]
fn prepare_visible_spawn_session_persists_and_launches_provider_key_for_openrouter_model() {
    let _guard = crate::storage::lock_test_env();
    let temp_home = tempfile::TempDir::new().expect("temp home");
    crate::env::set_var("RAYU_HOME", temp_home.path());

    let worktree = tempfile::TempDir::new().expect("temp worktree");
    let (session_id, launched) = prepare_visible_spawn_session(
        Some(worktree.path().to_str().expect("utf8 worktree path")),
        Some("openai/gpt-5.4@OpenAI"),
        None,
        None,
        None,
        false,
        None,
        |_session_id, _cwd: &std::path::Path, _selfdev, provider_key| {
            assert_eq!(provider_key, Some("openrouter"));
            Ok(true)
        },
    )
    .expect("visible spawn preparation should succeed");

    assert!(launched);
    let session = crate::session::Session::load(&session_id).expect("prepared session should save");
    assert_eq!(session.model.as_deref(), Some("openai/gpt-5.4@OpenAI"));
    assert_eq!(session.provider_key.as_deref(), Some("openrouter"));

    crate::env::remove_var("RAYU_HOME");
}

#[test]
fn prepare_visible_spawn_session_persists_requested_effort() {
    let _guard = crate::storage::lock_test_env();
    let temp_home = tempfile::TempDir::new().expect("temp home");
    crate::env::set_var("RAYU_HOME", temp_home.path());

    let worktree = tempfile::TempDir::new().expect("temp worktree");
    let (session_id, launched) = prepare_visible_spawn_session(
        Some(worktree.path().to_str().expect("utf8 worktree path")),
        Some("gpt-5.5"),
        None,
        None,
        Some("low"),
        false,
        None,
        |_session_id, _cwd: &std::path::Path, _selfdev, _provider_key| Ok(true),
    )
    .expect("visible spawn preparation should succeed");

    assert!(launched);
    let session = crate::session::Session::load(&session_id).expect("prepared session should save");
    assert_eq!(session.model.as_deref(), Some("gpt-5.5"));
    assert_eq!(
        session.reasoning_effort.as_deref(),
        Some("low"),
        "requested effort should persist so the headed client restores it"
    );

    crate::env::remove_var("RAYU_HOME");
}

#[test]
fn prepare_visible_spawn_session_prefers_parent_provider_key_over_model_guess() {
    let _guard = crate::storage::lock_test_env();
    let temp_home = tempfile::TempDir::new().expect("temp home");
    crate::env::set_var("RAYU_HOME", temp_home.path());

    let worktree = tempfile::TempDir::new().expect("temp worktree");
    let (session_id, launched) = prepare_visible_spawn_session(
        Some(worktree.path().to_str().expect("utf8 worktree path")),
        Some("gpt-5.4"),
        Some("ollama"),
        None,
        None,
        false,
        None,
        |_session_id, _cwd: &std::path::Path, _selfdev, provider_key| {
            assert_eq!(provider_key, Some("ollama"));
            Ok(true)
        },
    )
    .expect("visible spawn preparation should succeed");

    assert!(launched);
    let session = crate::session::Session::load(&session_id).expect("prepared session should save");
    assert_eq!(session.model.as_deref(), Some("gpt-5.4"));
    assert_eq!(session.provider_key.as_deref(), Some("ollama"));

    crate::env::remove_var("RAYU_HOME");
}

fn coordinator_identity(
    model: Option<&str>,
    provider_key: Option<&str>,
    route_api_method: Option<&str>,
) -> CoordinatorSpawnIdentity {
    let is_rayu_hosted = super::is_rayu_hosted_route(model, provider_key, route_api_method, false);
    CoordinatorSpawnIdentity {
        model: model.map(str::to_string),
        provider_key: provider_key.map(str::to_string),
        route_api_method: route_api_method.map(str::to_string),
        is_canary: false,
        client_product: rayucode_core::product::Product::Cli,
        is_rayu_hosted,
    }
}

#[test]
fn requested_profile_maps_to_model_and_effort_and_unknown_profile_errors() {
    use super::resolve_requested_profile;
    let profiles = vec![crate::config::AgentProfile {
        name: "research".into(),
        model: "openrouter:future/model-zz-9000".into(),
        description: "Web research".into(),
        effort: Some("high".into()),
    }];
    let (model, effort, name) =
        resolve_requested_profile(Some("profile:research".into()), &profiles).unwrap();
    assert_eq!(model.as_deref(), Some("openrouter:future/model-zz-9000"));
    assert_eq!(effort.as_deref(), Some("high"));
    assert_eq!(name.as_deref(), Some("research"));
    // Bare profile names also resolve (planner `subagent_type`, role targets).
    let (model, _, _) = resolve_requested_profile(Some("Research".into()), &profiles).unwrap();
    assert_eq!(model.as_deref(), Some("openrouter:future/model-zz-9000"));
    // Raw models pass through unchanged for the normal policy check.
    let (model, effort, name) =
        resolve_requested_profile(Some("openai:gpt-5.5".into()), &profiles).unwrap();
    assert_eq!(model.as_deref(), Some("openai:gpt-5.5"));
    assert!(effort.is_none() && name.is_none());
    let error = resolve_requested_profile(Some("profile:nope".into()), &profiles).unwrap_err();
    assert!(error.to_string().contains("Available profiles: research"));
}

#[test]
fn profile_model_drives_spawn_selection_instead_of_coordinator() {
    use super::resolve_requested_profile;
    let profiles = vec![crate::config::AgentProfile {
        name: "coder".into(),
        model: "openai-api:gpt-future-77".into(),
        ..Default::default()
    }];
    let (model, _, _) = resolve_requested_profile(Some("profile:coder".into()), &profiles).unwrap();
    let selection = resolve_swarm_spawn_selection(
        model,
        None,
        &coordinator_identity(
            Some("claude-opus-4-8"),
            Some("claude"),
            Some("claude-oauth"),
        ),
    );
    assert_eq!(selection.model.as_deref(), Some("gpt-future-77"));
    assert_ne!(selection.route_api_method.as_deref(), Some("claude-oauth"));
}

#[test]
fn resolve_swarm_spawn_model_prefers_configured_model_over_coordinator_model() {
    let selection = resolve_swarm_spawn_selection(
        None,
        Some("openai/gpt-5.4@OpenAI".to_string()),
        &coordinator_identity(
            Some("nvidia/llama-3.3-nemotron-super-49b-v1"),
            Some("nvidia"),
            Some("openai-compatible:nvidia-nim"),
        ),
    );

    assert_eq!(selection.model.as_deref(), Some("openai/gpt-5.4@OpenAI"));
    assert_eq!(selection.provider_key.as_deref(), Some("openrouter"));
    // A different configured model must not inherit the coordinator's route.
    assert_eq!(selection.route_api_method, None);
}

#[test]
fn resolve_swarm_spawn_model_inherits_coordinator_when_unconfigured() {
    let selection = resolve_swarm_spawn_selection(
        None,
        None,
        &coordinator_identity(
            Some("nvidia/llama-3.3-nemotron-super-49b-v1"),
            Some("nvidia"),
            Some("openai-compatible:nvidia-nim"),
        ),
    );

    assert_eq!(
        selection.model.as_deref(),
        Some("nvidia/llama-3.3-nemotron-super-49b-v1")
    );
    assert_eq!(selection.provider_key.as_deref(), Some("nvidia"));
    assert_eq!(
        selection.route_api_method.as_deref(),
        Some("openai-compatible:nvidia-nim")
    );
}

#[test]
fn resolve_swarm_spawn_model_inherits_coordinator_auth_route_for_oauth_vs_api() {
    // Regression: a coordinator on the Claude API route must spawn agents on
    // the same API route, not Claude OAuth (the config default).
    let selection = resolve_swarm_spawn_selection(
        None,
        None,
        &coordinator_identity(
            Some("claude-opus-4-6"),
            Some("claude-api"),
            Some("claude-api"),
        ),
    );

    assert_eq!(selection.model.as_deref(), Some("claude-opus-4-6"));
    assert_eq!(selection.provider_key.as_deref(), Some("claude-api"));
    assert_eq!(selection.route_api_method.as_deref(), Some("claude-api"));
}

#[test]
fn resolve_swarm_spawn_model_keeps_provider_key_when_config_matches_coordinator() {
    let selection = resolve_swarm_spawn_selection(
        None,
        Some("custom-model".to_string()),
        &coordinator_identity(
            Some("custom-model"),
            Some("custom-provider"),
            Some("custom-route"),
        ),
    );

    assert_eq!(selection.model.as_deref(), Some("custom-model"));
    assert_eq!(selection.provider_key.as_deref(), Some("custom-provider"));
    assert_eq!(selection.route_api_method.as_deref(), Some("custom-route"));
}

#[test]
fn resolve_swarm_spawn_model_openai_api_prefix_pins_api_route_over_coordinator() {
    // `agents.swarm_model = "openai-api:gpt-5.5"` must spawn agents on GPT-5.5
    // via the OpenAI API key route, regardless of the coordinator's model/auth.
    let selection = resolve_swarm_spawn_selection(
        None,
        Some("openai-api:gpt-5.5".to_string()),
        &coordinator_identity(
            Some("claude-opus-4-8"),
            Some("claude-oauth"),
            Some("claude-oauth"),
        ),
    );

    assert_eq!(selection.model.as_deref(), Some("gpt-5.5"));
    assert_eq!(selection.provider_key.as_deref(), Some("openai-api-key"));
    assert_eq!(
        selection.route_api_method.as_deref(),
        Some("openai-api-key")
    );
}

#[test]
fn resolve_swarm_spawn_model_auth_route_prefixes_pin_expected_routes() {
    for (configured, expected_model, expected_key) in [
        ("openai-api:gpt-5.5", "gpt-5.5", "openai-api-key"),
        ("openai-oauth:gpt-5.5", "gpt-5.5", "openai-oauth"),
        (
            "claude-api:claude-opus-4-8",
            "claude-opus-4-8",
            "anthropic-api-key",
        ),
        (
            "claude-oauth:claude-opus-4-8",
            "claude-opus-4-8",
            "claude-oauth",
        ),
    ] {
        let selection = resolve_swarm_spawn_selection(
            None,
            Some(configured.to_string()),
            &coordinator_identity(
                Some("some-other-model"),
                Some("some-key"),
                Some("some-route"),
            ),
        );
        assert_eq!(
            selection.model.as_deref(),
            Some(expected_model),
            "configured {configured:?} model",
        );
        assert_eq!(
            selection.provider_key.as_deref(),
            Some(expected_key),
            "configured {configured:?} provider_key",
        );
        assert_eq!(
            selection.route_api_method.as_deref(),
            Some(expected_key),
            "configured {configured:?} route_api_method",
        );
    }
}

#[test]
fn resolve_swarm_spawn_model_inherit_sentinel_uses_coordinator_model() {
    for sentinel in ["inherit", "INHERIT", "coordinator", " inherit ", ""] {
        let selection = resolve_swarm_spawn_selection(
            None,
            Some(sentinel.to_string()),
            &coordinator_identity(
                Some("nvidia/llama-3.3-nemotron-super-49b-v1"),
                Some("nvidia"),
                Some("openai-compatible:nvidia-nim"),
            ),
        );

        assert_eq!(
            selection.model.as_deref(),
            Some("nvidia/llama-3.3-nemotron-super-49b-v1"),
            "sentinel {sentinel:?} should inherit coordinator model",
        );
        assert_eq!(
            selection.provider_key.as_deref(),
            Some("nvidia"),
            "sentinel {sentinel:?} should inherit coordinator provider key",
        );
        assert_eq!(
            selection.route_api_method.as_deref(),
            Some("openai-compatible:nvidia-nim"),
            "sentinel {sentinel:?} should inherit coordinator auth route",
        );
    }
}

#[test]
fn resolve_swarm_spawn_model_requested_model_overrides_configured_pin() {
    for requested in ["openai-api:gpt-5.5", "  openai-api:gpt-5.5 \t"] {
        let selection = resolve_swarm_spawn_selection(
            Some(requested.to_string()),
            Some("claude-oauth:claude-opus-4-8".to_string()),
            &coordinator_identity(
                Some("claude-fable-5"),
                Some("claude-oauth"),
                Some("claude-oauth"),
            ),
        );

        assert_eq!(selection.model.as_deref(), Some("gpt-5.5"));
        assert_eq!(selection.provider_key.as_deref(), Some("openai-api-key"));
        assert_eq!(
            selection.route_api_method.as_deref(),
            Some("openai-api-key")
        );
    }
}

#[test]
fn resolve_swarm_spawn_model_requested_inherit_overrides_configured_pin() {
    for requested in [
        "inherit",
        "INHERIT",
        "coordinator",
        " COORDINATOR ",
        " inherit ",
    ] {
        let selection = resolve_swarm_spawn_selection(
            Some(requested.to_string()),
            Some("openai-api:gpt-5.5".to_string()),
            &coordinator_identity(
                Some("claude-fable-5"),
                Some("claude-api"),
                Some("claude-api"),
            ),
        );

        assert_eq!(selection.model.as_deref(), Some("claude-fable-5"));
        assert_eq!(selection.provider_key.as_deref(), Some("claude-api"));
        assert_eq!(selection.route_api_method.as_deref(), Some("claude-api"));
    }
}

#[test]
fn resolve_swarm_spawn_model_requested_matching_coordinator_model_keeps_route() {
    let selection = resolve_swarm_spawn_selection(
        Some(" custom-model ".to_string()),
        Some("openai-api:gpt-5.5".to_string()),
        &coordinator_identity(
            Some("custom-model"),
            Some("custom-provider"),
            Some("custom-route"),
        ),
    );

    assert_eq!(selection.model.as_deref(), Some("custom-model"));
    assert_eq!(selection.provider_key.as_deref(), Some("custom-provider"));
    assert_eq!(selection.route_api_method.as_deref(), Some("custom-route"));
}

#[test]
fn resolve_swarm_spawn_model_blank_requested_model_falls_back_to_config() {
    for requested in ["", "   ", "\t\n"] {
        let selection = resolve_swarm_spawn_selection(
            Some(requested.to_string()),
            Some("openai-api:gpt-5.5".to_string()),
            &coordinator_identity(
                Some("claude-fable-5"),
                Some("claude-oauth"),
                Some("claude-oauth"),
            ),
        );

        assert_eq!(selection.model.as_deref(), Some("gpt-5.5"));
        assert_eq!(selection.provider_key.as_deref(), Some("openai-api-key"));
        assert_eq!(
            selection.route_api_method.as_deref(),
            Some("openai-api-key")
        );
    }
}

#[test]
fn resolve_swarm_spawn_model_omitted_request_trims_configured_model() {
    let selection = resolve_swarm_spawn_selection(
        None,
        Some(" \topenai-api:gpt-5.5 \n".to_string()),
        &coordinator_identity(
            Some("claude-fable-5"),
            Some("claude-oauth"),
            Some("claude-oauth"),
        ),
    );

    assert_eq!(selection.model.as_deref(), Some("gpt-5.5"));
    assert_eq!(selection.provider_key.as_deref(), Some("openai-api-key"));
    assert_eq!(
        selection.route_api_method.as_deref(),
        Some("openai-api-key")
    );
}

#[test]
fn resolve_swarm_spawn_model_blank_requested_model_inherits_when_unconfigured() {
    let selection = resolve_swarm_spawn_selection(
        Some(" \t\n".to_string()),
        None,
        &coordinator_identity(
            Some("custom-model"),
            Some("custom-provider"),
            Some("custom-route"),
        ),
    );

    assert_eq!(selection.model.as_deref(), Some("custom-model"));
    assert_eq!(selection.provider_key.as_deref(), Some("custom-provider"));
    assert_eq!(selection.route_api_method.as_deref(), Some("custom-route"));
}

#[tokio::test]
async fn coordinator_identity_uses_live_agent_when_lock_is_available() {
    let agent = test_agent_with_working_dir("coord", "/tmp/coord").await;
    let live_model = agent.lock().await.provider_model();
    let sessions = Arc::new(crate::server::session_manager::SessionManager::from_agents(
        HashMap::new(),
    ));
    sessions
        .register_new("coord".to_string(), Arc::clone(&agent))
        .await
        .unwrap();

    let identity = resolve_coordinator_spawn_identity("coord", &sessions).await;
    assert_eq!(identity.model.as_deref(), Some(live_model.as_str()));
}

#[tokio::test]
async fn coordinator_identity_falls_back_to_persisted_session_when_agent_busy() {
    let _guard = crate::storage::lock_test_env();
    let temp_home = tempfile::TempDir::new().expect("temp home");
    crate::env::set_var("RAYU_HOME", temp_home.path());

    let agent = test_agent_with_working_dir("coord_busy", "/tmp/coord").await;

    // Persist a coordinator session that records a concrete model + auth route.
    // Persist after the agent is built so it reflects the authoritative on-disk
    // snapshot the spawn path will read when the agent lock is unavailable.
    let mut session = crate::session::Session::create_with_id("coord_busy".to_string(), None, None);
    session.model = Some("claude-opus-4-6".to_string());
    session.provider_key = Some("claude-api".to_string());
    session.route_api_method = Some("claude-api".to_string());
    session
        .save_prepared()
        .expect("persist coordinator session");

    // Hold the agent lock to simulate a coordinator mid-turn: the spawn path
    // must not block and must read the persisted identity instead of defaults.
    let sessions = Arc::new(crate::server::session_manager::SessionManager::from_agents(
        HashMap::new(),
    ));
    sessions
        .register_new("coord_busy".to_string(), Arc::clone(&agent))
        .await
        .unwrap();

    let _held = agent.lock().await;
    let identity = resolve_coordinator_spawn_identity("coord_busy", &sessions).await;
    assert_eq!(identity.model.as_deref(), Some("claude-opus-4-6"));
    assert_eq!(identity.provider_key.as_deref(), Some("claude-api"));
    assert_eq!(identity.route_api_method.as_deref(), Some("claude-api"));

    crate::env::remove_var("RAYU_HOME");
}

#[tokio::test]
async fn global_agent_model_request_updates_server_config_not_session() {
    let _env = crate::storage::lock_test_env();
    let temp = tempfile::TempDir::new().unwrap();
    let previous = std::env::var_os("RAYU_HOME");
    crate::env::set_var("RAYU_HOME", temp.path());
    let agent = test_agent_with_working_dir("routing_global", "/tmp/coord").await;
    let overrides = crate::server::client_actions::set_global_agent_model(
        &agent,
        "routing_global",
        "swarm",
        Some("openai-api:gpt-5.5".into()),
    )
    .await
    .unwrap();
    assert!(
        overrides.is_empty(),
        "a global change must not pin the session"
    );
    assert_eq!(
        crate::config::Config::load().agents.swarm_model.as_deref(),
        Some("openai-api:gpt-5.5")
    );
    crate::server::client_actions::set_global_agent_model(&agent, "routing_global", "swarm", None)
        .await
        .unwrap();
    assert_eq!(crate::config::Config::load().agents.swarm_model, None);
    assert!(
        crate::server::client_actions::set_global_agent_model(
            &agent,
            "routing_global",
            "bogus",
            Some("m".into())
        )
        .await
        .is_err()
    );
    if let Some(previous) = previous {
        crate::env::set_var("RAYU_HOME", previous);
    } else {
        crate::env::remove_var("RAYU_HOME");
    }
}

#[tokio::test]
async fn session_agent_models_update_and_spawn_while_coordinator_busy() {
    let _env = crate::storage::lock_test_env();
    let temp = tempfile::TempDir::new().unwrap();
    let previous = std::env::var_os("RAYU_HOME");
    crate::env::set_var("RAYU_HOME", temp.path());
    let agent = test_agent_with_working_dir("routing_busy", "/tmp/coord").await;
    let mut session = crate::session::Session::create_with_id("routing_busy".into(), None, None);
    session.working_dir = Some(temp.path().to_string_lossy().into_owned());
    session.model = Some("claude-opus-4-6".into());
    session.provider_key = Some("claude-api".into());
    session.route_api_method = Some("claude-api".into());
    session.save_prepared().unwrap();
    let sessions = Arc::new(crate::server::session_manager::SessionManager::from_agents(
        HashMap::from([("routing_busy".to_string(), agent.clone())]),
    ));
    let held = agent.lock().await;
    tokio::time::timeout(
        std::time::Duration::from_millis(250),
        crate::server::client_actions::set_session_agent_model(
            &agent,
            "routing_busy",
            "swarm",
            Some("openai-api:gpt-5.5".into()),
        ),
    )
    .await
    .expect("setter must not await busy Agent lock")
    .unwrap();
    let coordinator = resolve_coordinator_spawn_identity("routing_busy", &sessions).await;
    let configured =
        super::session_swarm_model("routing_busy", &sessions, Some("global-model".into())).await;
    let selection = resolve_swarm_spawn_selection(None, configured, &coordinator);
    assert_eq!(selection.model.as_deref(), Some("gpt-5.5"));
    assert_eq!(selection.provider_key.as_deref(), Some("openai-api-key"));
    let provider: Arc<dyn Provider> = Arc::new(RoutingProvider(std::sync::Mutex::new(
        "initial-model".into(),
    )));
    let state = crate::server::SwarmState::new(
        HashMap::new(),
        HashMap::new(),
        HashMap::new(),
        HashMap::new(),
    );
    let mcp = Arc::new(crate::mcp::SharedMcpPool::new(
        crate::mcp::McpConfig::default(),
    ));
    let child_id = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        super::spawn_swarm_agent(
            "routing_busy",
            "routing-swarm",
            None,
            false,
            Some(temp.path().to_string_lossy().into_owned()),
            None,
            Some(crate::config::SwarmSpawnMode::Headless),
            None,
            None,
            Some("routing test".into()),
            &sessions,
            &Arc::new(RwLock::new(String::new())),
            &provider,
            &state.members,
            &state.swarms_by_id,
            &state.coordinators,
            &state.plans,
            &Arc::new(RwLock::new(VecDeque::new())),
            &Arc::new(AtomicU64::new(0)),
            &broadcast::channel(16).0,
            &mcp,
            &Arc::new(RwLock::new(HashMap::new())),
            &Arc::new(RwLock::new(HashMap::new())),
        ),
    )
    .await
    .expect("actual spawn must not await coordinator lock")
    .unwrap();
    let child = sessions.read().await.get(&child_id).cloned().unwrap();
    let child = child.lock().await;
    assert_eq!(child.provider_model(), "gpt-5.5");
    assert_eq!(child.session_provider_key().as_deref(), Some("openai-api"));
    drop(child);
    crate::server::client_actions::set_session_agent_model(
        &agent,
        "routing_busy",
        "swarm",
        Some("inherit".into()),
    )
    .await
    .unwrap();
    let configured =
        super::session_swarm_model("routing_busy", &sessions, Some("global-model".into())).await;
    let selection = resolve_swarm_spawn_selection(None, configured, &coordinator);
    assert_eq!(selection.model.as_deref(), Some("claude-opus-4-6"));
    assert_eq!(selection.provider_key.as_deref(), Some("claude-api"));
    crate::server::client_actions::set_session_agent_model(&agent, "routing_busy", "swarm", None)
        .await
        .unwrap();
    assert_eq!(
        super::session_swarm_model("routing_busy", &sessions, Some("global-model".into()))
            .await
            .as_deref(),
        Some("global-model")
    );
    drop(held);
    if let Some(previous) = previous {
        crate::env::set_var("RAYU_HOME", previous);
    } else {
        crate::env::remove_var("RAYU_HOME");
    }
}

#[tokio::test]
async fn spawn_bootstraps_coordinator_when_swarm_has_none() {
    let swarm_members = Arc::new(RwLock::new(HashMap::new()));
    let swarms_by_id = Arc::new(RwLock::new(HashMap::from([(
        "swarm-1".to_string(),
        HashSet::from(["req".to_string()]),
    )])));
    let swarm_coordinators = Arc::new(RwLock::new(HashMap::new()));
    let swarm_plans = Arc::new(RwLock::new(HashMap::<String, VersionedPlan>::new()));
    let (req_member, _req_rx) = member("req", Some("swarm-1"), "agent");
    swarm_members
        .write()
        .await
        .insert("req".to_string(), req_member);
    let (client_event_tx, mut client_event_rx) = mpsc::unbounded_channel();

    let swarm_id = ensure_spawn_coordinator_swarm(
        1,
        "req",
        &client_event_tx,
        &swarm_members,
        &swarms_by_id,
        &swarm_coordinators,
        &swarm_plans,
        32,
    )
    .await;

    assert_eq!(swarm_id.as_deref(), Some("swarm-1"));
    assert_eq!(
        swarm_coordinators
            .read()
            .await
            .get("swarm-1")
            .map(String::as_str),
        Some("req")
    );
    assert_eq!(
        swarm_members
            .read()
            .await
            .get("req")
            .map(|member| member.role.as_str()),
        Some("coordinator")
    );
    assert!(matches!(
        client_event_rx.recv().await,
        Some(ServerEvent::Notification {
            notification_type: NotificationType::Message { .. },
            message,
            ..
        }) if message == "You are the coordinator for this swarm."
    ));
}

#[tokio::test]
async fn nested_agent_cannot_spawn_regardless_of_root_effort() {
    // Swarms are one-level fan-out. A spawned child cannot grow another
    // generation, even if the root still reports the retired deep sentinel.
    for (root_id, effort) in [
        ("light-root-no-recursion", Some("swarm")),
        ("deep-root-no-recursion", Some("swarm-deep")),
        ("normal-root-no-recursion", None),
    ] {
        crate::session_effort::forget_session_effort(root_id);
        crate::session_effort::record_session_effort(root_id, effort);
        let swarm_id = format!("swarm-{root_id}");
        let child_id = format!("child-{root_id}");
        let swarm_members = Arc::new(RwLock::new(HashMap::new()));
        let swarms_by_id = Arc::new(RwLock::new(HashMap::from([(
            swarm_id.clone(),
            HashSet::from([child_id.clone(), root_id.to_string()]),
        )])));
        let swarm_coordinators = Arc::new(RwLock::new(HashMap::from([(
            swarm_id.clone(),
            root_id.to_string(),
        )])));
        let swarm_plans = Arc::new(RwLock::new(HashMap::<String, VersionedPlan>::new()));
        let (mut child_member, _child_rx) = member(&child_id, Some(&swarm_id), "agent");
        child_member.report_back_to_session_id = Some(root_id.to_string());
        let (root_member, _root_rx) = member(root_id, Some(&swarm_id), "coordinator");
        let mut members = swarm_members.write().await;
        members.insert(child_id.clone(), child_member);
        members.insert(root_id.to_string(), root_member);
        drop(members);
        let (client_event_tx, mut client_event_rx) = mpsc::unbounded_channel();

        let refused = ensure_spawn_coordinator_swarm(
            2,
            &child_id,
            &client_event_tx,
            &swarm_members,
            &swarms_by_id,
            &swarm_coordinators,
            &swarm_plans,
            32,
        )
        .await;

        crate::session_effort::forget_session_effort(root_id);
        assert!(refused.is_none());
        assert_eq!(
            swarm_coordinators
                .read()
                .await
                .get(&swarm_id)
                .map(String::as_str),
            Some(root_id)
        );
        assert_eq!(
            swarm_members
                .read()
                .await
                .get(&child_id)
                .map(|member| member.role.as_str()),
            Some("agent")
        );
        assert!(matches!(
            client_event_rx.recv().await,
            Some(ServerEvent::Error { message, .. })
                if message.contains("Recursive swarm spawning is disabled")
                    && message.contains(&format!("Only the root session ({root_id}) may spawn agents"))
        ));
    }
}

#[tokio::test]
async fn spawn_rejected_when_member_limit_reached() {
    use crate::server::swarm::MAX_SWARM_MEMBERS;

    // Fill the swarm to the member cap; the next spawn must be refused.
    let swarm_members = Arc::new(RwLock::new(HashMap::new()));
    let swarms_by_id = Arc::new(RwLock::new(HashMap::new()));
    let swarm_coordinators = Arc::new(RwLock::new(HashMap::from([(
        "swarm-1".to_string(),
        "root".to_string(),
    )])));
    let swarm_plans = Arc::new(RwLock::new(HashMap::<String, VersionedPlan>::new()));
    {
        let mut members = swarm_members.write().await;
        let (root, _rx) = member("root", Some("swarm-1"), "coordinator");
        members.insert("root".to_string(), root);
        // Add filler members so the swarm holds exactly MAX_SWARM_MEMBERS total.
        for idx in 1..MAX_SWARM_MEMBERS {
            let id = format!("agent-{idx}");
            let (mut m, _rx) = member(&id, Some("swarm-1"), "agent");
            m.report_back_to_session_id = Some("root".to_string());
            members.insert(id, m);
        }
    }
    let (client_event_tx, mut client_event_rx) = mpsc::unbounded_channel();

    let refused = ensure_spawn_coordinator_swarm(
        7,
        "root",
        &client_event_tx,
        &swarm_members,
        &swarms_by_id,
        &swarm_coordinators,
        &swarm_plans,
        0,
    )
    .await;
    assert!(refused.is_none());
    assert!(matches!(
        client_event_rx.recv().await,
        Some(ServerEvent::Error { message, .. })
            if message.contains("Swarm member limit reached")
    ));
}

#[tokio::test]
async fn terminal_members_do_not_consume_spawn_capacity() {
    use crate::server::swarm::MAX_SWARM_MEMBERS;

    let swarm_members = Arc::new(RwLock::new(HashMap::new()));
    let swarms_by_id = Arc::new(RwLock::new(HashMap::new()));
    let swarm_coordinators = Arc::new(RwLock::new(HashMap::from([(
        "swarm-1".to_string(),
        "root".to_string(),
    )])));
    let swarm_plans = Arc::new(RwLock::new(HashMap::<String, VersionedPlan>::new()));
    {
        let mut members = swarm_members.write().await;
        let (root, _rx) = member("root", Some("swarm-1"), "coordinator");
        members.insert("root".to_string(), root);
        for idx in 0..MAX_SWARM_MEMBERS {
            let id = format!("historical-{idx}");
            let (mut historical, _rx) = member(&id, Some("swarm-1"), "agent");
            historical.status = if idx % 2 == 0 {
                "completed".to_string()
            } else {
                "stopped".to_string()
            };
            historical.latest_completion_report = Some(format!("report {idx}"));
            historical.report_back_to_session_id = Some("root".to_string());
            members.insert(id, historical);
        }
    }
    let (client_event_tx, _client_event_rx) = mpsc::unbounded_channel();

    let allowed = ensure_spawn_coordinator_swarm(
        7,
        "root",
        &client_event_tx,
        &swarm_members,
        &swarms_by_id,
        &swarm_coordinators,
        &swarm_plans,
        32,
    )
    .await;

    assert_eq!(allowed.as_deref(), Some("swarm-1"));
}

#[tokio::test]
async fn spawn_rejected_at_configured_live_agent_limit() {
    let swarm_members = Arc::new(RwLock::new(HashMap::new()));
    let swarms_by_id = Arc::new(RwLock::new(HashMap::new()));
    let swarm_coordinators = Arc::new(RwLock::new(HashMap::from([(
        "swarm-1".to_string(),
        "root".to_string(),
    )])));
    let swarm_plans = Arc::new(RwLock::new(HashMap::<String, VersionedPlan>::new()));
    {
        let mut members = swarm_members.write().await;
        let (root, _rx) = member("root", Some("swarm-1"), "coordinator");
        members.insert("root".to_string(), root);
        for idx in 0..2 {
            let id = format!("agent-{idx}");
            let (mut worker, _rx) = member(&id, Some("swarm-1"), "agent");
            worker.report_back_to_session_id = Some("root".to_string());
            members.insert(id, worker);
        }
    }
    let (client_event_tx, mut client_event_rx) = mpsc::unbounded_channel();

    let refused = ensure_spawn_coordinator_swarm(
        7,
        "root",
        &client_event_tx,
        &swarm_members,
        &swarms_by_id,
        &swarm_coordinators,
        &swarm_plans,
        2,
    )
    .await;

    assert!(refused.is_none());
    assert!(matches!(
        client_event_rx.recv().await,
        Some(ServerEvent::Error { message, .. })
            if message.contains("Swarm live-agent limit reached (max 2")
    ));
}

#[tokio::test]
async fn spawn_admission_lock_serializes_per_swarm_only() {
    use std::time::Duration;

    let key = format!("lock-test-{}", std::process::id());
    let same_a = spawn_admission_lock(&key);
    let same_b = spawn_admission_lock(&key);
    let other = spawn_admission_lock(&format!("{key}-other"));

    let held = same_a.lock().await;
    assert!(
        tokio::time::timeout(Duration::from_millis(10), same_b.lock())
            .await
            .is_err()
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(100), other.lock())
            .await
            .is_ok()
    );
    drop(held);
    assert!(
        tokio::time::timeout(Duration::from_millis(100), same_b.lock())
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn orchestrator_mode_auto_enrolls_coordinator_into_swarm_when_swarm_disabled() {
    let coordinator_id = format!("orch-auto-enroll-{}", std::process::id());
    let (mut coord, _coord_rx) = member(&coordinator_id, None, "agent");
    coord.swarm_enabled = false;
    coord.swarm_id = None;

    let swarm_members = Arc::new(RwLock::new(HashMap::from([(
        coordinator_id.clone(),
        coord,
    )])));
    let swarms_by_id = Arc::new(RwLock::new(HashMap::new()));
    let swarm_coordinators = Arc::new(RwLock::new(HashMap::new()));
    let swarm_plans = Arc::new(RwLock::new(HashMap::new()));
    let (client_event_tx, mut client_event_rx) = mpsc::unbounded_channel();

    // Without Orchestrator mode, a session not in a swarm is refused.
    let refused = ensure_spawn_coordinator_swarm(
        1,
        &coordinator_id,
        &client_event_tx,
        &swarm_members,
        &swarms_by_id,
        &swarm_coordinators,
        &swarm_plans,
        4,
    )
    .await;
    assert!(refused.is_none());
    assert!(matches!(
        client_event_rx.recv().await,
        Some(ServerEvent::Error { message, .. }) if message == "Not in a swarm."
    ));

    // In Orchestrator mode, the coordinator is auto-enrolled so it can always spawn workers.
    crate::tool::permission_modes::set_mode(
        &coordinator_id,
        crate::protocol::PermissionMode::Orchestrator,
    );
    let enrolled = ensure_spawn_coordinator_swarm(
        2,
        &coordinator_id,
        &client_event_tx,
        &swarm_members,
        &swarms_by_id,
        &swarm_coordinators,
        &swarm_plans,
        4,
    )
    .await;
    let swarm_id = enrolled.expect("Orchestrator coordinator must auto-enroll into a swarm");
    assert!(!swarm_id.is_empty());
    let members = swarm_members.read().await;
    let updated = members.get(&coordinator_id).expect("coordinator member");
    assert!(updated.swarm_enabled);
    assert_eq!(updated.swarm_id.as_deref(), Some(swarm_id.as_str()));
}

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

    let ok =
        super::validate_agent_spawn_working_dir(nested.to_str().expect("utf8"), Some(coord_str))
            .expect("subdir inside coordinator workspace must be allowed");
    assert_eq!(
        std::path::PathBuf::from(ok),
        std::fs::canonicalize(&nested).expect("canonical nested")
    );

    let err_outside = super::validate_agent_spawn_working_dir(
        outside.path().to_str().expect("utf8"),
        Some(coord_str),
    )
    .expect_err("directory outside coordinator workspace and worktrees must be refused");
    assert!(
        err_outside
            .to_string()
            .contains("Refusing to spawn worker outside")
    );

    let err_no_coord =
        super::validate_agent_spawn_working_dir(outside.path().to_str().expect("utf8"), None)
            .expect_err("validation must fail closed when coordinator working_dir is absent");
    assert!(
        err_no_coord
            .to_string()
            .contains("Refusing to spawn worker outside")
    );

    let err_ctrl = super::validate_agent_spawn_working_dir("/tmp\n/etc", Some(coord_str))
        .expect_err("control characters must be refused");
    assert!(err_ctrl.to_string().contains("control characters"));

    crate::env::remove_var("RAYU_HOME");
}

#[test]
fn subagent_model_decision_follows_full_five_step_precedence_and_sources() {
    use super::{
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
        super::ClientConnectionInfo {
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
        super::spawn_swarm_agent_with_policy(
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

struct RecordingCompleteRayuProvider {
    model: std::sync::Mutex<String>,
    effort: std::sync::Mutex<Option<String>>,
    admin_default: Option<String>,
    completed_models: Arc<std::sync::Mutex<Vec<String>>>,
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
    let coord_spawn_id = super::spawn_swarm_agent_with_policy(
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
    let manual_default = super::spawn_human_subagent_direct(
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
    let after_override = super::spawn_human_subagent_direct(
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
        let worker_id = super::spawn_swarm_agent_with_policy(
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
    super::handle_comm_list_models(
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
    let escape_err = super::spawn_swarm_agent_with_policy(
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
    let user_profile_worker = super::spawn_swarm_agent_with_policy(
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

#[path = "comm_session_effort_tests.rs"]
mod effort;
