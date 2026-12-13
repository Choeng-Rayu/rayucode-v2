use super::*;

pub(super) struct StubOpenRouterRuntime {
    provider_label: String,
    api_method: String,
    supports_routing: bool,
    direct_route: Option<(String, String, String)>,
    api_base: Option<String>,
    model: std::sync::RwLock<String>,
    preferred_provider: std::sync::RwLock<Option<String>>,
    reasoning_effort: std::sync::RwLock<Option<String>>,
    models: Vec<String>,
}

impl StubOpenRouterRuntime {
    fn from_compatible_profile(profile: crate::provider_catalog::OpenAiCompatibleProfile) -> Self {
        let resolved = crate::provider_catalog::resolve_openai_compatible_profile(profile);
        let default_model = resolved
            .default_model
            .clone()
            .unwrap_or_else(|| "default-model".to_string());
        let mut models = crate::provider_catalog::openai_compatible_profile_static_models(profile);
        if !models.contains(&default_model) {
            models.insert(0, default_model.clone());
        }
        let api_method = format!("openai-compatible:{}", resolved.id);
        Self {
            provider_label: resolved.display_name.clone(),
            api_method: api_method.clone(),
            supports_routing: false,
            direct_route: Some((resolved.display_name, api_method, String::new())),
            api_base: Some(resolved.api_base),
            model: std::sync::RwLock::new(default_model),
            preferred_provider: std::sync::RwLock::new(None),
            reasoning_effort: std::sync::RwLock::new(None),
            models,
        }
    }

    fn real_openrouter(initial_model: String) -> Self {
        let mut models = vec![
            "openrouter/auto".to_string(),
            "openrouter/owl-alpha".to_string(),
        ];
        if !models.contains(&initial_model) {
            models.insert(0, initial_model.clone());
        }
        Self {
            provider_label: "OpenRouter".to_string(),
            api_method: "openrouter".to_string(),
            supports_routing: true,
            direct_route: None,
            api_base: Some("https://openrouter.ai/api/v1".to_string()),
            model: std::sync::RwLock::new(initial_model),
            preferred_provider: std::sync::RwLock::new(None),
            reasoning_effort: std::sync::RwLock::new(None),
            models,
        }
    }

    pub(super) fn from_spec(spec: external::OpenRouterRuntimeSpec) -> anyhow::Result<Self> {
        match spec {
            external::OpenRouterRuntimeSpec::OpenRouterApiKey => {
                if crate::provider_catalog::load_api_key_from_env_or_config(
                    "OPENROUTER_API_KEY",
                    "openrouter.env",
                )
                .is_none()
                {
                    anyhow::bail!("OPENROUTER_API_KEY is not configured");
                }
                Ok(Self::real_openrouter("openrouter/auto".to_string()))
            }
            external::OpenRouterRuntimeSpec::CompatibleProfile(profile) => {
                Ok(Self::from_compatible_profile(profile))
            }
            external::OpenRouterRuntimeSpec::NamedProfile { name, config } => {
                let default_model = config
                    .default_model
                    .clone()
                    .or_else(|| config.models.first().map(|m| m.id.clone()))
                    .unwrap_or_else(|| "default-model".to_string());
                let mut models: Vec<String> = config.models.iter().map(|m| m.id.clone()).collect();
                if !models.contains(&default_model) {
                    models.insert(0, default_model.clone());
                }
                let api_method = format!("openai-compatible:{name}");
                Ok(Self {
                    provider_label: name.clone(),
                    api_method: api_method.clone(),
                    supports_routing: false,
                    direct_route: Some((name, api_method, String::new())),
                    api_base: Some(config.base_url),
                    model: std::sync::RwLock::new(default_model),
                    preferred_provider: std::sync::RwLock::new(None),
                    reasoning_effort: std::sync::RwLock::new(None),
                    models,
                })
            }
            external::OpenRouterRuntimeSpec::Default => {
                let env_namespace = std::env::var("RAYU_OPENROUTER_CACHE_NAMESPACE")
                    .ok()
                    .map(|v| v.trim().to_string())
                    .filter(|v| !v.is_empty());
                if let Some(ns) = env_namespace.as_deref()
                    && let Some(profile) =
                        crate::provider_catalog::openai_compatible_profile_by_id(ns)
                {
                    return Ok(Self::from_compatible_profile(profile));
                }

                let env_api_base = std::env::var("RAYU_OPENROUTER_API_BASE")
                    .ok()
                    .map(|v| v.trim().to_string())
                    .filter(|v| !v.is_empty());
                let provider_features_off = std::env::var("RAYU_OPENROUTER_PROVIDER_FEATURES")
                    .ok()
                    .is_some_and(|v| matches!(v.trim(), "0" | "false" | "FALSE"));

                if env_api_base
                    .as_deref()
                    .is_some_and(|base| !base.contains("openrouter.ai"))
                    || provider_features_off
                {
                    let initial_model = std::env::var("RAYU_OPENROUTER_MODEL")
                        .ok()
                        .filter(|m| !m.trim().is_empty())
                        .unwrap_or_else(|| "default-model".to_string());
                    let label = env_namespace
                        .clone()
                        .unwrap_or_else(|| "OpenAI-compatible".to_string());
                    let api_method = env_namespace
                        .map(|ns| format!("openai-compatible:{ns}"))
                        .unwrap_or_else(|| "openai-compatible".to_string());
                    return Ok(Self {
                        provider_label: label.clone(),
                        api_method: api_method.clone(),
                        supports_routing: false,
                        direct_route: Some((label, api_method, String::new())),
                        api_base: env_api_base,
                        model: std::sync::RwLock::new(initial_model.clone()),
                        preferred_provider: std::sync::RwLock::new(None),
                        reasoning_effort: std::sync::RwLock::new(None),
                        models: vec![initial_model],
                    });
                }

                if crate::provider_catalog::load_api_key_from_env_or_config(
                    "OPENROUTER_API_KEY",
                    "openrouter.env",
                )
                .is_some()
                {
                    let initial_model = std::env::var("RAYU_OPENROUTER_MODEL")
                        .ok()
                        .filter(|m| !m.trim().is_empty())
                        .unwrap_or_else(|| "openrouter/auto".to_string());
                    return Ok(Self::real_openrouter(initial_model));
                }

                for profile in crate::provider_catalog::openai_compatible_profiles() {
                    if profile.requires_api_key
                        && crate::provider_catalog::load_api_key_from_env_or_config(
                            profile.api_key_env,
                            profile.env_file,
                        )
                        .is_some()
                    {
                        return Ok(Self::from_compatible_profile(*profile));
                    }
                }

                let initial_model = std::env::var("RAYU_OPENROUTER_MODEL")
                    .ok()
                    .filter(|m| !m.trim().is_empty())
                    .unwrap_or_else(|| "openrouter/auto".to_string());
                Ok(Self::real_openrouter(initial_model))
            }
        }
    }
}

#[async_trait::async_trait]
impl Provider for StubOpenRouterRuntime {
    async fn complete(
        &self,
        messages: &[Message],
        _tools: &[ToolDefinition],
        _system: &str,
        _resume_session_id: Option<&str>,
    ) -> anyhow::Result<EventStream> {
        let Some(base) = self.api_base.as_deref() else {
            anyhow::bail!("stub openrouter runtime has no base URL");
        };
        let url = format!("{}/chat/completions", base.trim_end_matches('/'));
        let user_text = messages
            .iter()
            .flat_map(|m| m.content.iter())
            .find_map(|b| match b {
                crate::message::ContentBlock::Text { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .unwrap_or("hello");
        let payload = serde_json::json!({
            "model": self.model(),
            "stream": true,
            "stream_options": { "include_usage": true },
            "messages": [{ "role": "user", "content": user_text }],
        });
        let response = crate::provider::shared_http_client()
            .post(&url)
            .json(&payload)
            .send()
            .await?;
        let _ = response.bytes().await;
        Ok(Box::pin(futures::stream::iter(vec![Ok(
            crate::message::StreamEvent::MessageEnd {
                stop_reason: Some("stop".to_string()),
            },
        )])))
    }
    fn name(&self) -> &'static str {
        "openrouter"
    }
    fn display_name(&self) -> String {
        self.provider_label.clone()
    }
    fn supports_provider_routing_features(&self) -> bool {
        self.supports_routing
    }
    fn direct_openai_compatible_route_parts(&self) -> Option<(String, String, String)> {
        self.direct_route.clone()
    }
    fn preferred_provider(&self) -> Option<String> {
        self.preferred_provider
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }
    fn explicit_provider_pin_for_current_model(&self) -> Option<String> {
        self.preferred_provider()
    }
    fn model(&self) -> String {
        self.model
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }
    fn set_model(&self, model: &str) -> anyhow::Result<()> {
        let trimmed = model.trim();
        if trimmed.is_empty() {
            anyhow::bail!("{} model cannot be empty", self.provider_label);
        }
        if self.supports_routing {
            let (parsed_model, parsed_pin) = openrouter::parse_model_spec(trimmed);
            *self
                .model
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = parsed_model;
            *self
                .preferred_provider
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = parsed_pin.map(|p| p.name);
        } else {
            *self
                .model
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = trimmed.to_string();
        }
        Ok(())
    }
    fn available_efforts(&self) -> Vec<&'static str> {
        if self.api_method == "openai-compatible:deepseek" {
            rayucode_provider_core::DEEPSEEK_SELECTABLE_EFFORTS.to_vec()
        } else {
            Vec::new()
        }
    }
    fn reasoning_effort(&self) -> Option<String> {
        self.reasoning_effort
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }
    fn set_reasoning_effort(&self, effort: &str) -> anyhow::Result<()> {
        if self.available_efforts().is_empty() {
            anyhow::bail!("This provider does not support reasoning effort");
        }
        *self
            .reasoning_effort
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(effort.to_string());
        Ok(())
    }
    fn available_models_display(&self) -> Vec<String> {
        let current = self.model();
        let mut out = self.models.clone();
        if !out.contains(&current) {
            out.insert(0, current);
        }
        out
    }
    fn model_routes(&self) -> Vec<ModelRoute> {
        self.available_models_display()
            .into_iter()
            .map(|model| ModelRoute {
                model,
                provider: self.provider_label.clone(),
                api_method: self.api_method.clone(),
                available: true,
                presentation: None,
                detail: String::new(),
                usage: None,
                cheapness: None,
                access: None,
            })
            .collect()
    }
    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(Self {
            provider_label: self.provider_label.clone(),
            api_method: self.api_method.clone(),
            supports_routing: self.supports_routing,
            direct_route: self.direct_route.clone(),
            api_base: self.api_base.clone(),
            model: std::sync::RwLock::new(self.model()),
            preferred_provider: std::sync::RwLock::new(self.preferred_provider()),
            reasoning_effort: std::sync::RwLock::new(self.reasoning_effort()),
            models: self.models.clone(),
        })
    }
}

static TEST_STANDARD_OPENROUTER_REFRESH_ATTEMPTED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

pub(super) fn reset_test_openrouter_refresh_tracker() {
    TEST_STANDARD_OPENROUTER_REFRESH_ATTEMPTED.store(false, std::sync::atomic::Ordering::SeqCst);
}

pub(super) fn test_maybe_schedule_standard_openrouter_refresh(_context: &'static str) -> bool {
    if crate::provider_catalog::load_env_value_from_env_or_config(
        "OPENROUTER_API_KEY",
        "openrouter.env",
    )
    .is_none()
    {
        return false;
    }
    if let Some(cache) = openrouter::load_disk_cache_entry_for_namespace("openrouter")
        && !cache.models.is_empty()
    {
        return false;
    }
    !TEST_STANDARD_OPENROUTER_REFRESH_ATTEMPTED.swap(true, std::sync::atomic::Ordering::SeqCst)
}
