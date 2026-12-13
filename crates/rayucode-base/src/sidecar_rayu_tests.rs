use super::Sidecar;
use async_trait::async_trait;
use std::sync::Arc;

struct RayuStubProvider {
    model: std::sync::Mutex<String>,
    reply: String,
}

#[async_trait]
impl crate::provider::Provider for RayuStubProvider {
    async fn complete(
        &self,
        _messages: &[crate::message::Message],
        _tools: &[crate::message::ToolDefinition],
        _system: &str,
        _resume_session_id: Option<&str>,
    ) -> anyhow::Result<crate::provider::EventStream> {
        let reply = self.reply.clone();
        Ok(Box::pin(futures::stream::iter(vec![
            Ok(crate::message::StreamEvent::TextDelta(reply)),
            Ok(crate::message::StreamEvent::MessageEnd {
                stop_reason: Some("end_turn".to_string()),
            }),
        ])))
    }

    fn name(&self) -> &'static str {
        "rayu"
    }

    fn model(&self) -> String {
        self.model
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    fn set_model(&self, model: &str) -> anyhow::Result<()> {
        *self
            .model
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = model.to_string();
        Ok(())
    }

    fn fork(&self) -> Arc<dyn crate::provider::Provider> {
        Arc::new(Self {
            model: std::sync::Mutex::new(self.model()),
            reply: self.reply.clone(),
        })
    }
}

#[test]
fn rayu_only_sidecar_ignores_third_party_credentials_and_blocks_direct_backends() {
    let _guard = crate::storage::lock_test_env();
    let _rayu_only = crate::rayu::scoped_other_providers_enabled_for_tests(false);
    let temp = tempfile::TempDir::new().expect("create temp rayu home");
    let prev_home = std::env::var_os("RAYU_HOME");
    let prev_openai = std::env::var_os("OPENAI_API_KEY");
    let prev_anthropic = std::env::var_os("ANTHROPIC_API_KEY");
    crate::env::set_var("RAYU_HOME", temp.path());
    crate::env::set_var("OPENAI_API_KEY", "sk-ambient-openai-key");
    crate::env::set_var("ANTHROPIC_API_KEY", "sk-ant-ambient-anthropic-key");

    crate::provider::set_active_provider(Arc::new(RayuStubProvider {
        model: std::sync::Mutex::new("rayu-default-model".to_string()),
        reply: "rayu-sidecar-ok".to_string(),
    }));

    let auto = Sidecar::with_configured_model(None);
    assert_eq!(auto.backend_name(), "provider");
    assert_eq!(auto.model_name(), "rayu-default-model");

    // Even if config.agents.memory_model mentions a Claude/OpenAI model id,
    // Rayu-only builds must stay on the active Rayu provider fork.
    let configured = Sidecar::with_configured_model(Some("claude-haiku-4-5".to_string()));
    assert_eq!(configured.backend_name(), "provider");
    assert_eq!(configured.model_name(), "claude-haiku-4-5");

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let reply = rt
        .block_on(auto.complete("sys", "user"))
        .expect("rayu provider sidecar should succeed");
    assert_eq!(reply, "rayu-sidecar-ok");

    let claude_err = rt
        .block_on(Sidecar::with_claude_model("claude-haiku-4-5").complete("sys", "user"))
        .expect_err("direct Claude sidecar must fail when other providers are disabled");
    assert!(
        claude_err
            .to_string()
            .contains(crate::rayu::other_providers_disabled_message()),
        "unexpected error: {claude_err}"
    );

    let openai_err = rt
        .block_on(Sidecar::with_openai_model("gpt-5.4", None).complete("sys", "user"))
        .expect_err("direct OpenAI sidecar must fail when other providers are disabled");
    assert!(
        openai_err
            .to_string()
            .contains(crate::rayu::other_providers_disabled_message()),
        "unexpected error: {openai_err}"
    );

    match prev_home {
        Some(v) => crate::env::set_var("RAYU_HOME", v),
        None => crate::env::remove_var("RAYU_HOME"),
    }
    match prev_openai {
        Some(v) => crate::env::set_var("OPENAI_API_KEY", v),
        None => crate::env::remove_var("OPENAI_API_KEY"),
    }
    match prev_anthropic {
        Some(v) => crate::env::set_var("ANTHROPIC_API_KEY", v),
        None => crate::env::remove_var("ANTHROPIC_API_KEY"),
    }
}
