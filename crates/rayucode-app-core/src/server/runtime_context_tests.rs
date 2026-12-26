#![cfg_attr(test, allow(clippy::await_holding_lock))]

use super::*;
use crate::context_usage::PartId;
use crate::message::{ContentBlock, Message, Role, ToolDefinition};
use crate::provider::{EventStream, Provider};
use crate::session::StoredTokenUsage;

/// A model with this name and window. Counting must never ask the AI. Only the
/// model list knows from when on `nova-9` costs more.
struct Model(&'static str, usize);

#[async_trait::async_trait]
impl Provider for Model {
    async fn complete(
        &self,
        _: &[Message],
        _: &[ToolDefinition],
        _: &str,
        _: Option<&str>,
    ) -> Result<EventStream> {
        bail!("counting the context must not ask the AI")
    }
    fn name(&self) -> &str {
        "rayu"
    }
    fn model(&self) -> String {
        self.0.into()
    }
    fn context_window(&self) -> usize {
        self.1
    }
    fn price_step_tokens(&self) -> Option<usize> {
        (self.0 == "nova-9").then_some(200_000)
    }
    fn supports_compaction(&self) -> bool {
        true
    }
    fn uses_rayu_compaction(&self) -> bool {
        true
    }
    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(Self(self.0, self.1))
    }
}

struct Home(
    Option<std::ffi::OsString>,
    #[expect(dead_code)] tempfile::TempDir,
);

impl Home {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let before = std::env::var_os("RAYU_HOME");
        crate::env::set_var("RAYU_HOME", dir.path());
        Config::invalidate_cache();
        Self(before, dir)
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        match &self.0 {
            Some(home) => crate::env::set_var("RAYU_HOME", home),
            None => crate::env::remove_var("RAYU_HOME"),
        }
        Config::invalidate_cache();
    }
}

/// A chat whose last request had `tokens` tokens.
fn chat(model: Model, tokens: u64) -> Agent {
    let window = model.1;
    let mut agent = Agent::new(Arc::new(model), crate::tool::Registry::empty());
    agent.add_message(
        Role::User,
        vec![ContentBlock::Text {
            text: "secret words of the user".into(),
            cache_control: None,
        }],
    );
    agent.add_message_ext(
        Role::Assistant,
        vec![],
        None,
        StoredTokenUsage::from_report(tokens, Some(tokens), Some(1), None, None, None),
    );
    crate::session_telemetry::save_context(
        agent.session_for_split(),
        tokens,
        Some(window),
        "rayu",
        None,
        None,
    );
    agent
}

fn usage(data: &Value) -> ContextUsage {
    serde_json::from_value(data["context_usage"].clone()).unwrap()
}

async fn run(agent: &mut Agent, command: RuntimeCommand, args: &[&str]) -> Result<(Value, String)> {
    let args: Vec<_> = args.iter().map(|arg| arg.to_string()).collect();
    execute_with(agent, command, &args).await
}

#[tokio::test]
async fn context_tells_the_size_that_the_provider_counted() {
    let _lock = crate::storage::lock_test_env();
    let _home = Home::new();
    let mut agent = chat(Model("gpt-6.3-astra", 1_050_000), 55_000);
    let (data, report) = run(&mut agent, RuntimeCommand::Context, &["usage"])
        .await
        .unwrap();
    let light = usage(&data);
    assert_eq!((light.used, light.measured), (55_000, true));
    assert_eq!(light.auto_compact.as_ref().unwrap().at, 245_000);
    assert!(
        report.starts_with("Context: 55k of 1.05M tokens · 5% used"),
        "{report}"
    );
    assert!(!data.to_string().contains("secret words"), "only sizes");

    // Older apps read these, and need no prompt either.
    assert_eq!(data["token_breakdown"]["total_used"], 55_000);
    let (full, _) = run(&mut agent, RuntimeCommand::Context, &[]).await.unwrap();
    assert!(full.to_string().contains("secret words"));
    assert_eq!(full["token_breakdown"], data["token_breakdown"]);
    assert!(
        run(&mut agent, RuntimeCommand::Context, &["nonsense"])
            .await
            .is_err()
    );
}

#[tokio::test]
async fn a_size_is_kept_for_its_model_only() {
    let _lock = crate::storage::lock_test_env();
    let _home = Home::new();
    let mut gpt = chat(Model("gpt-6.3-astra", 1_050_000), 320_000);
    let mut opus = chat(Model("claude-opus-5.5", 1_000_000), 320_000);
    let auto = RuntimeCommand::Autocompact;

    let (_, text) = run(&mut gpt, auto, &[]).await.unwrap();
    assert!(
        text.contains(
            "at 245k of 1.05M tokens (23%), the automatic size, because above 272k this model costs more."
        ),
        "{text}"
    );
    assert!(text.contains("compacted with the next message"), "{text}");

    let (data, text) = run(&mut gpt, auto, &["600k"]).await.unwrap();
    assert!(
        text.contains("at 600k of 1.05M tokens (57%). Saved for all"),
        "{text}"
    );
    assert!(text.contains("Above 272k this model costs more."), "{text}");
    assert!(text.ends_with("This chat has 320k now."), "{text}");
    let live = usage(&data).auto_compact.unwrap();
    assert_eq!(
        (live.at, live.chosen, live.automatic),
        (600_000, true, 245_000)
    );

    let (data, _) = run(&mut opus, auto, &[]).await.unwrap();
    assert_eq!(usage(&data).auto_compact.unwrap().at, 400_000);

    let (_, text) = run(&mut opus, auto, &["1M"]).await.unwrap();
    assert!(
        text.contains("at 850k") && text.contains("the most for this model"),
        "{text}"
    );
    let (_, text) = run(&mut opus, auto, &["auto"]).await.unwrap();
    assert!(
        text.contains("at 400k of 1M tokens (40%), the automatic size again."),
        "{text}"
    );
    assert_eq!(Config::load().compaction.models.len(), 1);

    for wrong in ["big", "10k", "300k please"] {
        assert!(run(&mut opus, auto, &[wrong]).await.is_err(), "{wrong}");
    }
}

#[tokio::test]
async fn a_model_costs_more_from_where_the_model_list_says() {
    let _lock = crate::storage::lock_test_env();
    let _home = Home::new();
    let nova =
        "at 180k of 1M tokens (18%), the automatic size, because above 200k this model costs more.";
    let mut agent = chat(Model("nova-9", 1_000_000), 55_000);
    let auto = RuntimeCommand::Autocompact;
    let (data, text) = run(&mut agent, auto, &[]).await.unwrap();
    assert!(text.contains(nova), "{text}");
    assert_eq!(usage(&data).auto_compact.unwrap().price_step, Some(200_000));

    // The same while the AI works, and for a model chosen for the next turn.
    let id = agent.session_id().to_string();
    let agent = Arc::new(Mutex::new(agent));
    let turn = agent.lock().await;
    turn.note_context_usage_for_tests();
    let (_, text) = execute(&agent, &id, None, auto, &[]).await.unwrap();
    assert!(text.contains(nova), "{text}");
    let next: Arc<dyn Provider> = Arc::new(Model("claude-opus-5.5", 1_000_000));
    let (_, text) = execute(&agent, &id, Some(next), auto, &[]).await.unwrap();
    assert!(
        text.contains("at 400k of 1M tokens (40%), the automatic size."),
        "{text}"
    );
    drop(turn);
}

#[tokio::test]
async fn the_summary_of_the_compacted_messages_can_be_read() {
    let _lock = crate::storage::lock_test_env();
    let _home = Home::new();
    let mut agent = chat(Model("claude-opus-5.5", 1_000_000), 55_000);
    let context = RuntimeCommand::Context;
    let (data, text) = run(&mut agent, context, &["summary"]).await.unwrap();
    assert!(data["summary"].is_null());
    assert!(text.contains("still has every message"), "{text}");

    let mut compaction = crate::session::StoredCompactionState {
        summary_text: "The API schema is final.".into(),
        covers_up_to_turn: 30,
        original_turn_count: 30,
        compacted_count: 30,
        ..Default::default()
    };
    agent.set_compaction_for_tests(compaction.clone());
    let (data, text) = run(&mut agent, context, &["summary"]).await.unwrap();
    assert_eq!(data["summary"], "The API schema is final.");
    assert_eq!(data["summarized_messages"], 30);
    assert!(
        text.starts_with("Instead of the first 30 messages") && text.ends_with("schema is final."),
        "{text}"
    );

    compaction.openai_encrypted_content = Some("x".into());
    agent.set_compaction_for_tests(compaction);
    let (data, text) = run(&mut agent, context, &["summary"]).await.unwrap();
    assert!(data["summary"].is_null());
    assert!(text.contains("Only the provider can read it"), "{text}");
}

#[tokio::test]
async fn both_answer_while_a_turn_holds_the_agent() {
    let _lock = crate::storage::lock_test_env();
    let _home = Home::new();
    let agent = chat(Model("claude-opus-5.5", 1_000_000), 55_000);
    let id = agent.session_id().to_string();
    let agent = Arc::new(Mutex::new(agent));
    let turn = agent.lock().await;
    let ask = |command, args: Vec<String>| {
        let (agent, id) = (Arc::clone(&agent), id.clone());
        async move { execute(&agent, &id, None, command, &args).await }
    };
    let too_early = ask(RuntimeCommand::Context, vec!["usage".into()]).await;
    assert!(too_early.unwrap_err().to_string().contains("just started"));

    turn.note_context_usage_for_tests();
    crate::context_usage::note_measured(&id, 80_000);
    let (data, _) = ask(RuntimeCommand::Context, vec!["usage".into()])
        .await
        .unwrap();
    assert_eq!(usage(&data).used, 80_000);
    let (_, text) = ask(RuntimeCommand::Context, vec!["summary".into()])
        .await
        .unwrap();
    assert!(text.contains("still has every message"), "{text}");
    assert!(usage(&data).tokens(PartId::SystemPrompt) > 0);

    let (data, text) = ask(RuntimeCommand::Autocompact, vec!["200k".into()])
        .await
        .unwrap();
    assert_eq!(usage(&data).auto_compact.unwrap().at, 200_000);
    assert!(text.contains("This chat has 80k now."), "{text}");
    drop(turn);
}
