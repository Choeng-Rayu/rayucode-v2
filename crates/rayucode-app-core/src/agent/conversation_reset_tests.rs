//! Going back in a chat whose older messages were compacted.

#![allow(clippy::await_holding_lock)]

use super::*;
use crate::message::ToolDefinition;
use crate::session::StoredCompactionState;

struct NoAi;

#[async_trait::async_trait]
impl crate::provider::Provider for NoAi {
    async fn complete(
        &self,
        _: &[Message],
        _: &[ToolDefinition],
        _: &str,
        _: Option<&str>,
    ) -> anyhow::Result<crate::provider::EventStream> {
        anyhow::bail!("going back must not ask the AI")
    }
    fn name(&self) -> &str {
        "mock"
    }
    fn supports_compaction(&self) -> bool {
        true
    }
    fn uses_rayu_compaction(&self) -> bool {
        true
    }
    fn fork(&self) -> Arc<dyn crate::provider::Provider> {
        Arc::new(Self)
    }
}

fn say(agent: &mut Agent, role: Role, text: String) {
    let block = ContentBlock::Text {
        text,
        cache_control: None,
    };
    agent.session.add_message(role, vec![block]);
}

/// 40 messages. The AI knows the first 30 only from a summary.
fn compacted_chat() -> Agent {
    let mut agent = Agent::new(Arc::new(NoAi), crate::tool::Registry::empty());
    agent.session.messages.clear();
    for n in 1..=40 {
        let role = match n % 2 {
            1 => Role::User,
            _ => Role::Assistant,
        };
        say(&mut agent, role, format!("<{n}>"));
    }
    agent.session.compaction = Some(StoredCompactionState {
        summary_text: "SUMMARY".into(),
        covers_up_to_turn: 30,
        original_turn_count: 30,
        compacted_count: 30,
        shortened_before: Some(40),
        ..Default::default()
    });
    agent.seed_compaction_from_session();
    agent
}

/// Everything the AI would get with the next request.
fn sent(agent: &mut Agent) -> String {
    let (messages, _) = agent.messages_for_provider();
    format!("{messages:?}")
}

#[test]
fn the_ai_gets_the_messages_back_and_the_next_prompt() {
    let _lock = crate::storage::lock_test_env();
    let mut agent = compacted_chat();
    let before = sent(&mut agent);
    assert!(before.contains("SUMMARY") && !before.contains("<5>") && before.contains("<31>"));

    // Into the part that the summary covers.
    agent.rewind_to_message(5).unwrap();
    say(&mut agent, Role::User, "the next prompt".into());
    let now = sent(&mut agent);
    assert!(!now.contains("SUMMARY"), "it also tells what came later");
    for expected in ["<1>", "<5>", "the next prompt"] {
        assert!(now.contains(expected), "{expected} in {now}");
    }
    assert!(agent.session.compaction.is_none());
}

#[test]
fn the_summary_stays_when_only_later_messages_are_dropped() {
    let _lock = crate::storage::lock_test_env();
    let mut agent = compacted_chat();
    agent.rewind_to_message(34).unwrap();
    say(&mut agent, Role::User, "the next prompt".into());
    let now = sent(&mut agent);
    for expected in ["SUMMARY", "<31>", "<34>", "the next prompt"] {
        assert!(now.contains(expected), "{expected} in {now}");
    }
    assert!(!now.contains("<35>") && !now.contains("<5>"));
    let state = agent.session.compaction.as_ref().unwrap();
    assert_eq!(
        state.shortened_before,
        Some(34),
        "new results stay complete"
    );
}

#[test]
fn undo_brings_the_summary_back() {
    let _lock = crate::storage::lock_test_env();
    let mut agent = compacted_chat();
    let before = sent(&mut agent);
    let state = agent.session.compaction.clone();
    agent.rewind_to_message(5).unwrap();
    assert!(agent.session.compaction.is_none());
    agent.undo_rewind().unwrap();
    assert_eq!(agent.session.compaction, state);
    assert_eq!(sent(&mut agent), before);
}

#[tokio::test]
async fn a_summary_that_is_being_written_is_not_used_any_more() {
    let _lock = crate::storage::lock_test_env();
    let mut agent = compacted_chat();
    agent.session.compaction = None;
    for n in 41..=60 {
        say(
            &mut agent,
            Role::User,
            format!("<{n}> {}", "x".repeat(4_000)),
        );
    }
    agent.seed_compaction_from_session();
    let (answer, started) = agent.request_manual_compaction(None);
    assert!(started, "{answer}");
    agent.rewind_to_message(20).unwrap();
    let compaction = agent.registry.compaction();
    assert!(!compaction.read().await.is_compacting());
    let failure = agent.take_compaction_failure().unwrap();
    assert!(failure.reason.contains("changed"), "{failure:?}");
}
