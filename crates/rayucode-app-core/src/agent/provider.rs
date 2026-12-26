use super::*;

impl Agent {
    pub fn set_premium_mode(&self, mode: crate::provider::copilot::PremiumMode) {
        self.provider.set_premium_mode(mode);
    }

    pub fn premium_mode(&self) -> crate::provider::copilot::PremiumMode {
        self.provider.premium_mode()
    }

    pub fn provider_fork(&self) -> Arc<dyn Provider> {
        self.provider.fork()
    }

    pub fn provider_handle(&self) -> Arc<dyn Provider> {
        Arc::clone(&self.provider)
    }

    pub fn available_models(&self) -> Vec<&'static str> {
        self.provider.available_models()
    }

    pub fn available_models_for_switching(&self) -> Vec<String> {
        self.provider.available_models_for_switching()
    }

    pub fn available_models_display(&self) -> Vec<String> {
        self.provider.available_models_display()
    }

    pub fn model_routes(&self) -> Vec<crate::provider::ModelRoute> {
        let mut routes = self.provider.model_routes();
        crate::model_usage::enrich_routes(&mut routes);
        routes
    }

    pub(super) fn begin_model_usage_turn(&mut self, message_id: &str) {
        self.session.model_usage_turn_id = Some(format!("{}:{}", self.session.id, message_id));
    }

    pub(super) fn model_usage_turn_id(&mut self) -> String {
        if let Some(id) = &self.session.model_usage_turn_id {
            return id.clone();
        }
        // Old sessions and direct loop callers have no durable anchor yet.
        // Internal reminders and tool-result rows do not start a logical turn.
        let message_id = self
            .session
            .visible_conversation_messages()
            .into_iter()
            .rev()
            .find(|message| {
                message.role == Role::User
                    && message.content.iter().any(|block| {
                        matches!(block, ContentBlock::Text { text, .. }
                    if !text.trim().is_empty() && !text.starts_with("[System reminder:"))
                            || matches!(block, ContentBlock::Image { .. })
                    })
            })
            .map(|message| message.id.clone())
            .unwrap_or_else(|| "initial".to_string());
        self.begin_model_usage_turn(&message_id);
        self.session.model_usage_turn_id.clone().unwrap()
    }

    pub(super) fn sync_bound_account_route(&mut self) {
        let Some(label) = self.provider.oauth_account_label() else {
            return;
        };
        if self
            .session
            .route_api_method
            .as_deref()
            .and_then(rayucode_provider_core::oauth_account_label)
            .is_some_and(|selected| selected != label)
        {
            logging::warn(
                "Refusing to replace an explicit saved-account route with a different observed account",
            );
            return;
        }
        let method = match self.provider.name().to_ascii_lowercase().as_str() {
            "openai" => "openai-oauth",
            "claude" | "anthropic" => "claude-oauth",
            _ => return,
        };
        let route = format!("{method}@{label}");
        if self.session.route_api_method.as_deref() == Some(route.as_str()) {
            return;
        }
        self.session.route_api_method = Some(route);
        self.session.provider_key = Some(method.to_string());
        self.session.model = Some(self.provider_model());
        self.persist_session_best_effort("observed saved account route");
    }

    pub(super) fn record_failed_account_route(&mut self, error: &str) {
        self.sync_bound_account_route();
        if !rayucode_provider_core::classify_failover_error_message(error)
            .should_mark_provider_unavailable()
        {
            return;
        }
        let provider = self.provider.name().to_ascii_lowercase();
        let provider = match provider.as_str() {
            "openai" => "openai",
            "claude" | "anthropic" => "claude",
            _ => return,
        };
        let label = self.provider.oauth_account_label();
        let (key, label) = match (
            provider,
            self.provider.active_resolved_credential(),
            label.as_deref(),
        ) {
            (_, Some(rayucode_provider_core::ResolvedCredential::Oauth), Some(label)) => {
                (provider, Some(label))
            }
            ("openai", Some(rayucode_provider_core::ResolvedCredential::ApiKey), _) => {
                ("openai-api", None)
            }
            ("claude", Some(rayucode_provider_core::ResolvedCredential::ApiKey), _) => {
                ("anthropic-api", None)
            }
            _ => return,
        };
        if crate::provider::provider_unavailability_detail_for_account_label(key, label).is_none() {
            crate::provider::record_provider_unavailable_for_account_label(key, label, error);
        }
    }

    pub(super) fn record_model_turn_usage(&mut self, turn_id: &str) {
        self.sync_bound_account_route();
        if self.session.is_debug {
            return;
        }
        let Some(mut route) = crate::model_usage::serving_route(
            self.provider.as_ref(),
            self.session.route_api_method.as_deref(),
        ) else {
            return;
        };
        match crate::model_usage::record_turn(turn_id, &route) {
            Ok(usage) => {
                route.usage = Some(usage);
                Bus::global().publish(BusEvent::ModelUsageUpdated(Box::new(route)));
            }
            Err(error) => logging::warn(&format!("Could not record model turn usage: {error}")),
        }
    }

    pub fn model_catalog_snapshot(&self) -> rayucode_provider_core::ModelCatalogSnapshot {
        rayucode_provider_core::ModelCatalogSnapshot::new(
            Some(self.provider_name()),
            Some(self.provider_model()),
            self.available_models_display(),
            self.model_routes(),
        )
    }

    pub fn registry(&self) -> Registry {
        self.registry.clone()
    }

    pub async fn compaction_mode(&self) -> crate::config::CompactionMode {
        self.registry.compaction().read().await.mode()
    }

    pub async fn set_compaction_mode(&self, mode: crate::config::CompactionMode) -> Result<()> {
        let compaction = self.registry.compaction();
        let mut manager = compaction.write().await;
        manager.set_mode(mode);
        Ok(())
    }

    /// Resolve the current model window and live global/session ceiling.
    pub async fn effective_context_budget(&self) -> usize {
        let compaction = self.registry.compaction();
        let mut manager = compaction.write().await;
        manager.set_model(&self.provider.model(), self.provider.context_window());
        manager.token_budget()
    }

    /// Set this session's compaction ceiling without changing daemon config.
    pub async fn set_context_cap(&mut self, max_context_tokens: Option<usize>) -> Result<usize> {
        let cap = max_context_tokens.filter(|cap| *cap > 0);
        let compaction = self.registry.compaction();
        let mut manager = compaction.write().await;
        let previous = self.session.context_cap;
        self.session.context_cap = cap;
        if let Err(error) = self.persist_session_now() {
            self.session.context_cap = previous;
            return Err(error);
        }
        manager.set_context_cap_override(cap);
        manager.set_model(&self.provider.model(), self.provider.context_window());
        Ok(manager.token_budget())
    }

    pub(crate) fn refresh_compaction_budget(&self) {
        let compaction = self.registry.compaction();
        match compaction.try_write() {
            Ok(mut manager) => {
                manager.set_model(&self.provider.model(), self.provider.context_window())
            }
            Err(_) => crate::logging::warn(
                "Could not refresh compaction token budget after provider change: compaction manager is busy",
            ),
        }
    }

    /// The context window the server resolves for the active route.
    ///
    /// Sent to clients on `ModelChanged` so a remote panel does not have to
    /// derive it from its own inert provider, which carries no model catalog and
    /// therefore always answers the generic default.
    pub fn provider_context_window(&self) -> usize {
        self.provider.context_window()
    }

    #[cfg(test)]
    pub(crate) async fn compaction_token_budget(&self) -> usize {
        self.registry.compaction().read().await.token_budget()
    }

    pub fn provider_messages(&mut self) -> Vec<Message> {
        self.session.messages_for_provider()
    }

    pub fn set_model(&mut self, model: &str) -> Result<()> {
        self.set_model_from_provider_state_event(
            model,
            crate::provider::ProviderModelSelectionSource::User,
        )
    }

    pub fn set_route_selection(
        &mut self,
        selection: &crate::provider::RouteSelection,
    ) -> Result<()> {
        self.set_route_selection_from_provider_state_event(
            selection,
            crate::provider::ProviderModelSelectionSource::User,
        )
    }

    pub(crate) fn set_route_selection_from_auth(
        &mut self,
        selection: &crate::provider::RouteSelection,
    ) -> Result<()> {
        self.set_route_selection_from_provider_state_event(
            selection,
            crate::provider::ProviderModelSelectionSource::Auth,
        )
    }

    fn set_route_selection_from_provider_state_event(
        &mut self,
        selection: &crate::provider::RouteSelection,
        source: crate::provider::ProviderModelSelectionSource,
    ) -> Result<()> {
        let earlier = self.provider.fork();
        self.provider.set_route_selection(selection)?;
        let resolved_model = self.provider.model();
        self.session.provider_key = Some(selection.runtime_key.stable_id());
        self.session.route_api_method = Some(selection.api_method.clone());
        self.session.model = Some(self.provider_model());
        self.sync_session_reasoning_effort();
        let event = crate::provider::ProviderStateEvent::selected_model(source, resolved_model);
        self.provider_runtime_state.apply(event);
        self.refresh_compaction_budget();
        self.remember_earlier_model(earlier);
        self.persist_session_best_effort("route selection");
        self.log_env_snapshot("set_route_selection");
        Ok(())
    }

    pub(crate) fn set_model_from_auth(&mut self, model: &str) -> Result<()> {
        self.set_model_from_provider_state_event(
            model,
            crate::provider::ProviderModelSelectionSource::Auth,
        )
    }

    fn set_model_from_provider_state_event(
        &mut self,
        model: &str,
        source: crate::provider::ProviderModelSelectionSource,
    ) -> Result<()> {
        let earlier = self.provider.fork();
        crate::provider::set_model_with_auth_refresh(self.provider.as_ref(), model)?;
        let resolved_model = self.provider.model();
        let provider_name = if self
            .provider
            .display_name()
            .eq_ignore_ascii_case(crate::rayu::RAYU_PROVIDER_DISPLAY_NAME)
        {
            crate::rayu::RAYU_PROVIDER_DISPLAY_NAME
        } else {
            self.provider.name()
        };
        self.session.provider_key =
            crate::provider::MultiProvider::session_provider_key_after_model_switch(
                model,
                provider_name,
                self.session.provider_key.as_deref(),
            );
        if let Some(label) = self.provider.oauth_account_label() {
            let method = if self.provider.name().eq_ignore_ascii_case("openai") {
                "openai-oauth"
            } else {
                "claude-oauth"
            };
            self.session.route_api_method = Some(format!("{method}@{label}"));
        } else if self
            .session
            .route_api_method
            .as_deref()
            .is_some_and(|method| rayucode_provider_core::oauth_account_label(method).is_some())
        {
            self.session.route_api_method = None;
        }
        self.session.model = Some(self.provider_model());
        self.sync_session_reasoning_effort();
        let event = crate::provider::ProviderStateEvent::selected_model(source, resolved_model);
        self.provider_runtime_state.apply(event);
        self.refresh_compaction_budget();
        self.remember_earlier_model(earlier);
        self.persist_session_best_effort("model selection");
        self.log_env_snapshot("set_model");
        Ok(())
    }

    pub(crate) fn provider_model_selection_generation(&self) -> u64 {
        self.provider_runtime_state.selection_generation()
    }

    pub(crate) fn user_selected_provider_model_after(&self, generation: u64) -> bool {
        self.provider_runtime_state.user_selected_after(generation)
    }

    /// Mirror the active provider's reasoning effort into both the persisted
    /// session record and the deadlock-free `session_effort` side-table.
    pub(super) fn sync_session_reasoning_effort(&mut self) -> Option<String> {
        let current = self.provider.reasoning_effort();
        self.session.reasoning_effort = current.clone();
        crate::session_effort::record_session_effort(&self.session.id, current.as_deref());
        current
    }

    pub fn restore_reasoning_effort_from_session(&mut self) {
        if let Some(effort) = self.session.reasoning_effort.clone() {
            match self.provider.set_reasoning_effort(&effort) {
                Ok(()) => {
                    self.session.reasoning_effort = self.provider.reasoning_effort();
                }
                Err(e) => {
                    crate::logging::error(&format!(
                        "Failed to restore session reasoning effort '{}': {}",
                        effort, e
                    ));
                }
            }
        } else {
            self.session.reasoning_effort = self.provider.reasoning_effort();
        }
        // Mirror the effort into the deadlock-free side-table so server handlers
        // (e.g. the swarm seed handler) can learn this session's effort without
        // taking the agent lock.
        crate::session_effort::record_session_effort(
            &self.session.id,
            self.session.reasoning_effort.as_deref(),
        );
    }

    pub fn set_reasoning_effort(&mut self, effort: &str) -> Result<Option<String>> {
        self.provider.set_reasoning_effort(effort)?;
        let current = self.sync_session_reasoning_effort();
        self.log_env_snapshot("set_reasoning_effort");
        self.session.save()?;
        Ok(current)
    }

    pub fn set_agent_model_override(&mut self, target: &str, model: Option<String>) -> Result<()> {
        self.session.set_agent_model_override(target, model)?;
        self.session.save_prepared()
    }

    pub fn subagent_model(&self) -> Option<String> {
        self.session.effective_subagent_model()
    }

    pub fn set_subagent_model(&mut self, model: Option<String>) -> Result<()> {
        self.set_agent_model_override("swarm", model)?;
        self.log_env_snapshot("set_subagent_model");
        Ok(())
    }

    pub fn session_provider_key(&self) -> Option<String> {
        self.session.provider_key.clone()
    }

    /// API method/runtime route used to select the active model (e.g.
    /// "openai-api", "claude-oauth", "openai-compatible:nvidia-nim"). Spawned
    /// swarm agents inherit this so they reconstruct the coordinator's exact
    /// auth route instead of falling back to the config default.
    pub fn session_route_api_method(&self) -> Option<String> {
        if let Some(label) = self.provider.oauth_account_label() {
            let method = if self.provider.name().eq_ignore_ascii_case("openai") {
                "openai-oauth"
            } else {
                "claude-oauth"
            };
            return Some(format!("{method}@{label}"));
        }
        self.session.route_api_method.clone()
    }

    /// The credential the active provider will use for the next request, when
    /// the provider distinguishes OAuth (subscription) from API key (cost).
    /// Resolved authoritatively here so remote clients can render billing/usage
    /// without re-deriving it from the provider name.
    pub fn active_resolved_credential(&self) -> Option<rayucode_provider_core::ResolvedCredential> {
        self.provider.active_resolved_credential()
    }

    pub fn set_session_provider_key(&mut self, provider_key: Option<String>) {
        self.session.provider_key = provider_key;
    }

    /// Persist the session immediately, including a fresh one with no
    /// messages, so other processes can load it by id.
    pub fn persist_session_now(&mut self) -> Result<()> {
        self.session.save_prepared()
    }

    /// Bookmark or unbookmark the session, returning the effective label.
    pub fn set_session_saved(
        &mut self,
        saved: bool,
        label: Option<String>,
    ) -> Result<Option<String>> {
        if saved {
            self.session.mark_saved(label);
        } else {
            self.session.unmark_saved();
        }
        self.session.save()?;
        Ok(self.session.save_label.clone())
    }

    pub fn rename_session_title(&mut self, title: Option<String>) -> Result<String> {
        self.session.rename_title(title);
        self.log_env_snapshot("rename_session");
        self.session.save()?;
        Ok(self.session.display_title_or_name().to_string())
    }

    /// Name the chat of a spawned agent after its task, so it can still be
    /// found when the swarm is gone. Chats people started keep their title.
    pub(crate) fn name_worker_chat(&mut self, task_text: &str) {
        if self.session.is_debug
            && self.session.parent_id.is_some()
            && let Some(task) = rayucode_swarm_core::derive_swarm_task_label(task_text)
        {
            self.session.title = Some(task);
        }
    }

    pub fn session_display_title_or_name(&self) -> String {
        self.session.display_title_or_name().to_string()
    }

    pub fn autoreview_enabled(&self) -> Option<bool> {
        self.session.autoreview_enabled
    }

    pub fn set_autoreview_enabled(&mut self, enabled: bool) -> Result<()> {
        self.session.autoreview_enabled = Some(enabled);
        self.log_env_snapshot("set_autoreview_enabled");
        self.session.save()?;
        Ok(())
    }

    pub fn autojudge_enabled(&self) -> Option<bool> {
        self.session.autojudge_enabled
    }

    pub fn set_autojudge_enabled(&mut self, enabled: bool) -> Result<()> {
        self.session.autojudge_enabled = Some(enabled);
        self.log_env_snapshot("set_autojudge_enabled");
        self.session.save()?;
        Ok(())
    }

    /// Set the working directory for this session
    pub fn set_working_dir(&mut self, dir: &str) {
        if self.session.working_dir.as_deref() == Some(dir) {
            return;
        }
        if self.session.original_working_dir.is_none()
            && self
                .session
                .messages
                .iter()
                .any(|message| message.role == Role::User)
        {
            self.session.original_working_dir = self.session.working_dir.clone();
        }
        self.session.working_dir = Some(dir.to_string());
        self.sync_session_tool_policy();
        self.refresh_agents_md_snapshot();
        self.session.refresh_initial_session_context_message();
        if self.memory_enabled && crate::memory::local_auto_recall_enabled() {
            crate::memory::warm_project_graph_async(dir);
        }
        self.log_env_snapshot("working_dir");
    }

    /// Get the working directory for this session
    pub fn working_dir(&self) -> Option<&str> {
        self.session.working_dir.as_deref()
    }

    /// Get the stored messages (for transcript export)
    pub fn messages(&self) -> &[StoredMessage] {
        &self.session.messages
    }
}

#[cfg(test)]
mod reasoning_effort_sync_tests {
    use super::*;
    use async_trait::async_trait;
    use std::sync::Mutex as StdMutex;

    #[derive(Clone)]
    struct SwitchingEffortProvider {
        model: Arc<StdMutex<String>>,
        effort: Arc<StdMutex<Option<String>>>,
    }

    impl SwitchingEffortProvider {
        fn new(model: &str, effort: Option<&str>) -> Self {
            Self {
                model: Arc::new(StdMutex::new(model.to_string())),
                effort: Arc::new(StdMutex::new(effort.map(str::to_string))),
            }
        }

        fn apply_model_transition(&self, model: &str) {
            *self.model.lock().unwrap() = model.to_string();
            let mut effort = self.effort.lock().unwrap();
            match model {
                // Model that does not support reasoning effort clears it.
                "claude-haiku-4-5" | "cursor-model" => *effort = None,
                // Model that clamps `max` down to `high`.
                "gpt-5-pro" => {
                    if effort.as_deref() == Some("max") || effort.as_deref() == Some("low") {
                        *effort = Some("high".to_string());
                    }
                }
                // Model that defaults to `low` when effort was cleared.
                "gpt-5.6-sol" => {
                    if effort.is_none() {
                        *effort = Some("low".to_string());
                    }
                }
                _ => {}
            }
        }
    }

    #[async_trait]
    impl Provider for SwitchingEffortProvider {
        async fn complete(
            &self,
            _: &[Message],
            _: &[ToolDefinition],
            _: &str,
            _: Option<&str>,
        ) -> Result<crate::provider::EventStream> {
            anyhow::bail!("unused in effort sync test")
        }

        fn name(&self) -> &str {
            "openai"
        }

        fn model(&self) -> String {
            self.model.lock().unwrap().clone()
        }

        fn set_model(&self, model: &str) -> Result<()> {
            self.apply_model_transition(model);
            Ok(())
        }

        fn set_route_selection(&self, selection: &crate::provider::RouteSelection) -> Result<()> {
            self.apply_model_transition(&selection.model);
            Ok(())
        }

        fn reasoning_effort(&self) -> Option<String> {
            self.effort.lock().unwrap().clone()
        }

        fn set_reasoning_effort(&self, effort: &str) -> Result<()> {
            *self.effort.lock().unwrap() = Some(effort.to_string());
            Ok(())
        }

        fn fork(&self) -> Arc<dyn Provider> {
            Arc::new(self.clone())
        }
    }

    #[tokio::test]
    async fn agent_new_set_model_and_set_route_selection_sync_reasoning_effort() {
        let _home = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
        let provider: Arc<dyn Provider> =
            Arc::new(SwitchingEffortProvider::new("claude-opus-4-7", Some("low")));
        let registry = Registry::new(provider.clone()).await;
        let mut agent = Agent::new(provider, registry);
        let session_id = agent.session.id.clone();

        // Agent::new seeds session.reasoning_effort and the side-table from the provider.
        assert_eq!(agent.session.reasoning_effort.as_deref(), Some("low"));
        assert_eq!(
            crate::session_effort::session_effort(&session_id).as_deref(),
            Some("low")
        );

        // Prepare session on disk so set_model / set_route_selection persist updates.
        agent.persist_session_now().unwrap();
        agent.set_reasoning_effort("max").unwrap();
        assert_eq!(agent.session.reasoning_effort.as_deref(), Some("max"));
        assert_eq!(
            crate::session_effort::session_effort(&session_id).as_deref(),
            Some("max")
        );
        assert_eq!(
            crate::session::Session::load(&session_id)
                .unwrap()
                .reasoning_effort
                .as_deref(),
            Some("max")
        );

        // Switching via set_model to a model that clamps effort syncs session + disk + side-table.
        agent.set_model("gpt-5-pro").unwrap();
        assert_eq!(agent.session.reasoning_effort.as_deref(), Some("high"));
        assert_eq!(
            crate::session_effort::session_effort(&session_id).as_deref(),
            Some("high")
        );
        assert_eq!(
            crate::session::Session::load(&session_id)
                .unwrap()
                .reasoning_effort
                .as_deref(),
            Some("high")
        );

        // Switching via set_model to a non-effort model clears session + disk + side-table.
        agent.set_model("claude-haiku-4-5").unwrap();
        assert_eq!(agent.session.reasoning_effort, None);
        assert_eq!(crate::session_effort::session_effort(&session_id), None);
        assert_eq!(
            crate::session::Session::load(&session_id)
                .unwrap()
                .reasoning_effort,
            None
        );

        // Switching via set_route_selection restores/syncs effort to session + disk + side-table.
        let sol_route =
            crate::provider::RouteSelection::from_model_route(&crate::provider::ModelRoute {
                model: "gpt-5.6-sol".to_string(),
                provider: "OpenAI".to_string(),
                api_method: "openai-api-key".to_string(),
                available: true,
                presentation: None,
                detail: String::new(),
                usage: None,
                cheapness: None,
                access: None,
            });
        agent.set_route_selection(&sol_route).unwrap();
        assert_eq!(agent.session.reasoning_effort.as_deref(), Some("low"));
        assert_eq!(
            crate::session_effort::session_effort(&session_id).as_deref(),
            Some("low")
        );
        assert_eq!(
            crate::session::Session::load(&session_id)
                .unwrap()
                .reasoning_effort
                .as_deref(),
            Some("low")
        );

        // Switching via set_route_selection to a non-effort route clears effort everywhere.
        let cursor_route =
            crate::provider::RouteSelection::from_model_route(&crate::provider::ModelRoute {
                model: "cursor-model".to_string(),
                provider: "Cursor".to_string(),
                api_method: "cursor".to_string(),
                available: true,
                presentation: None,
                detail: String::new(),
                usage: None,
                cheapness: None,
                access: None,
            });
        agent.set_route_selection(&cursor_route).unwrap();
        assert_eq!(agent.session.reasoning_effort, None);
        assert_eq!(crate::session_effort::session_effort(&session_id), None);
        assert_eq!(
            crate::session::Session::load(&session_id)
                .unwrap()
                .reasoning_effort,
            None
        );

        crate::session_effort::forget_session_effort(&session_id);
    }
}
