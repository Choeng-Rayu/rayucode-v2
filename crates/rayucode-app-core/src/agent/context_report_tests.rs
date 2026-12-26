use super::*;
use crate::message::{ContentBlock, Role};
use crate::session::StoredCompactionState;
use std::sync::Arc;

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
        anyhow::bail!("counting the context must not ask the AI")
    }
    fn name(&self) -> &str {
        "mock"
    }
    fn fork(&self) -> Arc<dyn crate::provider::Provider> {
        Arc::new(Self)
    }
}

/// A chat of 40 messages with 100 tokens each.
fn long_chat() -> Agent {
    let mut agent = Agent::new(Arc::new(NoAi), crate::tool::Registry::empty());
    agent.session.messages.clear();
    agent.session.compaction = None;
    for turn in 0..40 {
        let role = if turn % 2 == 0 {
            Role::User
        } else {
            Role::Assistant
        };
        let text = "word".repeat(100);
        agent.session.add_message(
            role,
            vec![ContentBlock::Text {
                text,
                cache_control: None,
            }],
        );
    }
    agent
}

fn summary(covers: usize, openai: Option<&str>) -> Option<StoredCompactionState> {
    Some(StoredCompactionState {
        summary_text: "word".repeat(50),
        openai_encrypted_content: openai.map(Into::into),
        covers_up_to_turn: covers,
        original_turn_count: covers,
        compacted_count: covers,
        shortened_before: None,
    })
}

async fn conversation(agent: &Agent) -> u64 {
    let report = agent.runtime_context_snapshot().await;
    let tokens = &report["token_breakdown"];
    let part = |name: &str| tokens[name].as_u64().unwrap();
    let parts = ["system", "tools", "memory", "files", "messages"];
    assert_eq!(parts.map(part).iter().sum::<u64>(), part("total_used"));
    part("messages")
}

#[tokio::test]
async fn a_summary_counts_instead_of_the_messages_it_replaced() {
    let mut agent = long_chat();
    assert_eq!(conversation(&agent).await, 4_000);

    agent.session.compaction = summary(30, None);
    assert_eq!(conversation(&agent).await, 50 + 10 * 100);
}

#[tokio::test]
async fn a_summary_of_the_whole_chat_is_all_that_counts() {
    let mut agent = long_chat();
    // A record from before messages were removed, for example by /rewind.
    agent.session.compaction = summary(90, None);
    assert_eq!(conversation(&agent).await, 50);

    // OpenAI keeps the summary itself. Its size here says nothing.
    agent.session.compaction = summary(40, Some("opaque"));
    let expected = crate::compaction::OPENAI_COMPACTION_TOKEN_COST as u64;
    assert_eq!(conversation(&agent).await, expected);
}
