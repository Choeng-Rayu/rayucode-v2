use super::*;
use crate::message::StreamEvent;
use crate::provider::EventStream;

/// A model with a name and a window that writes a summary with its name in it.
struct Model(&'static str, usize);

#[async_trait::async_trait]
impl Provider for Model {
    async fn complete(
        &self,
        _messages: &[Message],
        _tools: &[crate::message::ToolDefinition],
        _system: &str,
        _resume_session_id: Option<&str>,
    ) -> Result<EventStream> {
        anyhow::ensure!(self.0 != "broken", "no credits");
        Ok(Box::pin(futures::stream::iter([Ok(
            StreamEvent::TextDelta(format!("summary by {}", self.0)),
        )])))
    }
    fn name(&self) -> &str {
        "test"
    }
    fn model(&self) -> String {
        self.0.to_string()
    }
    fn context_window(&self) -> usize {
        self.1
    }
    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(Self(self.0, self.1))
    }
}

fn big() -> Arc<dyn Provider> {
    Arc::new(Model("big", 100_000))
}

/// A chat of about 5,000 tokens, now on a model with this window.
fn chat_on(window: usize) -> (CompactionManager, Vec<Message>) {
    chat_of(1_000, window)
}

/// 20 messages of this many characters each.
fn chat_of(chars: usize, window: usize) -> (CompactionManager, Vec<Message>) {
    let messages: Vec<_> = (0..20).map(|_| Message::user(&"x".repeat(chars))).collect();
    let mut manager = CompactionManager::new();
    manager.seed_restored_messages_with(&messages);
    manager.set_model("small", window);
    (manager, messages)
}

async fn finish(manager: &mut CompactionManager, messages: &[Message]) {
    while !manager.summary_is_ready() {
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    manager.forget_earlier_model();
    manager.ensure_context_fits(messages, Arc::new(Model("small", 4_000)));
}

#[tokio::test]
async fn the_bigger_model_summarizes_a_chat_that_does_not_fit_any_more() {
    let _lock = crate::storage::lock_test_env();
    let (mut manager, messages) = chat_on(4_000);
    manager.remember_earlier_model(big());
    let writer = manager.start_summary_by_earlier_model(&messages);
    assert_eq!(writer.as_deref(), Some("big"));
    finish(&mut manager, &messages).await;

    let event = manager.take_compaction_event().unwrap();
    assert_eq!(event.trigger, "model_switch");
    assert_eq!(event.messages_dropped, None);
    let state = manager.persisted_state().unwrap();
    assert_eq!(state.summary_text, "summary by big");
    assert_eq!(state.compacted_count, 10);
    assert!(manager.start_summary_by_earlier_model(&messages).is_none());
}

#[tokio::test]
async fn nothing_is_written_when_the_chat_still_fits() {
    let _lock = crate::storage::lock_test_env();
    let (mut manager, messages) = chat_on(50_000);
    manager.remember_earlier_model(big());
    assert!(manager.start_summary_by_earlier_model(&messages).is_none());
    assert!(!manager.is_compacting());
    // Back on a model that is as big: there is nothing to remember.
    manager.set_model("big", 100_000);
    manager.remember_earlier_model(Arc::new(Model("small", 50_000)));
    assert!(manager.earlier_model.is_none());
}

#[tokio::test]
async fn the_biggest_model_is_kept_while_switching_through_others() {
    let _lock = crate::storage::lock_test_env();
    let (mut manager, messages) = chat_on(20_000);
    manager.remember_earlier_model(big());
    manager.set_model("tiny", 4_000);
    manager.remember_earlier_model(Arc::new(Model("medium", 20_000)));
    let writer = manager.start_summary_by_earlier_model(&messages);
    assert_eq!(writer.as_deref(), Some("big"));
    manager.stop_summary_by_earlier_model();

    // Stopped by the user: nothing changed, and the next message tries again.
    assert!(!manager.is_compacting());
    assert!(manager.take_compaction_failure().is_none());
    assert_eq!(manager.compacted_count(), 0);
    assert!(manager.start_summary_by_earlier_model(&messages).is_some());
}

#[tokio::test]
async fn older_messages_are_dropped_if_the_bigger_model_cannot_write() {
    let _lock = crate::storage::lock_test_env();
    let (mut manager, messages) = chat_on(4_000);
    manager.remember_earlier_model(Arc::new(Model("broken", 100_000)));
    assert!(manager.start_summary_by_earlier_model(&messages).is_some());
    finish(&mut manager, &messages).await;
    let event = manager.take_compaction_event().unwrap();
    assert_eq!(event.trigger, "hard_compact");
    assert!(manager.context_usage_with(&messages) < CRITICAL_THRESHOLD);
}

/// `/compact`, and then a smaller model before the summary is ready.
#[tokio::test]
async fn a_summary_that_the_bigger_model_already_writes_is_waited_for() {
    let _lock = crate::storage::lock_test_env();
    let (mut manager, messages) = chat_of(4_000, 100_000);
    manager.force_compact_with(&messages, big()).unwrap();
    manager.set_model("small", 16_000);
    manager.remember_earlier_model(big());
    let writer = manager.start_summary_by_earlier_model(&messages);
    assert_eq!(writer.as_deref(), Some("big"));
    finish(&mut manager, &messages).await;
    let event = manager.take_compaction_event().unwrap();
    assert_eq!(
        (event.trigger.as_str(), event.messages_dropped),
        ("manual", None)
    );
    let state = manager.persisted_state().unwrap();
    assert_eq!(state.summary_text, "summary by big");
}

/// A smaller model, and then `/compact` before the next message.
#[tokio::test]
async fn compact_by_hand_is_also_written_by_the_model_that_can_read_the_chat() {
    let _lock = crate::storage::lock_test_env();
    let small = || Arc::new(Model("small", 16_000));
    for (window, writer) in [(16_000, "summary by big"), (90_000, "summary by small")] {
        let (mut manager, messages) = chat_of(4_000, window);
        manager.remember_earlier_model(big());
        manager.force_compact_with(&messages, small()).unwrap();
        while !manager.summary_is_ready() {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        manager.check_and_apply_compaction_with(&messages);
        let state = manager.persisted_state().unwrap();
        assert_eq!(state.summary_text, writer);
    }
}
