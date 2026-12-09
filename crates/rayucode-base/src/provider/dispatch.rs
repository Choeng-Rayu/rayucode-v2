use super::*;

#[derive(Clone, Copy)]
pub(super) enum CompletionMode<'a> {
    Unified {
        system: &'a str,
    },
    Split {
        system_static: &'a str,
        system_dynamic: &'a str,
    },
}

impl CompletionMode<'_> {
    pub(super) fn log_suffix(self) -> &'static str {
        match self {
            CompletionMode::Unified { .. } => "",
            CompletionMode::Split { .. } => " (split)",
        }
    }

    pub(super) fn switch_log_prefix(self) -> &'static str {
        match self {
            CompletionMode::Unified { .. } => "Auto-fallback",
            CompletionMode::Split { .. } => "Auto-fallback (split)",
        }
    }
}

impl MultiProvider {
    pub(super) fn estimate_request_input(
        messages: &[Message],
        tools: &[ToolDefinition],
        mode: CompletionMode<'_>,
    ) -> (usize, usize) {
        let mut chars = serde_json::to_string(messages)
            .map(|value| value.len())
            .unwrap_or(0)
            + serde_json::to_string(tools)
                .map(|value| value.len())
                .unwrap_or(0);
        match mode {
            CompletionMode::Unified { system } => {
                chars += system.len();
            }
            CompletionMode::Split {
                system_static,
                system_dynamic,
            } => {
                chars += system_static.len() + system_dynamic.len();
            }
        }
        let tokens = chars / 4;
        (chars, tokens)
    }

    pub(super) async fn complete_on_provider(
        &self,
        provider: ActiveProvider,
        messages: &[Message],
        tools: &[ToolDefinition],
        system: &str,
        resume_session_id: Option<&str>,
    ) -> Result<EventStream> {
        if !crate::rayu::other_providers_enabled() {
            self.reconcile_auth_if_provider_missing(ActiveProvider::OpenRouter);
            if let Some(rayu) = ProviderRegistry::new(self).compatible_profile(RAYU_PROFILE_ID) {
                self.bind_provider_session(rayu.as_ref());
                return rayu
                    .complete(messages, tools, system, resume_session_id)
                    .await;
            }
            return Err(anyhow::anyhow!(
                "{}",
                crate::rayu::auth_gate_error_message()
            ));
        }
        self.reconcile_auth_if_provider_missing(provider);
        match provider {
            ActiveProvider::Claude => {
                if let Some(anthropic) = self.anthropic_provider() {
                    self.bind_provider_session(anthropic.as_ref());
                    anthropic
                        .complete(messages, tools, system, resume_session_id)
                        .await
                } else {
                    Err(anyhow::anyhow!(
                        "Claude credentials not available. Run `rayu login --provider claude` to log in."
                    ))
                }
            }
            ActiveProvider::OpenAI => {
                if let Some(openai) = self.openai_provider() {
                    self.bind_provider_session(openai.as_ref());
                    openai
                        .complete(messages, tools, system, resume_session_id)
                        .await
                } else {
                    Err(anyhow::anyhow!(
                        "OpenAI credentials not available. Run `rayu login --provider openai` to log in."
                    ))
                }
            }
            ActiveProvider::Copilot => {
                let copilot = self
                    .copilot_api
                    .read()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .clone();
                if let Some(copilot) = copilot {
                    self.bind_provider_session(copilot.as_ref());
                    copilot
                        .complete(messages, tools, system, resume_session_id)
                        .await
                } else {
                    Err(anyhow::anyhow!(
                        "GitHub Copilot is not available. Run `rayu login --provider copilot`."
                    ))
                }
            }
            ActiveProvider::Antigravity => {
                let antigravity = self.antigravity_provider();
                if let Some(antigravity) = antigravity {
                    self.bind_provider_session(antigravity.as_ref());
                    antigravity
                        .complete(messages, tools, system, resume_session_id)
                        .await
                } else {
                    Err(anyhow::anyhow!(
                        "Antigravity is not available. Run `rayu login --provider antigravity`."
                    ))
                }
            }
            ActiveProvider::Gemini => {
                let gemini = self
                    .gemini
                    .read()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .clone();
                if let Some(gemini) = gemini {
                    self.bind_provider_session(gemini.as_ref());
                    gemini
                        .complete(messages, tools, system, resume_session_id)
                        .await
                } else {
                    Err(anyhow::anyhow!(
                        "Gemini is not available. Run `rayu login --provider gemini`."
                    ))
                }
            }
            ActiveProvider::Cursor => {
                let cursor = self
                    .cursor
                    .read()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .clone();
                if let Some(cursor) = cursor {
                    self.bind_provider_session(cursor.as_ref());
                    cursor
                        .complete(messages, tools, system, resume_session_id)
                        .await
                } else {
                    Err(anyhow::anyhow!(
                        "Cursor is not available. Run `rayu login --provider cursor`."
                    ))
                }
            }
            ActiveProvider::Bedrock => {
                if let Some(bedrock) = self.bedrock_provider() {
                    self.bind_provider_session(bedrock.as_ref());
                    bedrock
                        .complete(messages, tools, system, resume_session_id)
                        .await
                } else {
                    Err(anyhow::anyhow!(
                        "AWS Bedrock is not available. Configure AWS credentials and region, or set AWS_PROFILE/AWS_REGION."
                    ))
                }
            }
            ActiveProvider::OpenRouter => {
                let openrouter = self.active_openrouter_execution_provider();
                if let Some(openrouter) = openrouter {
                    self.bind_provider_session(openrouter.as_ref());
                    openrouter
                        .complete(messages, tools, system, resume_session_id)
                        .await
                } else {
                    Err(anyhow::anyhow!(
                        "OpenRouter credentials not available. Set OPENROUTER_API_KEY environment variable."
                    ))
                }
            }
        }
    }

    pub(super) async fn complete_split_on_provider(
        &self,
        provider: ActiveProvider,
        messages: &[Message],
        tools: &[ToolDefinition],
        system_static: &str,
        system_dynamic: &str,
        resume_session_id: Option<&str>,
    ) -> Result<EventStream> {
        if !crate::rayu::other_providers_enabled() {
            self.reconcile_auth_if_provider_missing(ActiveProvider::OpenRouter);
            if let Some(rayu) = ProviderRegistry::new(self).compatible_profile(RAYU_PROFILE_ID) {
                self.bind_provider_session(rayu.as_ref());
                return rayu
                    .complete_split(
                        messages,
                        tools,
                        system_static,
                        system_dynamic,
                        resume_session_id,
                    )
                    .await;
            }
            return Err(anyhow::anyhow!(
                "{}",
                crate::rayu::auth_gate_error_message()
            ));
        }
        self.reconcile_auth_if_provider_missing(provider);
        match provider {
            ActiveProvider::Claude => {
                if let Some(anthropic) = self.anthropic_provider() {
                    self.bind_provider_session(anthropic.as_ref());
                    anthropic
                        .complete_split(
                            messages,
                            tools,
                            system_static,
                            system_dynamic,
                            resume_session_id,
                        )
                        .await
                } else {
                    Err(anyhow::anyhow!(
                        "Claude credentials not available. Run `rayu login --provider claude` to log in."
                    ))
                }
            }
            ActiveProvider::OpenAI => {
                if let Some(openai) = self.openai_provider() {
                    self.bind_provider_session(openai.as_ref());
                    openai
                        .complete_split(
                            messages,
                            tools,
                            system_static,
                            system_dynamic,
                            resume_session_id,
                        )
                        .await
                } else {
                    Err(anyhow::anyhow!(
                        "OpenAI credentials not available. Run `rayu login --provider openai` to log in."
                    ))
                }
            }
            ActiveProvider::Copilot => {
                let copilot = self
                    .copilot_api
                    .read()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .clone();
                if let Some(copilot) = copilot {
                    self.bind_provider_session(copilot.as_ref());
                    copilot
                        .complete_split(
                            messages,
                            tools,
                            system_static,
                            system_dynamic,
                            resume_session_id,
                        )
                        .await
                } else {
                    Err(anyhow::anyhow!(
                        "GitHub Copilot is not available. Run `rayu login --provider copilot`."
                    ))
                }
            }
            ActiveProvider::Antigravity => {
                let antigravity = self.antigravity_provider();
                if let Some(antigravity) = antigravity {
                    self.bind_provider_session(antigravity.as_ref());
                    antigravity
                        .complete_split(
                            messages,
                            tools,
                            system_static,
                            system_dynamic,
                            resume_session_id,
                        )
                        .await
                } else {
                    Err(anyhow::anyhow!(
                        "Antigravity is not available. Run `rayu login --provider antigravity`."
                    ))
                }
            }
            ActiveProvider::Gemini => {
                let gemini = self
                    .gemini
                    .read()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .clone();
                if let Some(gemini) = gemini {
                    self.bind_provider_session(gemini.as_ref());
                    gemini
                        .complete_split(
                            messages,
                            tools,
                            system_static,
                            system_dynamic,
                            resume_session_id,
                        )
                        .await
                } else {
                    Err(anyhow::anyhow!(
                        "Gemini is not available. Run `rayu login --provider gemini`."
                    ))
                }
            }
            ActiveProvider::Cursor => {
                let cursor = self
                    .cursor
                    .read()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .clone();
                if let Some(cursor) = cursor {
                    self.bind_provider_session(cursor.as_ref());
                    cursor
                        .complete_split(
                            messages,
                            tools,
                            system_static,
                            system_dynamic,
                            resume_session_id,
                        )
                        .await
                } else {
                    Err(anyhow::anyhow!(
                        "Cursor is not available. Run `rayu login --provider cursor`."
                    ))
                }
            }
            ActiveProvider::Bedrock => {
                if let Some(bedrock) = self.bedrock_provider() {
                    self.bind_provider_session(bedrock.as_ref());
                    bedrock
                        .complete_split(
                            messages,
                            tools,
                            system_static,
                            system_dynamic,
                            resume_session_id,
                        )
                        .await
                } else {
                    Err(anyhow::anyhow!(
                        "AWS Bedrock is not available. Configure AWS credentials and region, or set AWS_PROFILE/AWS_REGION."
                    ))
                }
            }
            ActiveProvider::OpenRouter => {
                let openrouter = self.active_openrouter_execution_provider();
                if let Some(openrouter) = openrouter {
                    self.bind_provider_session(openrouter.as_ref());
                    openrouter
                        .complete_split(
                            messages,
                            tools,
                            system_static,
                            system_dynamic,
                            resume_session_id,
                        )
                        .await
                } else {
                    Err(anyhow::anyhow!(
                        "OpenRouter credentials not available. Set OPENROUTER_API_KEY environment variable."
                    ))
                }
            }
        }
    }
}
