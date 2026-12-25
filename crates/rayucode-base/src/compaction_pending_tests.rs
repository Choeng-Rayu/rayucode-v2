use super::*;
use crate::provider::EventStream;
use std::sync::Mutex;
use std::time::Duration;

/// Answers one summary request after the other as scripted.
#[derive(Clone)]
struct Scripted(Arc<Mutex<VecDeque<Answer>>>);

#[derive(Clone)]
enum Answer {
    Text(&'static str),
    Error(&'static str),
    Never,
}

impl Scripted {
    fn new(answers: impl IntoIterator<Item = Answer>) -> Arc<dyn Provider> {
        Arc::new(Self(Arc::new(Mutex::new(answers.into_iter().collect()))))
    }
}

#[async_trait::async_trait]
impl Provider for Scripted {
    async fn complete(
        &self,
        _messages: &[Message],
        _tools: &[crate::message::ToolDefinition],
        _system: &str,
        _resume_session_id: Option<&str>,
    ) -> Result<EventStream> {
        let answer = self.0.lock().unwrap().pop_front().expect("unscripted call");
        match answer {
            Answer::Text(text) => Ok(Box::pin(futures::stream::iter([Ok(
                crate::message::StreamEvent::TextDelta(text.into()),
            )]))),
            Answer::Error(reason) => anyhow::bail!(reason),
            Answer::Never => std::future::pending().await,
        }
    }

    fn name(&self) -> &str {
        "scripted"
    }

    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(self.clone())
    }
}

fn conversation(turns: usize) -> Vec<Message> {
    (0..turns)
        .map(|turn| Message {
            role: if turn % 2 == 0 {
                Role::User
            } else {
                Role::Assistant
            },
            content: vec![ContentBlock::Text {
                text: format!("turn {turn}: {}", "x".repeat(400)),
                cache_control: None,
            }],
            timestamp: None,
            tool_duration_ms: None,
        })
        .collect()
}

fn manager_for(messages: &[Message]) -> CompactionManager {
    let mut manager = CompactionManager::new().with_budget(2_000);
    manager.seed_restored_messages_with(messages);
    manager
}

async fn end_of_summary(
    manager: &mut CompactionManager,
    messages: &[Message],
) -> Option<CompactionEvent> {
    while !manager.summary_is_ready() {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    manager.poll_compaction_event_with(messages)
}

#[tokio::test]
async fn a_later_summary_counts_everything_summarized_so_far() {
    let mut messages = conversation(30);
    let mut manager = manager_for(&messages);
    let provider = Scripted::new([Answer::Text("first"), Answer::Text("first and second")]);

    manager
        .force_compact_with(&messages, provider.clone())
        .unwrap();
    assert!(end_of_summary(&mut manager, &messages).await.is_some());
    let first = manager.compacted_count();
    assert_eq!(first, 30 - RECENT_TURNS_TO_KEEP);

    messages.extend(conversation(16));
    for message in &messages[30..] {
        manager.notify_message_added_with(message);
    }
    manager.force_compact_with(&messages, provider).unwrap();
    assert!(end_of_summary(&mut manager, &messages).await.is_some());

    let saved = manager.persisted_state().unwrap();
    assert_eq!(saved.compacted_count, messages.len() - RECENT_TURNS_TO_KEEP);
    assert!(saved.compacted_count > first);
    assert_eq!(saved.covers_up_to_turn, saved.compacted_count);
    assert_eq!(saved.original_turn_count, saved.compacted_count);

    // Dropping messages in an emergency continues the same count.
    let dropped = manager.hard_compact_with(&messages).unwrap();
    let after = manager.persisted_state().unwrap();
    assert_eq!(after.compacted_count, saved.compacted_count + dropped);
    assert_eq!(after.covers_up_to_turn, after.compacted_count);
    assert_eq!(after.original_turn_count, after.compacted_count);
}

#[tokio::test]
async fn a_failed_summary_keeps_the_conversation_and_says_why() {
    let messages = conversation(30);
    for (answer, reason) in [
        (Answer::Error("402 no credits left"), "402 no credits left"),
        (Answer::Text("   "), "the AI returned an empty summary"),
        (
            Answer::Text("I'm sorry, but I can't assist with that."),
            "the AI refused to write the summary",
        ),
    ] {
        let mut manager = manager_for(&messages);
        let before = manager.token_estimate_with(&messages);
        manager
            .force_compact_with(&messages, Scripted::new([answer]))
            .unwrap();
        assert!(end_of_summary(&mut manager, &messages).await.is_none());

        assert!(!manager.is_compacting());
        assert_eq!(manager.compacted_count(), 0);
        assert!(manager.persisted_state().is_none());
        assert_eq!(manager.token_estimate_with(&messages), before);
        assert_eq!(manager.messages_for_api_with(&messages).len(), 30);

        let failure = manager.take_compaction_failure().unwrap();
        assert_eq!(failure.trigger, "manual");
        assert!(failure.reason.contains(reason), "{}", failure.reason);
        assert_eq!(manager.take_compaction_failure(), None, "reported once");
    }
}

#[tokio::test(start_paused = true)]
async fn a_summary_that_never_arrives_is_given_up() {
    let messages = conversation(30);
    let mut manager = manager_for(&messages);
    manager
        .force_compact_with(&messages, Scripted::new([Answer::Never]))
        .unwrap();
    tokio::time::sleep(SUMMARY_TIMEOUT - Duration::from_secs(1)).await;
    assert!(!manager.summary_is_ready());
    assert!(end_of_summary(&mut manager, &messages).await.is_none());
    let failure = manager.take_compaction_failure().unwrap();
    assert!(failure.reason.contains("10 minutes"), "{}", failure.reason);
}

#[tokio::test]
async fn automatic_failures_are_reported_once_until_a_summary_works() {
    let mut messages = conversation(30);
    let mut manager = manager_for(&messages);
    let mut attempt = async |answer| {
        messages.extend(conversation(1));
        manager.notify_message_added_with(messages.last().unwrap());
        manager.maybe_start_compaction_with(&messages, Scripted::new([answer]));
        assert!(
            manager.is_compacting(),
            "automatic compaction did not start"
        );
        let applied = end_of_summary(&mut manager, &messages).await.is_some();
        (applied, manager.take_compaction_failure().is_some())
    };
    assert_eq!(attempt(Answer::Error("offline")).await, (false, true));
    assert_eq!(attempt(Answer::Error("offline")).await, (false, false));
    assert_eq!(attempt(Answer::Text("summary")).await, (true, false));
}

#[tokio::test]
async fn rewriting_the_conversation_ends_a_running_summary_with_a_reason() {
    let messages = conversation(30);
    let mut manager = manager_for(&messages);
    manager
        .force_compact_with(&messages, Scripted::new([Answer::Never]))
        .unwrap();
    manager.abandon_pending();
    manager.reset();
    manager.seed_restored_messages_with(&messages);
    assert!(!manager.is_compacting());
    let failure = manager.take_compaction_failure().unwrap();
    assert_eq!(failure.reason, CONVERSATION_CHANGED);

    // Nothing was running: nothing to report.
    manager.abandon_pending();
    assert_eq!(manager.take_compaction_failure(), None);
}

/// Subtracting the summarized part twice made the context look almost empty.
#[tokio::test]
async fn an_outdated_size_estimate_is_measured_before_the_summary_is_used() {
    let messages = conversation(30);
    let mut manager = manager_for(&messages);
    manager
        .force_compact_with(&messages, Scripted::new([Answer::Text("summary")]))
        .unwrap();
    manager.active_chars.invalidate();
    assert!(end_of_summary(&mut manager, &messages).await.is_some());
    let kept: usize = messages[manager.compacted_count()..]
        .iter()
        .map(message_char_count)
        .sum();
    assert_eq!(manager.active_message_chars_with(&messages), kept);
}
