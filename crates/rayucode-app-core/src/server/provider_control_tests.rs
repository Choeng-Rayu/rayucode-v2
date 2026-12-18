#![cfg_attr(test, allow(clippy::await_holding_lock))]
use super::*;
use crate::message::{Message, StreamEvent, ToolDefinition};
use crate::provider::{EventStream, ModelRoute, Provider};
use crate::tool::Registry;
use async_trait::async_trait;
use std::collections::HashMap;
use std::pin::Pin;
use std::sync::RwLock as StdRwLock;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex as StdMutex, MutexGuard as StdMutexGuard};

async fn recv_final_catalog_notification(rx: &mut mpsc::UnboundedReceiver<ServerEvent>) -> String {
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        loop {
            match rx
                .recv()
                .await
                .expect("client event channel should stay open")
            {
                ServerEvent::Notification {
                    notification_type:
                        NotificationType::Message {
                            scope: Some(scope), ..
                        },
                    message,
                    ..
                } if scope == "catalog_activity" && message.contains("Model ready:") => {
                    break message;
                }
                _ => continue,
            }
        }
    })
    .await
    .expect("expected final auth catalog notification")
}

#[path = "provider_control_tests/account_invalidation.rs"]
mod account_invalidation;

#[test]
fn compact_auth_catalog_activity_reports_changed_and_unchanged_in_two_lines() {
    let changed = ModelCatalogRefreshSummary {
        model_count_before: 33,
        model_count_after: 37,
        models_added: 14,
        models_removed: 10,
        route_count_before: 33,
        route_count_after: 38,
        routes_added: 24,
        routes_removed: 19,
        routes_changed: 3,
        ..ModelCatalogRefreshSummary::default()
    };
    let changed_message =
        format_auth_catalog_refresh_complete(Some("OpenAI"), Some("gpt-5.6-sol"), &changed, false);
    assert_eq!(changed_message.lines().count(), 2);
    assert!(changed_message.contains("OpenAI catalog changed"));
    assert!(changed_message.contains("models +14/-10"));
    assert!(changed_message.contains("routes +24/-19/~3"));

    let unchanged = ModelCatalogRefreshSummary {
        model_count_before: 37,
        model_count_after: 37,
        route_count_before: 38,
        route_count_after: 38,
        ..ModelCatalogRefreshSummary::default()
    };
    let unchanged_message = format_auth_catalog_refresh_complete(
        Some("OpenAI"),
        Some("gpt-5.6-sol"),
        &unchanged,
        false,
    );
    assert_eq!(unchanged_message.lines().count(), 2);
    assert!(unchanged_message.contains("OpenAI catalog unchanged: 37 models, 38 routes"));
}

#[derive(Default)]
struct AuthChangeMockState {
    logged_in: StdRwLock<bool>,
    selected_model: StdRwLock<Option<String>>,
    route_provider: StdRwLock<String>,
    route_api_method: StdRwLock<String>,
    routes_override: StdRwLock<Option<Vec<ModelRoute>>>,
    expose_selected_model_in_routes: StdRwLock<bool>,
    auth_refresh_delay_ms: AtomicUsize,
    auth_refresh_pending: AtomicUsize,
    complete_calls: AtomicUsize,
    complete_models: StdMutex<Vec<String>>,
}

struct AuthChangeMockProvider {
    state: Arc<AuthChangeMockState>,
}

struct PinnedAccountSwitchProvider {
    route: StdRwLock<crate::provider::RouteSelection>,
}

#[async_trait]
impl Provider for PinnedAccountSwitchProvider {
    async fn complete(
        &self,
        _: &[Message],
        _: &[ToolDefinition],
        _: &str,
        _: Option<&str>,
    ) -> anyhow::Result<EventStream> {
        panic!("account switch must not send a model request")
    }

    fn name(&self) -> &str {
        "OpenAI"
    }
    fn model(&self) -> String {
        self.route.read().unwrap().model.clone()
    }
    fn set_route_selection(
        &self,
        selection: &crate::provider::RouteSelection,
    ) -> anyhow::Result<()> {
        if selection.account_label() == Some("missing") {
            anyhow::bail!("No saved account named missing");
        }
        *self.route.write().unwrap() = selection.clone();
        Ok(())
    }
    fn oauth_account_label(&self) -> Option<String> {
        self.route
            .read()
            .unwrap()
            .account_label()
            .map(str::to_owned)
    }
    fn active_resolved_credential(&self) -> Option<rayucode_provider_core::ResolvedCredential> {
        Some(rayucode_provider_core::ResolvedCredential::Oauth)
    }
    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(Self {
            route: StdRwLock::new(self.route.read().unwrap().clone()),
        })
    }
}

#[tokio::test]
async fn account_switch_rebinds_pinned_session_and_acknowledges_same_model_identity() {
    let _guard = EnvGuard::save(&[]);
    let provider: Arc<dyn Provider> = Arc::new(PinnedAccountSwitchProvider {
        route: StdRwLock::new(crate::provider::RouteSelection {
            model: "arbitrary-future-model".into(),
            runtime_key: rayucode_provider_core::RuntimeKey::OpenAIOAuth,
            api_method: "openai-oauth@first".into(),
            provider_label: "OpenAI".into(),
            detail: String::new(),
        }),
    });
    let mut session_agent = Agent::new(provider, Registry::empty());
    session_agent.persist_session_now().unwrap();
    let agent = Arc::new(Mutex::new(session_agent));
    let (tx, mut rx) = mpsc::unbounded_channel();
    for label in ["second", "third", "first"] {
        spawn_account_switch_refresh(81, "openai", label.into(), Arc::clone(&agent), tx.clone());
        let mut acknowledged = false;
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            while let Some(event) = rx.recv().await {
                match event {
                    ServerEvent::ModelChanged {
                        id: 81,
                        model,
                        provider_oauth_account_label,
                        error,
                        ..
                    } => {
                        assert_eq!(model, "arbitrary-future-model");
                        assert_eq!(provider_oauth_account_label.as_deref(), Some(label));
                        assert!(error.is_none());
                        acknowledged = true;
                    }
                    ServerEvent::Done { id: 81 } => break,
                    _ => {}
                }
            }
        })
        .await
        .unwrap();
        assert!(
            acknowledged,
            "a same-model account switch needs an identity acknowledgement"
        );
        let agent = agent.lock().await;
        assert_eq!(
            agent.provider_handle().oauth_account_label().as_deref(),
            Some(label)
        );
        assert_eq!(
            agent.session_route_api_method().as_deref(),
            Some(format!("openai-oauth@{label}").as_str())
        );
        let saved = crate::session::Session::load(agent.session_id()).unwrap();
        assert_eq!(saved.route_api_method, agent.session_route_api_method());
    }
    let mut agent = agent.lock().await;
    apply_account_switch(82, "openai", "missing", &mut agent, &tx);
    assert!(matches!(
        rx.try_recv(),
        Ok(ServerEvent::ModelChanged {
            id: 82,
            error: Some(_),
            ..
        })
    ));
    assert_eq!(
        agent.provider_handle().oauth_account_label().as_deref(),
        Some("first")
    );
    assert_eq!(
        agent.session_route_api_method().as_deref(),
        Some("openai-oauth@first")
    );
}

#[tokio::test]
async fn account_switch_cross_provider_uses_target_oauth_catalog() {
    let _guard = EnvGuard::save(&[]);
    let provider = Arc::new(AuthChangeMockProvider::new());
    *provider.state.routes_override.write().unwrap() = Some(vec![ModelRoute {
        model: "future-target-model".into(),
        provider: "Claude".into(),
        api_method: "claude-oauth@work".into(),
        available: true,
        presentation: None,
        detail: String::new(),
        usage: None,
        cheapness: None,
        access: None,
    }]);
    let agent = Agent::new(provider, Registry::empty());
    let selection = account_switch_selection(&agent, "anthropic", "personal").unwrap();
    assert_eq!(selection.model, "future-target-model");
    assert_eq!(selection.api_method, "claude-oauth@personal");
    assert_eq!(
        selection.runtime_key,
        rayucode_provider_core::RuntimeKey::ClaudeOAuth
    );
}

#[tokio::test]
async fn third_party_account_rpcs_are_rejected_when_other_providers_disabled() {
    let _guard = EnvGuard::save(&[]);
    let _rayu_only = crate::rayu::scoped_other_providers_enabled_for_tests(false);
    let provider = Arc::new(AuthChangeMockProvider::new());
    let agent = Arc::new(Mutex::new(Agent::new(provider, Registry::empty())));
    assert!(!automatic_failover_source_is_pool_member(
        &*agent.lock().await
    ));

    let (tx, mut rx) = mpsc::unbounded_channel();
    handle_switch_anthropic_account(901, "work".into(), &agent, &tx).await;
    handle_switch_openai_account(902, "work".into(), &agent, &tx).await;
    handle_invalidate_openai_usage(903, None, &tx).await;
    handle_invalidate_anthropic_usage(904, None, &tx).await;
    handle_set_premium_mode(905, 1, &agent, &tx).await;

    for expected_id in [901, 902, 903, 904, 905] {
        match rx.try_recv() {
            Ok(ServerEvent::Error { id, message, .. }) => {
                assert_eq!(id, expected_id);
                assert!(
                    message.contains(crate::rayu::other_providers_disabled_message()),
                    "unexpected error for id {expected_id}: {message}"
                );
            }
            other => panic!("expected ServerEvent::Error for id {expected_id}, got {other:?}"),
        }
    }
}

impl AuthChangeMockProvider {
    fn new() -> Self {
        let state = AuthChangeMockState {
            route_provider: StdRwLock::new("MockAuth".to_string()),
            route_api_method: StdRwLock::new("mock-auth".to_string()),
            expose_selected_model_in_routes: StdRwLock::new(true),
            ..AuthChangeMockState::default()
        };
        Self {
            state: Arc::new(state),
        }
    }
}

#[async_trait]
impl Provider for AuthChangeMockProvider {
    async fn complete(
        &self,
        _messages: &[Message],
        _tools: &[ToolDefinition],
        _system: &str,
        _resume_session_id: Option<&str>,
    ) -> anyhow::Result<EventStream> {
        self.state.complete_calls.fetch_add(1, Ordering::SeqCst);
        self.state
            .complete_models
            .lock()
            .unwrap()
            .push(self.model());
        let stream = futures::stream::iter([
            Ok(StreamEvent::TextDelta("ok".to_string())),
            Ok(StreamEvent::MessageEnd { stop_reason: None }),
        ]);
        Ok(Box::pin(stream) as Pin<Box<dyn futures::Stream<Item = _> + Send>>)
    }

    fn name(&self) -> &str {
        "mock-auth"
    }

    fn model(&self) -> String {
        if let Some(model) = self.state.selected_model.read().unwrap().clone() {
            return model;
        }

        if *self.state.logged_in.read().unwrap() {
            "logged-in-model".to_string()
        } else {
            "logged-out-model".to_string()
        }
    }

    fn available_models_display(&self) -> Vec<String> {
        if let Some(routes) = self.state.routes_override.read().unwrap().as_ref() {
            return routes.iter().map(|route| route.model.clone()).collect();
        }
        let mut models = if *self.state.logged_in.read().unwrap() {
            vec!["logged-in-model".to_string(), "second-model".to_string()]
        } else {
            vec!["logged-out-model".to_string()]
        };

        if *self.state.expose_selected_model_in_routes.read().unwrap()
            && let Some(model) = self.state.selected_model.read().unwrap().clone()
            && !models.iter().any(|candidate| candidate == &model)
        {
            models.insert(0, model);
        }

        models
    }

    fn available_models_for_switching(&self) -> Vec<String> {
        self.available_models_display()
    }

    fn set_model(&self, model: &str) -> anyhow::Result<()> {
        let model = model.trim();
        let model = model
            .split_once(':')
            .map(|(_, model)| model)
            .unwrap_or(model)
            .trim();
        if model.is_empty() {
            anyhow::bail!("model cannot be empty");
        }

        *self.state.selected_model.write().unwrap() = Some(model.to_string());
        Ok(())
    }

    fn model_routes(&self) -> Vec<ModelRoute> {
        if let Some(routes) = self.state.routes_override.read().unwrap().as_ref() {
            return routes.clone();
        }
        let provider = self.state.route_provider.read().unwrap().clone();
        let api_method = self.state.route_api_method.read().unwrap().clone();
        self.available_models_display()
            .into_iter()
            .map(|model| ModelRoute {
                model,
                provider: provider.clone(),
                api_method: api_method.clone(),
                available: true,
                presentation: None,
                detail: String::new(),
                usage: None,
                cheapness: None,
                access: None,
            })
            .collect()
    }

    fn on_auth_changed(&self) {
        let delay_ms = self.state.auth_refresh_delay_ms.load(Ordering::Acquire);
        if delay_ms == 0 {
            *self.state.logged_in.write().unwrap() = true;
            crate::bus::Bus::global().publish_models_updated();
            return;
        }

        self.state.auth_refresh_pending.store(1, Ordering::Release);
        let state = Arc::clone(&self.state);
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(delay_ms as u64)).await;
            *state.logged_in.write().unwrap() = true;
            state.auth_refresh_pending.store(0, Ordering::Release);
            crate::bus::Bus::global().publish_models_updated();
        });
    }

    fn auth_model_refresh_pending(&self) -> bool {
        self.state.auth_refresh_pending.load(Ordering::Acquire) > 0
    }

    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(Self {
            state: Arc::clone(&self.state),
        })
    }
}

/// Shared process-wide lock: env vars are global, so a private mutex here would
/// race every other env-mutating test (issue #593).
fn lock_env() -> StdMutexGuard<'static, ()> {
    crate::storage::lock_test_env()
}

struct EnvGuard {
    saved: Vec<(&'static str, Option<String>)>,
    _temp_home: tempfile::TempDir,
    _lock: StdMutexGuard<'static, ()>,
}

impl EnvGuard {
    /// Save and clear the given env vars, and redirect `RAYU_HOME` to a fresh
    /// empty temp dir for the lifetime of the guard.
    ///
    /// The temp home keeps these tests hermetic: provider activation reads
    /// on-disk model catalog caches (`~/.rayu/cache/<profile>_models.json`) to
    /// pick a profile's newest default model, so without an isolated home the
    /// host's real caches leak in and a stale or non-chat model (e.g. Groq's
    /// `canopylabs/orpheus-*` TTS) can be auto-selected, breaking the test on
    /// developer machines while passing on clean CI.
    fn save(keys: &[&'static str]) -> Self {
        let lock = lock_env();
        let mut all_keys: Vec<&'static str> = keys.to_vec();
        if !all_keys.contains(&"RAYU_HOME") {
            all_keys.push("RAYU_HOME");
        }
        let saved = all_keys
            .iter()
            .map(|key| (*key, std::env::var(key).ok()))
            .collect();
        for key in &all_keys {
            crate::env::remove_var(key);
        }
        let temp_home = tempfile::tempdir().expect("create temp RAYU_HOME");
        crate::env::set_var("RAYU_HOME", temp_home.path());
        Self {
            saved,
            _temp_home: temp_home,
            _lock: lock,
        }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        for (key, value) in self.saved.drain(..) {
            if let Some(value) = value {
                crate::env::set_var(key, value);
            } else {
                crate::env::remove_var(key);
            }
        }
    }
}

#[tokio::test]
async fn notify_auth_changed_emits_available_models_updated_after_provider_update() {
    let _guard = EnvGuard::save(&[]);
    crate::bus::reset_models_updated_publish_state_for_tests();
    let provider: Arc<dyn Provider> = Arc::new(AuthChangeMockProvider::new());
    let registry = Registry::empty();
    let agent = Arc::new(Mutex::new(Agent::new(provider.clone(), registry)));
    let session_id = { agent.lock().await.session_id().to_string() };
    let sessions: SessionAgents =
        Arc::new(crate::server::session_manager::SessionManager::from_agents(
            HashMap::from([("test-session".to_string(), Arc::clone(&agent))]),
        ));
    let (client_event_tx, mut client_event_rx) = mpsc::unbounded_channel();

    handle_notify_auth_changed(
        42,
        None,
        None,
        false,
        rayucode_core::product::Product::current(),
        &provider,
        &provider,
        &sessions,
        session_id.as_str(),
        &agent,
        &client_event_tx,
    )
    .await;

    let mut saw_done = false;
    let mut saw_models = None;
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
    while tokio::time::Instant::now() < deadline {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        let event = tokio::time::timeout(remaining, client_event_rx.recv())
            .await
            .expect("receive server event before timeout");
        match event.expect("channel open") {
            ServerEvent::Done { id } => {
                assert_eq!(id, 42);
                saw_done = true;
            }
            ServerEvent::AvailableModelsUpdated {
                provider_name,
                provider_model,
                available_models,
                available_model_routes,
            } => {
                saw_models = Some((
                    provider_name,
                    provider_model,
                    available_models,
                    available_model_routes,
                ));
                break;
            }
            _ => {}
        }
    }

    assert!(saw_done, "expected immediate Done ack");
    let (provider_name, provider_model, available_models, available_model_routes) =
        saw_models.expect("expected AvailableModelsUpdated event");
    assert_eq!(provider_name.as_deref(), Some("mock-auth"));
    assert_eq!(provider_model.as_deref(), Some("logged-in-model"));
    assert_eq!(
        available_models,
        vec!["logged-in-model".to_string(), "second-model".to_string()]
    );
    assert!(available_model_routes.iter().any(|route| {
        route.model == "logged-in-model"
            && route.provider == "MockAuth"
            && route.api_method == "mock-auth"
    }));

    let final_message = recv_final_catalog_notification(&mut client_event_rx).await;
    assert_eq!(final_message.lines().count(), 2);
    assert!(final_message.contains("catalog changed"));
    assert!(final_message.contains("models +2/-1"));
    assert!(final_message.contains("routes +2/-1/~0"));
    assert!(final_message.contains("**Model ready:** `logged-in-model`"));
    assert!(final_message.contains("Use `/model`"));
}

#[tokio::test]
async fn notify_auth_changed_finishes_when_provider_work_finishes_without_debounce_tail() {
    let _guard = EnvGuard::save(&[]);
    crate::bus::reset_models_updated_publish_state_for_tests();
    let provider_impl = AuthChangeMockProvider::new();
    provider_impl
        .state
        .auth_refresh_delay_ms
        .store(80, Ordering::Release);
    let provider: Arc<dyn Provider> = Arc::new(provider_impl);
    let registry = Registry::empty();
    let agent = Arc::new(Mutex::new(Agent::new(provider.clone(), registry)));
    let session_id = { agent.lock().await.session_id().to_string() };
    let sessions: SessionAgents =
        Arc::new(crate::server::session_manager::SessionManager::from_agents(
            HashMap::from([("timed-session".to_string(), Arc::clone(&agent))]),
        ));
    let (client_event_tx, mut client_event_rx) = mpsc::unbounded_channel();

    let started = std::time::Instant::now();
    handle_notify_auth_changed(
        420,
        None,
        None,
        false,
        rayucode_core::product::Product::current(),
        &provider,
        &provider,
        &sessions,
        session_id.as_str(),
        &agent,
        &client_event_tx,
    )
    .await;

    let final_message = recv_final_catalog_notification(&mut client_event_rx).await;
    let elapsed = started.elapsed();

    assert!(
        elapsed >= std::time::Duration::from_millis(70),
        "refresh completed before provider work: {elapsed:?}"
    );
    assert!(
        elapsed < std::time::Duration::from_millis(300),
        "refresh retained an avoidable debounce tail: {elapsed:?}"
    );
    assert_eq!(final_message.lines().count(), 2);
    assert!(final_message.contains("logged-in-model"));
}

#[tokio::test]
async fn newer_auth_refresh_supersedes_older_final_completion_for_the_same_session() {
    let _guard = EnvGuard::save(&[]);
    crate::bus::reset_models_updated_publish_state_for_tests();
    let provider_impl = AuthChangeMockProvider::new();
    provider_impl
        .state
        .auth_refresh_delay_ms
        .store(80, Ordering::Release);
    let provider: Arc<dyn Provider> = Arc::new(provider_impl);
    let agent = Arc::new(Mutex::new(Agent::new(provider.clone(), Registry::empty())));
    let session_id = { agent.lock().await.session_id().to_string() };
    let sessions: SessionAgents =
        Arc::new(crate::server::session_manager::SessionManager::from_agents(
            HashMap::from([("overlap-session".to_string(), Arc::clone(&agent))]),
        ));
    let (first_tx, mut first_rx) = mpsc::unbounded_channel();
    let (second_tx, mut second_rx) = mpsc::unbounded_channel();

    handle_notify_auth_changed(
        421,
        None,
        None,
        false,
        rayucode_core::product::Product::current(),
        &provider,
        &provider,
        &sessions,
        session_id.as_str(),
        &agent,
        &first_tx,
    )
    .await;
    handle_notify_auth_changed(
        422,
        None,
        None,
        false,
        rayucode_core::product::Product::current(),
        &provider,
        &provider,
        &sessions,
        session_id.as_str(),
        &agent,
        &second_tx,
    )
    .await;

    let final_message = recv_final_catalog_notification(&mut second_rx).await;
    assert!(final_message.contains("logged-in-model"));
    tokio::time::sleep(std::time::Duration::from_millis(40)).await;
    while let Ok(event) = first_rx.try_recv() {
        assert!(
            !matches!(
                event,
                ServerEvent::Notification {
                    notification_type: NotificationType::Message { scope: Some(scope), .. },
                    ..
                } if scope == "catalog_activity"
            ),
            "superseded refresh emitted a second final catalog notification"
        );
    }
}

#[tokio::test]
async fn notify_auth_changed_defers_busy_session_refresh_until_idle() {
    let _guard = EnvGuard::save(&[]);
    crate::bus::reset_models_updated_publish_state_for_tests();
    let current_provider: Arc<dyn Provider> = Arc::new(AuthChangeMockProvider::new());
    let busy_provider = Arc::new(AuthChangeMockProvider::new());
    let busy_state = Arc::clone(&busy_provider.state);
    let busy_provider: Arc<dyn Provider> = busy_provider;
    let registry = Registry::empty();
    let current_agent = Arc::new(Mutex::new(Agent::new(
        Arc::clone(&current_provider),
        registry.clone(),
    )));
    let current_session_id = { current_agent.lock().await.session_id().to_string() };
    let busy_agent = Arc::new(Mutex::new(Agent::new(busy_provider, registry)));
    let busy_guard = busy_agent.lock().await;
    let sessions: SessionAgents =
        Arc::new(crate::server::session_manager::SessionManager::from_agents(
            HashMap::from([("busy-session".to_string(), Arc::clone(&busy_agent))]),
        ));
    let (client_event_tx, mut client_event_rx) = mpsc::unbounded_channel();

    handle_notify_auth_changed(
        43,
        None,
        None,
        false,
        rayucode_core::product::Product::current(),
        &current_provider,
        &current_provider,
        &sessions,
        current_session_id.as_str(),
        &current_agent,
        &client_event_tx,
    )
    .await;

    assert!(
        matches!(
            client_event_rx.recv().await,
            Some(ServerEvent::Done { id: 43 })
        ),
        "expected immediate Done ack before waiting for the busy session"
    );
    assert!(
        !*busy_state.logged_in.read().unwrap(),
        "busy session provider should not refresh until its agent lock is released"
    );

    drop(busy_guard);

    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
    while tokio::time::Instant::now() < deadline {
        if *busy_state.logged_in.read().unwrap() {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }

    panic!("busy session provider was not refreshed after it became idle");
}

#[tokio::test]
async fn notify_auth_changed_with_azure_hint_applies_runtime_model_without_completion() {
    let _guard = EnvGuard::save(&[
        "AZURE_OPENAI_ENDPOINT",
        "AZURE_OPENAI_MODEL",
        "AZURE_OPENAI_API_KEY",
        "AZURE_OPENAI_USE_ENTRA",
        "RAYU_OPENROUTER_API_BASE",
        "RAYU_OPENROUTER_API_KEY_NAME",
        "RAYU_OPENROUTER_ENV_FILE",
        "RAYU_OPENROUTER_CACHE_NAMESPACE",
        "RAYU_OPENROUTER_PROVIDER_FEATURES",
        "RAYU_OPENROUTER_TRANSPORT_STATE",
        "RAYU_OPENROUTER_MODEL_CATALOG",
        "RAYU_OPENROUTER_AUTH_HEADER",
        "RAYU_OPENROUTER_DYNAMIC_BEARER_PROVIDER",
        "RAYU_OPENROUTER_MODEL",
        "RAYU_RUNTIME_PROVIDER",
        "RAYU_ACTIVE_PROVIDER",
        "RAYU_INITIAL_PROVIDER_EXPLICIT",
    ]);
    crate::env::set_var("AZURE_OPENAI_ENDPOINT", "https://example.openai.azure.com");
    crate::env::set_var("AZURE_OPENAI_MODEL", "azure-deployment");
    crate::env::set_var("AZURE_OPENAI_API_KEY", "test-key");
    crate::env::set_var("AZURE_OPENAI_USE_ENTRA", "0");

    crate::bus::reset_models_updated_publish_state_for_tests();
    let provider = Arc::new(AuthChangeMockProvider::new());
    let state = Arc::clone(&provider.state);
    let provider: Arc<dyn Provider> = provider;
    let registry = Registry::empty();
    let agent = Arc::new(Mutex::new(Agent::new(provider.clone(), registry)));
    let session_id = { agent.lock().await.session_id().to_string() };
    let sessions: SessionAgents =
        Arc::new(crate::server::session_manager::SessionManager::from_agents(
            HashMap::from([("test-session".to_string(), Arc::clone(&agent))]),
        ));
    let (client_event_tx, mut client_event_rx) = mpsc::unbounded_channel();

    handle_notify_auth_changed(
        44,
        Some("Azure OpenAI".to_string()),
        None,
        false,
        rayucode_core::product::Product::current(),
        &provider,
        &provider,
        &sessions,
        session_id.as_str(),
        &agent,
        &client_event_tx,
    )
    .await;

    let mut saw_done = false;
    let mut saw_models = None;
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
    while tokio::time::Instant::now() < deadline {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        let event = tokio::time::timeout(remaining, client_event_rx.recv())
            .await
            .expect("receive server event before timeout");
        match event.expect("channel open") {
            ServerEvent::Done { id } => {
                assert_eq!(id, 44);
                saw_done = true;
            }
            ServerEvent::AvailableModelsUpdated {
                provider_model,
                available_models,
                ..
            } => {
                saw_models = Some((provider_model, available_models));
                break;
            }
            _ => {}
        }
    }

    assert!(saw_done, "expected immediate Done ack");
    let (provider_model, available_models) = saw_models.expect("expected model refresh event");
    assert_eq!(provider_model.as_deref(), Some("azure-deployment"));
    assert!(
        available_models
            .iter()
            .any(|model| model == "azure-deployment")
    );
    assert_eq!(
        std::env::var("RAYU_RUNTIME_PROVIDER").as_deref(),
        Ok("azure-openai")
    );
    assert_eq!(
        std::env::var("RAYU_ACTIVE_PROVIDER").as_deref(),
        Ok("openrouter")
    );
    assert_eq!(
        state.complete_calls.load(Ordering::SeqCst),
        0,
        "auth refresh must not issue a completion with the old prompt/model"
    );
}

#[test]
fn cerebras_auth_hint_applies_openai_compatible_runtime_profile() {
    let _guard = EnvGuard::save(&[
        "RAYU_OPENROUTER_API_BASE",
        "RAYU_OPENROUTER_API_KEY_NAME",
        "RAYU_OPENROUTER_ENV_FILE",
        "RAYU_OPENROUTER_CACHE_NAMESPACE",
        "RAYU_OPENROUTER_PROVIDER_FEATURES",
        "RAYU_OPENROUTER_TRANSPORT_STATE",
        "RAYU_OPENROUTER_MODEL_CATALOG",
        "RAYU_OPENROUTER_AUTH_HEADER",
        "RAYU_OPENROUTER_DYNAMIC_BEARER_PROVIDER",
        "RAYU_OPENROUTER_MODEL",
        "RAYU_RUNTIME_PROVIDER",
        "RAYU_ACTIVE_PROVIDER",
        "RAYU_INITIAL_PROVIDER_EXPLICIT",
    ]);

    let request =
        crate::auth::lifecycle::AuthActivationRequest::new(Some("Cerebras".to_string()), None);
    assert_eq!(request.provider_id().as_deref(), Some("cerebras"));

    let activation = crate::auth::lifecycle::activate_auth_change(&request);
    let default_model = activation.activated_model.as_deref();
    assert_eq!(default_model, Some("gpt-oss-120b"));
    assert_eq!(
        std::env::var("RAYU_RUNTIME_PROVIDER").as_deref(),
        Ok("openai-compatible")
    );
    assert_eq!(
        std::env::var("RAYU_ACTIVE_PROVIDER").as_deref(),
        Ok("openrouter")
    );
    assert_eq!(
        std::env::var("RAYU_OPENROUTER_API_BASE").as_deref(),
        Ok("https://api.cerebras.ai/v1")
    );
    assert_eq!(
        std::env::var("RAYU_OPENROUTER_API_KEY_NAME").as_deref(),
        Ok("CEREBRAS_API_KEY")
    );
    assert_eq!(
        std::env::var("RAYU_OPENROUTER_ENV_FILE").as_deref(),
        Ok("cerebras.env")
    );
    assert_eq!(
        std::env::var("RAYU_OPENROUTER_CACHE_NAMESPACE").as_deref(),
        Ok("cerebras")
    );
    assert_eq!(
        activation.model_switch_request("mock-auth", "llama3.1-8b"),
        "cerebras:llama3.1-8b"
    );
}

#[tokio::test]
async fn notify_auth_changed_typed_cerebras_event_controls_user_visible_catalog_identity() {
    let _guard = EnvGuard::save(&[
        "RAYU_OPENROUTER_API_BASE",
        "RAYU_OPENROUTER_API_KEY_NAME",
        "RAYU_OPENROUTER_ENV_FILE",
        "RAYU_OPENROUTER_CACHE_NAMESPACE",
        "RAYU_OPENROUTER_PROVIDER_FEATURES",
        "RAYU_OPENROUTER_TRANSPORT_STATE",
        "RAYU_OPENROUTER_MODEL_CATALOG",
        "RAYU_OPENROUTER_AUTH_HEADER",
        "RAYU_OPENROUTER_DYNAMIC_BEARER_PROVIDER",
        "RAYU_OPENROUTER_MODEL",
        "RAYU_RUNTIME_PROVIDER",
        "RAYU_ACTIVE_PROVIDER",
        "RAYU_INITIAL_PROVIDER_EXPLICIT",
    ]);

    crate::bus::reset_models_updated_publish_state_for_tests();
    let provider = Arc::new(AuthChangeMockProvider::new());
    let provider: Arc<dyn Provider> = provider;
    let registry = Registry::empty();
    let agent = Arc::new(Mutex::new(Agent::new(provider.clone(), registry)));
    let session_id = { agent.lock().await.session_id().to_string() };
    let sessions: SessionAgents =
        Arc::new(crate::server::session_manager::SessionManager::from_agents(
            HashMap::from([("test-session".to_string(), Arc::clone(&agent))]),
        ));
    let (client_event_tx, mut client_event_rx) = mpsc::unbounded_channel();

    let mut auth = crate::protocol::AuthChanged::new("cerebras");
    auth.credential_source = Some(crate::protocol::AuthCredentialSource::ApiKeyFile);
    auth.auth_method = Some(crate::protocol::AuthMethod::RemoteTuiPasteApiKey);
    auth.expected_runtime = Some(crate::protocol::RuntimeProviderKey::new(
        "openai-compatible",
    ));
    auth.expected_catalog_namespace = Some(crate::protocol::CatalogNamespace::new("cerebras"));

    handle_notify_auth_changed(
        45,
        Some("openai".to_string()),
        Some(auth),
        false,
        rayucode_core::product::Product::current(),
        &provider,
        &provider,
        &sessions,
        session_id.as_str(),
        &agent,
        &client_event_tx,
    )
    .await;

    assert!(matches!(
        client_event_rx.recv().await,
        Some(ServerEvent::Done { id: 45 })
    ));

    let final_message = recv_final_catalog_notification(&mut client_event_rx).await;

    assert!(
        final_message.contains("Cerebras catalog changed"),
        "typed auth event should control user-visible provider label, got: {}",
        final_message
    );
    assert!(
        !final_message.contains("OpenAI catalog changed"),
        "stale legacy provider identity leaked into user-visible auth message: {}",
        final_message
    );
    assert!(
        final_message.contains("some routes missing"),
        "typed auth event should warn when matching provider routes are missing: {}",
        final_message
    );
    assert_eq!(final_message.lines().count(), 2);
    assert_eq!(
        std::env::var("RAYU_OPENROUTER_CACHE_NAMESPACE").as_deref(),
        Ok("cerebras")
    );
}

#[tokio::test]
async fn notify_auth_changed_switches_from_stale_model_to_matching_provider_route() {
    let _guard = EnvGuard::save(&[
        "RAYU_OPENROUTER_API_BASE",
        "RAYU_OPENROUTER_API_KEY_NAME",
        "RAYU_OPENROUTER_ENV_FILE",
        "RAYU_OPENROUTER_CACHE_NAMESPACE",
        "RAYU_OPENROUTER_PROVIDER_FEATURES",
        "RAYU_OPENROUTER_TRANSPORT_STATE",
        "RAYU_OPENROUTER_MODEL_CATALOG",
        "RAYU_OPENROUTER_AUTH_HEADER",
        "RAYU_OPENROUTER_DYNAMIC_BEARER_PROVIDER",
        "RAYU_OPENROUTER_MODEL",
        "RAYU_RUNTIME_PROVIDER",
        "RAYU_ACTIVE_PROVIDER",
        "RAYU_INITIAL_PROVIDER_EXPLICIT",
    ]);

    crate::bus::reset_models_updated_publish_state_for_tests();
    let provider = Arc::new(AuthChangeMockProvider::new());
    *provider.state.selected_model.write().unwrap() = Some("gpt-5.5".to_string());
    *provider.state.route_provider.write().unwrap() = "Cerebras".to_string();
    *provider.state.route_api_method.write().unwrap() = "openai-compatible:cerebras".to_string();
    let provider: Arc<dyn Provider> = provider;
    let registry = Registry::empty();
    let agent = Arc::new(Mutex::new(Agent::new(provider.clone(), registry)));
    let session_id = { agent.lock().await.session_id().to_string() };
    let sessions: SessionAgents =
        Arc::new(crate::server::session_manager::SessionManager::from_agents(
            HashMap::from([("test-session".to_string(), Arc::clone(&agent))]),
        ));
    let (client_event_tx, mut client_event_rx) = mpsc::unbounded_channel();

    let mut auth = crate::protocol::AuthChanged::new("cerebras");
    auth.credential_source = Some(crate::protocol::AuthCredentialSource::ApiKeyFile);
    auth.auth_method = Some(crate::protocol::AuthMethod::RemoteTuiPasteApiKey);
    auth.expected_runtime = Some(crate::protocol::RuntimeProviderKey::new(
        "openai-compatible",
    ));
    auth.expected_catalog_namespace = Some(crate::protocol::CatalogNamespace::new("cerebras"));

    handle_notify_auth_changed(
        46,
        Some("openai".to_string()),
        Some(auth),
        false,
        rayucode_core::product::Product::current(),
        &provider,
        &provider,
        &sessions,
        session_id.as_str(),
        &agent,
        &client_event_tx,
    )
    .await;

    let final_message = recv_final_catalog_notification(&mut client_event_rx).await;

    assert!(
        final_message.contains("Cerebras catalog changed"),
        "{}",
        final_message
    );
    assert!(
        final_message.contains("**Model ready:** `gpt-oss-120b`"),
        "final auth catalog update should switch away from stale OpenAI model: {}",
        final_message
    );
    assert!(
        !final_message.contains("**Model ready:** `gpt-5.5`"),
        "stale selected model leaked into final auth update: {}",
        final_message
    );
    assert!(
        !final_message.contains("some routes missing"),
        "successful recovery should not warn: {}",
        final_message
    );
}

#[tokio::test]
async fn onboarding_auth_refresh_prefers_global_gpt_5_6_route_over_fable() {
    let _guard = EnvGuard::save(&[
        "RAYU_RUNTIME_PROVIDER",
        "RAYU_ACTIVE_PROVIDER",
        "RAYU_INITIAL_PROVIDER_EXPLICIT",
    ]);
    crate::bus::reset_models_updated_publish_state_for_tests();

    let provider = Arc::new(AuthChangeMockProvider::new());
    *provider.state.routes_override.write().unwrap() = Some(vec![
        ModelRoute {
            model: "claude-fable-5".to_string(),
            provider: "Anthropic".to_string(),
            api_method: "claude-oauth".to_string(),
            available: true,
            presentation: None,
            detail: String::new(),
            usage: None,
            cheapness: None,
            access: None,
        },
        ModelRoute {
            model: "gpt-5.5".to_string(),
            provider: "OpenAI".to_string(),
            api_method: "openai-api-key".to_string(),
            available: true,
            presentation: None,
            detail: String::new(),
            usage: None,
            cheapness: None,
            access: None,
        },
        ModelRoute {
            model: "gpt-5.6-sol".to_string(),
            provider: "OpenAI".to_string(),
            api_method: "openai-api-key".to_string(),
            available: true,
            presentation: None,
            detail: String::new(),
            usage: None,
            cheapness: None,
            access: None,
        },
    ]);
    let provider: Arc<dyn Provider> = provider;
    let agent = Arc::new(Mutex::new(Agent::new(provider.clone(), Registry::empty())));
    let session_id = { agent.lock().await.session_id().to_string() };
    let sessions: SessionAgents = Arc::new(
        crate::server::session_manager::SessionManager::from_agents(HashMap::new()),
    );
    let (client_event_tx, mut client_event_rx) = mpsc::unbounded_channel();

    handle_notify_auth_changed(
        49,
        Some("claude".to_string()),
        None,
        true,
        rayucode_core::product::Product::current(),
        &provider,
        &provider,
        &sessions,
        session_id.as_str(),
        &agent,
        &client_event_tx,
    )
    .await;

    recv_final_catalog_notification(&mut client_event_rx).await;

    assert_eq!(agent.lock().await.provider_model(), "gpt-5.6-sol");
}

#[tokio::test]
async fn notify_auth_changed_does_not_override_manual_model_selected_during_refresh() {
    let _guard = EnvGuard::save(&[
        "RAYU_OPENROUTER_API_BASE",
        "RAYU_OPENROUTER_API_KEY_NAME",
        "RAYU_OPENROUTER_ENV_FILE",
        "RAYU_OPENROUTER_CACHE_NAMESPACE",
        "RAYU_OPENROUTER_PROVIDER_FEATURES",
        "RAYU_OPENROUTER_TRANSPORT_STATE",
        "RAYU_OPENROUTER_MODEL_CATALOG",
        "RAYU_OPENROUTER_AUTH_HEADER",
        "RAYU_OPENROUTER_DYNAMIC_BEARER_PROVIDER",
        "RAYU_OPENROUTER_MODEL",
        "RAYU_RUNTIME_PROVIDER",
        "RAYU_ACTIVE_PROVIDER",
        "RAYU_INITIAL_PROVIDER_EXPLICIT",
    ]);

    crate::bus::reset_models_updated_publish_state_for_tests();
    let provider = Arc::new(AuthChangeMockProvider::new());
    provider
        .state
        .auth_refresh_delay_ms
        .store(80, Ordering::Release);
    *provider.state.selected_model.write().unwrap() = Some("stale-model".to_string());
    *provider.state.route_provider.write().unwrap() = "Cerebras".to_string();
    *provider.state.route_api_method.write().unwrap() = "openai-compatible:cerebras".to_string();
    *provider
        .state
        .expose_selected_model_in_routes
        .write()
        .unwrap() = false;
    let provider: Arc<dyn Provider> = provider;
    let registry = Registry::empty();
    let agent = Arc::new(Mutex::new(Agent::new(provider.clone(), registry)));
    let session_id = { agent.lock().await.session_id().to_string() };
    let sessions: SessionAgents =
        Arc::new(crate::server::session_manager::SessionManager::from_agents(
            HashMap::from([("test-session".to_string(), Arc::clone(&agent))]),
        ));
    let (client_event_tx, mut client_event_rx) = mpsc::unbounded_channel();

    let mut auth = crate::protocol::AuthChanged::new("cerebras");
    auth.credential_source = Some(crate::protocol::AuthCredentialSource::ApiKeyFile);
    auth.auth_method = Some(crate::protocol::AuthMethod::RemoteTuiPasteApiKey);
    auth.expected_runtime = Some(crate::protocol::RuntimeProviderKey::new(
        "openai-compatible",
    ));
    auth.expected_catalog_namespace = Some(crate::protocol::CatalogNamespace::new("cerebras"));

    handle_notify_auth_changed(
        48,
        None,
        Some(auth),
        false,
        rayucode_core::product::Product::current(),
        &provider,
        &provider,
        &sessions,
        session_id.as_str(),
        &agent,
        &client_event_tx,
    )
    .await;

    assert!(matches!(
        client_event_rx.recv().await,
        Some(ServerEvent::Done { id: 48 })
    ));

    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        loop {
            if matches!(
                client_event_rx.recv().await,
                Some(ServerEvent::AvailableModelsUpdated { .. })
            ) {
                break;
            }
        }
    })
    .await
    .expect("expected immediate auth model snapshot");

    {
        let mut agent_guard = agent.lock().await;
        agent_guard
            .set_model("user-picked-model")
            .expect("manual model switch should succeed");
    }

    let final_message = recv_final_catalog_notification(&mut client_event_rx).await;

    assert!(
        final_message.contains("**Model ready:** `user-picked-model`"),
        "late auth reconciliation must not override manual model selection: {}",
        final_message
    );
    assert!(
        !final_message.contains("**Model ready:** `logged-in-model`"),
        "late auth auto-selection overrode manual choice: {}",
        final_message
    );
}

#[path = "provider_control_tests/auth_selection.rs"]
mod auth_selection;

#[tokio::test]
async fn notify_auth_changed_switches_only_current_session_model() {
    let _guard = EnvGuard::save(&[
        "RAYU_OPENROUTER_API_BASE",
        "RAYU_OPENROUTER_API_KEY_NAME",
        "RAYU_OPENROUTER_ENV_FILE",
        "RAYU_OPENROUTER_CACHE_NAMESPACE",
        "RAYU_OPENROUTER_PROVIDER_FEATURES",
        "RAYU_OPENROUTER_TRANSPORT_STATE",
        "RAYU_OPENROUTER_MODEL_CATALOG",
        "RAYU_OPENROUTER_AUTH_HEADER",
        "RAYU_OPENROUTER_DYNAMIC_BEARER_PROVIDER",
        "RAYU_OPENROUTER_MODEL",
        "RAYU_RUNTIME_PROVIDER",
        "RAYU_ACTIVE_PROVIDER",
        "RAYU_INITIAL_PROVIDER_EXPLICIT",
    ]);

    crate::bus::reset_models_updated_publish_state_for_tests();
    let current_provider = Arc::new(AuthChangeMockProvider::new());
    let current_state = Arc::clone(&current_provider.state);
    *current_state.selected_model.write().unwrap() = Some("gpt-5.5".to_string());
    *current_state.route_provider.write().unwrap() = "Groq".to_string();
    *current_state.route_api_method.write().unwrap() = "openai-compatible:groq".to_string();
    let peer_provider = Arc::new(AuthChangeMockProvider::new());
    let peer_state = Arc::clone(&peer_provider.state);
    *peer_state.selected_model.write().unwrap() = Some("gpt-5.5".to_string());
    *peer_state.route_provider.write().unwrap() = "Groq".to_string();
    *peer_state.route_api_method.write().unwrap() = "openai-compatible:groq".to_string();

    let current_provider: Arc<dyn Provider> = current_provider;
    let peer_provider: Arc<dyn Provider> = peer_provider;
    let registry = Registry::empty();
    let current_agent = Arc::new(Mutex::new(Agent::new(
        Arc::clone(&current_provider),
        registry.clone(),
    )));
    let current_session_id = { current_agent.lock().await.session_id().to_string() };
    let peer_agent = Arc::new(Mutex::new(Agent::new(peer_provider, registry)));
    let sessions: SessionAgents = Arc::new(
        crate::server::session_manager::SessionManager::from_agents(HashMap::from([
            ("current-session".to_string(), Arc::clone(&current_agent)),
            ("peer-session".to_string(), Arc::clone(&peer_agent)),
        ])),
    );
    let (client_event_tx, mut client_event_rx) = mpsc::unbounded_channel();

    let mut auth = crate::protocol::AuthChanged::new("groq");
    auth.credential_source = Some(crate::protocol::AuthCredentialSource::ApiKeyFile);
    auth.auth_method = Some(crate::protocol::AuthMethod::RemoteTuiPasteApiKey);
    auth.expected_runtime = Some(crate::protocol::RuntimeProviderKey::new(
        "openai-compatible",
    ));
    auth.expected_catalog_namespace = Some(crate::protocol::CatalogNamespace::new("groq"));

    handle_notify_auth_changed(
        47,
        Some("openai".to_string()),
        Some(auth),
        false,
        rayucode_core::product::Product::current(),
        &current_provider,
        &current_provider,
        &sessions,
        current_session_id.as_str(),
        &current_agent,
        &client_event_tx,
    )
    .await;

    assert!(matches!(
        client_event_rx.recv().await,
        Some(ServerEvent::Done { id: 47 })
    ));

    let expected = "llama-3.1-8b-instant";
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
    while tokio::time::Instant::now() < deadline {
        let current = current_state.selected_model.read().unwrap().clone();
        let peer = peer_state.selected_model.read().unwrap().clone();
        let peer_refreshed = *peer_state.logged_in.read().unwrap();
        if current.as_deref() == Some(expected)
            && peer.as_deref() == Some("gpt-5.5")
            && peer_refreshed
        {
            let peer_snapshot = available_models_updated_event(&peer_agent).await;
            let ServerEvent::AvailableModelsUpdated {
                provider_name,
                provider_model,
                available_model_routes,
                ..
            } = peer_snapshot
            else {
                panic!("expected available models snapshot for peer session");
            };
            assert_eq!(provider_name.as_deref(), Some("mock-auth"));
            assert_eq!(provider_model.as_deref(), Some("gpt-5.5"));
            assert!(available_model_routes.iter().any(|route| {
                route.model == "gpt-5.5"
                    && route.provider == "Groq"
                    && route.api_method == "openai-compatible:groq"
            }));
            assert!(
                available_model_routes
                    .iter()
                    .all(|route| route.model != expected),
                "auth-triggered Groq model leaked into peer session routes: {:?}",
                available_model_routes
            );
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }

    panic!(
        "auth change did not keep model switch session-local: current={:?}, peer={:?}, peer_refreshed={}",
        current_state.selected_model.read().unwrap().clone(),
        peer_state.selected_model.read().unwrap().clone(),
        *peer_state.logged_in.read().unwrap()
    );
}

#[tokio::test]
async fn notify_auth_changed_for_rayu_scopes_refreshes_strictly_to_calling_product_sec6() {
    struct ProductScopedRefreshProvider {
        product: StdMutex<rayucode_core::product::Product>,
        refreshes: Arc<AtomicUsize>,
    }

    #[async_trait]
    impl Provider for ProductScopedRefreshProvider {
        async fn complete(
            &self,
            _: &[Message],
            _: &[ToolDefinition],
            _: &str,
            _: Option<&str>,
        ) -> anyhow::Result<EventStream> {
            anyhow::bail!("unused")
        }

        fn name(&self) -> &str {
            "rayu"
        }

        fn fork(&self) -> Arc<dyn Provider> {
            Arc::new(Self {
                product: StdMutex::new(self.client_product()),
                refreshes: Arc::clone(&self.refreshes),
            })
        }

        fn set_client_product(&self, product: rayucode_core::product::Product) {
            *self.product.lock().unwrap_or_else(|e| e.into_inner()) = product;
        }

        fn client_product(&self) -> rayucode_core::product::Product {
            *self.product.lock().unwrap_or_else(|e| e.into_inner())
        }

        fn on_auth_changed(&self) {
            self.refreshes.fetch_add(1, Ordering::SeqCst);
        }
    }

    let desktop_refreshes = Arc::new(AtomicUsize::new(0));
    let vscode_refreshes = Arc::new(AtomicUsize::new(0));
    let desktop_provider: Arc<dyn Provider> = Arc::new(ProductScopedRefreshProvider {
        product: StdMutex::new(rayucode_core::product::Product::Desktop),
        refreshes: Arc::clone(&desktop_refreshes),
    });
    let vscode_provider: Arc<dyn Provider> = Arc::new(ProductScopedRefreshProvider {
        product: StdMutex::new(rayucode_core::product::Product::Vscode),
        refreshes: Arc::clone(&vscode_refreshes),
    });

    let desktop_agent = Arc::new(Mutex::new(Agent::new(
        Arc::clone(&desktop_provider),
        Registry::empty(),
    )));
    let vscode_agent = Arc::new(Mutex::new(Agent::new(
        Arc::clone(&vscode_provider),
        Registry::empty(),
    )));
    let desktop_sid = desktop_agent.lock().await.session_id().to_string();
    let vscode_sid = vscode_agent.lock().await.session_id().to_string();
    let sessions: SessionAgents = Arc::new(
        crate::server::session_manager::SessionManager::from_agents(HashMap::from([
            (desktop_sid.clone(), Arc::clone(&desktop_agent)),
            (vscode_sid, Arc::clone(&vscode_agent)),
        ])),
    );

    let (tx, mut rx) = mpsc::unbounded_channel();
    handle_notify_auth_changed(
        501,
        Some("rayu".to_string()),
        None,
        false,
        rayucode_core::product::Product::Desktop,
        &desktop_provider,
        &desktop_provider,
        &sessions,
        desktop_sid.as_str(),
        &desktop_agent,
        &tx,
    )
    .await;

    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        while desktop_refreshes.load(Ordering::SeqCst) == 0 {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        // Drain Done event so spawned task finishes cleanly.
        let _ = rx.recv().await;
    })
    .await
    .expect("desktop refresh should complete");
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;

    assert!(
        desktop_refreshes.load(Ordering::SeqCst) >= 1,
        "Desktop Rayu auth change must refresh Desktop session provider"
    );
    assert_eq!(
        vscode_refreshes.load(Ordering::SeqCst),
        0,
        "SEC-6: Desktop Rayu auth change must NOT touch VS Code session provider"
    );
}

#[tokio::test]
async fn duplicate_rayu_notify_auth_changed_coalesces_and_deduplicates_deferred_busy_refreshes() {
    use std::sync::atomic::AtomicUsize;

    struct CountingProductProvider {
        product: StdMutex<rayucode_core::product::Product>,
        refreshes: Arc<AtomicUsize>,
    }

    #[async_trait::async_trait]
    impl Provider for CountingProductProvider {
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
        fn model(&self) -> String {
            "deepseek-test".to_string()
        }
        fn set_model(&self, _model: &str) -> anyhow::Result<()> {
            Ok(())
        }
        fn available_models(&self) -> Vec<&'static str> {
            vec!["deepseek-test"]
        }
        fn set_client_product(&self, product: rayucode_core::product::Product) {
            *self.product.lock().unwrap() = product;
        }
        fn client_product(&self) -> rayucode_core::product::Product {
            *self.product.lock().unwrap()
        }
        fn on_auth_changed(&self) {
            self.refreshes.fetch_add(1, Ordering::SeqCst);
        }
        fn on_auth_changed_preserve_current_provider(&self) {
            self.refreshes.fetch_add(1, Ordering::SeqCst);
        }
        fn fork(&self) -> Arc<dyn Provider> {
            Arc::new(Self {
                product: StdMutex::new(self.client_product()),
                refreshes: Arc::clone(&self.refreshes),
            })
        }
    }

    let _guard = EnvGuard::save(&["RAYU_AUTH_CONFIG_DIR", "RAYU_HOME", "RAYU_API_KEY"]);
    let temp = tempfile::tempdir().unwrap();
    crate::env::set_var("RAYU_AUTH_CONFIG_DIR", temp.path());
    crate::env::set_var("RAYU_HOME", temp.path());

    // 1) Deduplicating `spawn_deferred_auth_refreshes`: 10 rapid calls targeting
    //    the same busy agent must only trigger 1 deferred refresh once it unlocks.
    let busy_refreshes = Arc::new(AtomicUsize::new(0));
    let busy_provider: Arc<dyn Provider> = Arc::new(CountingProductProvider {
        product: StdMutex::new(rayucode_core::product::Product::Vscode),
        refreshes: Arc::clone(&busy_refreshes),
    });
    let busy_agent = Arc::new(Mutex::new(Agent::new(
        Arc::clone(&busy_provider),
        Registry::empty(),
    )));
    let lock = busy_agent.lock().await;
    for _ in 0..10 {
        spawn_deferred_auth_refreshes(
            vec![Arc::downgrade(&busy_agent)],
            Some(rayucode_core::product::Product::Vscode),
        );
    }
    drop(lock);
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        while busy_refreshes.load(Ordering::SeqCst) == 0 {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("deferred refresh must execute once agent is idle");
    tokio::time::sleep(std::time::Duration::from_millis(80)).await;
    assert_eq!(
        busy_refreshes.load(Ordering::SeqCst),
        1,
        "10 stacked deferred auth refreshes on one busy agent must coalesce into 1"
    );

    // 2) Rapid duplicate `handle_notify_auth_changed("rayu")` with unchanged
    //    credentials on the same session coalesces and avoids storming refreshes.
    let req_refreshes = Arc::new(AtomicUsize::new(0));
    let req_provider: Arc<dyn Provider> = Arc::new(CountingProductProvider {
        product: StdMutex::new(rayucode_core::product::Product::Vscode),
        refreshes: Arc::clone(&req_refreshes),
    });
    let req_agent = Arc::new(Mutex::new(Agent::new(
        Arc::clone(&req_provider),
        Registry::empty(),
    )));
    let req_sid = req_agent.lock().await.session_id().to_string();
    let sessions: SessionAgents = Arc::new(
        crate::server::session_manager::SessionManager::from_agents(HashMap::from([(
            req_sid.clone(),
            Arc::clone(&req_agent),
        )])),
    );
    let (tx, mut rx) = mpsc::unbounded_channel();
    for id in 900..905 {
        handle_notify_auth_changed(
            id,
            Some("rayu".to_string()),
            None,
            false,
            rayucode_core::product::Product::Vscode,
            &req_provider,
            &req_provider,
            &sessions,
            req_sid.as_str(),
            &req_agent,
            &tx,
        )
        .await;
    }
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        let mut done_count = 0usize;
        while done_count < 5 {
            if let Some(ServerEvent::Done { id }) = rx.recv().await
                && (900..905).contains(&id)
            {
                done_count += 1;
            }
        }
    })
    .await
    .expect("all 5 notify_auth_changed calls must acknowledge Done");
    tokio::time::sleep(std::time::Duration::from_millis(80)).await;
    assert_eq!(
        req_refreshes.load(Ordering::SeqCst),
        1,
        "5 rapid identical Rayu auth notifications must coalesce into 1 refresh"
    );
}

#[path = "provider_control_tests/model_catalog.rs"]
mod model_catalog;
