use super::*;
use crate::message::{ContentBlock, Message, StreamEvent};
use crate::provider::{EventStream, Provider};
use std::sync::{Arc, Mutex};

/// Remembers the summary requests it got.
#[derive(Clone, Default)]
struct Listener(Arc<Mutex<Vec<String>>>);

#[async_trait::async_trait]
impl Provider for Listener {
    async fn complete(
        &self,
        messages: &[Message],
        _tools: &[crate::message::ToolDefinition],
        _system: &str,
        _resume_session_id: Option<&str>,
    ) -> anyhow::Result<EventStream> {
        for block in messages.iter().flat_map(|message| &message.content) {
            if let ContentBlock::Text { text, .. } = block {
                self.0.lock().unwrap().push(text.clone());
            }
        }
        Ok(Box::pin(futures::stream::iter([Ok(
            StreamEvent::TextDelta("the summary".into()),
        )])))
    }

    fn name(&self) -> &str {
        "listener"
    }

    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(self.clone())
    }
}

async fn request_for(standing: Option<&str>, once: Option<&str>) -> String {
    let provider = Listener::default();
    let messages: Vec<_> = (0..20).map(|_| Message::user(&"x".repeat(400))).collect();
    let mut manager = CompactionManager::new().with_budget(2_000);
    manager.seed_restored_messages_with(&messages);
    manager.set_standing_focus(standing.map(str::to_string));
    manager
        .compact_with_focus(
            &messages,
            Arc::new(provider.clone()),
            once.map(str::to_string),
        )
        .unwrap();
    while !manager.summary_is_ready() {
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    let requests = provider.0.lock().unwrap().clone();
    assert_eq!(requests.len(), 1);
    requests[0].clone()
}

#[tokio::test]
async fn the_ai_is_told_what_to_keep() {
    let asked = request_for(None, Some("keep the API schema")).await;
    assert!(asked.contains("<compact_instructions>\nkeep the API schema\n</compact_instructions>"));

    let standing = request_for(Some("keep test output"), None).await;
    assert!(standing.contains("<compact_instructions>\nkeep test output\n"));

    let both = request_for(Some("keep test output"), Some("keep the API schema")).await;
    assert!(both.contains("keep test output\n\nkeep the API schema"));
}

#[tokio::test]
async fn without_a_wish_the_request_stays_the_same() {
    for once in [None, Some("   ")] {
        assert!(
            !request_for(None, once)
                .await
                .contains("compact_instructions")
        );
    }
}

#[test]
fn the_section_in_an_instruction_file_ends_at_the_next_heading() {
    let file = "# Rules\nBe short.\n\n## Compact Instructions:\nKeep test output.\n\n### Also\nKeep file names.\n\n## Style\nTabs.";
    assert_eq!(
        standing_focus(file).as_deref(),
        Some("Keep test output.\n\n### Also\nKeep file names.")
    );
    assert_eq!(
        standing_focus("# compaction instructions\nKeep code.").as_deref(),
        Some("Keep code.")
    );
    for nothing in [
        "",
        "Compact instructions\nKeep code.",
        "#Compact instructions\nKeep code.",
        "# Compact instructions\n\n# Next\ntext",
        "# My compact instructions\nKeep code.",
    ] {
        assert_eq!(standing_focus(nothing), None, "{nothing:?}");
    }
}
