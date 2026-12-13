//! Disconnected AWS Bedrock compatibility shim.
//!
//! The AWS Bedrock provider crate (`rayucode-provider-bedrock`) has been moved
//! to `crates/un-use-provider/` and disconnected from the Rayu-only build. This
//! module keeps the shared env/model constants and a lightweight stub type so
//! existing references in `rayucode-base`, `rayucode-app-core`, `rayucode-tui`,
//! and CLI continue to compile cleanly without pulling in the AWS SDK stack.

use crate::message::{Message, ToolDefinition};
use crate::provider::{EventStream, ModelRoute, Provider};
use anyhow::Result;
use async_trait::async_trait;
use std::sync::{Arc, RwLock};

pub const ENV_FILE: &str = "bedrock.env";
pub const API_KEY_ENV: &str = "AWS_BEARER_TOKEN_BEDROCK";
pub const REGION_ENV: &str = "RAYU_BEDROCK_REGION";

const DEFAULT_MODEL: &str = "anthropic.claude-opus-5-5";

pub struct BedrockProvider {
    model: Arc<RwLock<String>>,
}

impl Default for BedrockProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl BedrockProvider {
    pub const PLACEHOLDER_DEFAULT_MODEL: &'static str = DEFAULT_MODEL;

    pub fn new() -> Self {
        Self {
            model: Arc::new(RwLock::new(DEFAULT_MODEL.to_string())),
        }
    }

    pub fn has_credentials() -> bool {
        false
    }

    pub fn configured_bearer_token() -> Option<String> {
        None
    }

    pub fn has_catalog(&self) -> bool {
        false
    }

    pub fn replace_placeholder_default_model(&self, _model: &str) -> bool {
        false
    }

    fn normalize_model_id(raw: &str) -> &str {
        let trimmed = raw.trim();
        for prefix in ["us.", "eu.", "apac.", "global."] {
            if let Some(rest) = trimmed.strip_prefix(prefix) {
                return rest;
            }
        }
        trimmed
    }

    pub fn is_bedrock_model_id(model: &str) -> bool {
        let trimmed = model.trim();
        if trimmed.is_empty() {
            return false;
        }
        if trimmed.starts_with("arn:aws:bedrock:") {
            return true;
        }
        let id = Self::normalize_model_id(trimmed).to_ascii_lowercase();
        id.starts_with("anthropic.")
            || id.starts_with("amazon.")
            || id.starts_with("cohere.")
            || id.starts_with("ai21.")
            || id.starts_with("meta.")
            || id.starts_with("mistral.")
            || id.starts_with("stability.")
            || id.starts_with("writer.")
            || id.starts_with("deepseek.")
            || id.starts_with("openai.")
            || id.starts_with("qwen.")
            || id.starts_with("moonshot.")
            || id.starts_with("moonshotai.")
            || id.starts_with("minimax.")
            || id.starts_with("zai.")
            || id.starts_with("google.")
            || id.starts_with("nvidia.")
    }

    pub fn model_supports_tools(model: &str) -> bool {
        let id = Self::normalize_model_id(model).to_ascii_lowercase();
        id == DEFAULT_MODEL
            || id.contains("claude-opus-4")
            || id.contains("claude-sonnet-4")
            || id.contains("claude-3-7-sonnet")
            || id.contains("claude-3-5-sonnet")
            || id.contains("claude-3-5-haiku")
            || id.contains("claude-3-haiku")
            || id.contains("amazon.nova-pro")
            || id.contains("amazon.nova-2-lite")
            || id.contains("amazon.nova-lite")
            || id.contains("amazon.nova-micro")
    }
}

#[async_trait]
impl Provider for BedrockProvider {
    async fn complete(
        &self,
        _messages: &[Message],
        _tools: &[ToolDefinition],
        _system: &str,
        _resume_session_id: Option<&str>,
    ) -> Result<EventStream> {
        anyhow::bail!("{}", crate::rayu::other_providers_disabled_message())
    }

    fn name(&self) -> &'static str {
        "bedrock"
    }

    fn model(&self) -> String {
        self.model
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    fn set_model(&self, model: &str) -> Result<()> {
        let trimmed = model.trim();
        if trimmed.is_empty() {
            anyhow::bail!("Bedrock model cannot be empty");
        }
        *self
            .model
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = trimmed.to_string();
        Ok(())
    }

    fn available_models(&self) -> Vec<&'static str> {
        Vec::new()
    }

    fn model_routes(&self) -> Vec<ModelRoute> {
        Vec::new()
    }

    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(Self {
            model: Arc::new(RwLock::new(self.model())),
        })
    }
}
