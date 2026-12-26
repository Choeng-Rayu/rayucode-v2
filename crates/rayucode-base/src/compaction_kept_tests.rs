use super::*;
use crate::compaction::tests::MockSummaryProvider;

fn result(id: usize, text: String) -> [Message; 2] {
    let message = |role, block| Message {
        role,
        content: vec![block],
        timestamp: None,
        tool_duration_ms: None,
    };
    let id = format!("call-{id}");
    [
        message(
            Role::Assistant,
            ContentBlock::ToolUse {
                id: id.clone(),
                name: "bash".into(),
                input: serde_json::json!({}),
                thought_signature: None,
            },
        ),
        message(
            Role::User,
            ContentBlock::ToolResult {
                tool_use_id: id,
                content: text,
                is_error: None,
            },
        ),
    ]
}

/// Rounds of tool calls with 30,000 characters each.
fn work(rounds: std::ops::Range<usize>) -> Vec<Message> {
    rounds
        .flat_map(|n| result(n, format!("start {n} {} end {n}", "x".repeat(30_000))))
        .collect()
}

fn results(messages: &[Message]) -> Vec<&str> {
    let blocks = messages.iter().flat_map(|message| &message.content);
    blocks
        .filter_map(|block| match block {
            ContentBlock::ToolResult { content, .. } => Some(content.as_str()),
            _ => None,
        })
        .collect()
}

async fn compacted(messages: &[Message]) -> CompactionManager {
    let mut manager = CompactionManager::new();
    manager.seed_restored_messages_with(messages);
    manager.set_budget(1_000_000);
    manager
        .force_compact_with(messages, Arc::new(MockSummaryProvider))
        .unwrap();
    while !manager.summary_is_ready() {
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    manager
}

#[tokio::test]
async fn long_results_are_shortened_but_not_the_newest() {
    let _lock = crate::storage::lock_test_env();
    let mut messages = work(0..20);
    let mut manager = compacted(&messages).await;
    // The AI went on while the summary was written.
    messages.extend(work(20..21));
    let sent = manager.messages_for_api_with(&messages);
    let sent = results(&sent);
    assert_eq!(sent.len(), 6, "five that were kept and a new one");
    for (n, text) in (15..19).zip(&sent) {
        assert!(text.len() < 4_000, "{}", text.len());
        assert!(text.starts_with(&format!("start {n} x")) && text.ends_with(&format!("x end {n}")));
        assert!(text.contains("characters left out when this chat was compacted"));
    }
    assert!(sent[4].len() > 30_000 && sent[5].len() > 30_000);
    // The chat itself keeps everything.
    assert!(results(&messages).iter().all(|text| text.len() > 30_000));

    // Counted as it is sent, now and after the chat was opened again.
    let empty = CompactionManager::new()
        .with_budget(1_000_000)
        .token_estimate_with(&[]);
    let counted = manager.token_estimate_with(&messages);
    assert!((16_000..20_000).contains(&(counted - empty)), "{counted}");
    let event = manager.take_compaction_event().unwrap();
    assert!(event.post_tokens.unwrap() as usize <= counted, "{event:?}");
    let state = manager.persisted_state().unwrap();
    assert_eq!(state.shortened_before, Some(38));
    let mut reopened = CompactionManager::new();
    reopened.restore_persisted_state_with(&state, &messages);
    assert_eq!(reopened.token_estimate_with(&messages), counted);
    let again = reopened.messages_for_api_with(&messages);
    assert_eq!(results(&again), sent);
}

#[tokio::test]
async fn new_messages_are_never_shortened() {
    let _lock = crate::storage::lock_test_env();
    let mut messages = work(0..20);
    let mut manager = CompactionManager::new();
    manager.seed_restored_messages_with(&messages);
    // Only two messages fit, so the next ones come right after the summary.
    manager.set_budget(9_000);
    manager.hard_compact_with(&messages).unwrap();
    messages.extend(work(20..24));
    let sent = manager.messages_for_api_with(&messages);
    let new: Vec<_> = results(&sent).into_iter().rev().take(4).collect();
    assert!(new.iter().all(|text| text.len() > 30_000));
}

/// The AI calls several tools at once, and has not seen any of the results yet.
#[test]
fn all_results_of_the_last_calls_stay_complete() {
    let mut messages = work(0..20);
    let calls: Vec<_> = (20..28)
        .flat_map(|n| result(n, format!("start {n} {}", "x".repeat(30_000))))
        .collect();
    let (asked, answers): (Vec<_>, Vec<_>) = calls
        .into_iter()
        .partition(|message| message.role == Role::Assistant);
    let mut together = asked[0].clone();
    together.content = asked.into_iter().flat_map(|ask| ask.content).collect();
    messages.push(together);
    messages.extend(answers);

    let mut manager = CompactionManager::new();
    manager.seed_restored_messages_with(&messages);
    manager.set_budget(100_000);
    manager.hard_compact_with(&messages).unwrap();
    let sent = manager.messages_for_api_with(&messages);
    let new: Vec<_> = results(&sent).into_iter().rev().take(8).collect();
    assert!(new.iter().all(|text| text.len() > 30_000));
}

#[tokio::test]
async fn new_messages_after_going_back_stay_complete() {
    let _lock = crate::storage::lock_test_env();
    let mut messages = work(0..20);
    let mut manager = compacted(&messages).await;
    manager.messages_for_api_with(&messages);
    assert_eq!(
        manager.persisted_state().unwrap().shortened_before,
        Some(38)
    );

    // /rewind drops the last four messages, and the AI works on from there.
    messages.truncate(36);
    messages.push(Message::user("try something else"));
    let sent = manager.messages_for_api_with(&messages);
    assert!(results(&sent).iter().all(|text| text.len() < 4_000));
    messages.extend(work(20..22));
    let sent = manager.messages_for_api_with(&messages);
    let new: Vec<_> = results(&sent).into_iter().rev().take(2).collect();
    assert!(new.iter().all(|text| text.len() > 30_000));
    assert_eq!(
        manager.persisted_state().unwrap().shortened_before,
        Some(37)
    );
}

#[test]
fn records_of_older_versions_shorten_nothing() {
    let state: crate::session::StoredCompactionState = serde_json::from_value(serde_json::json!({
        "summary_text": "so far", "covers_up_to_turn": 30,
        "original_turn_count": 30, "compacted_count": 30,
    }))
    .unwrap();
    let messages = work(0..20);
    let mut manager = CompactionManager::new();
    manager.restore_persisted_state_with(&state, &messages);
    let sent = manager.messages_for_api_with(&messages);
    assert!(results(&sent).iter().all(|text| text.len() > 30_000));
    assert!(
        manager
            .persisted_state()
            .unwrap()
            .shortened_before
            .is_none()
    );
}

#[test]
fn letters_of_every_language_stay_whole() {
    let khmer = "ខ្មែរ".repeat(2_000);
    let short = shorten(&khmer);
    assert!(short.len() < 4_200 && short.starts_with("ខ្មែរ"));
    assert!(!is_long("short"));
}

#[test]
fn rewinding_makes_room_for_new_messages() {
    let mut session = crate::session::Session::create_with_id("kept-test".into(), None, None);
    for _ in 0..40 {
        session.add_message(Role::User, vec![]);
    }
    session.compaction = Some(crate::session::StoredCompactionState {
        summary_text: "so far".into(),
        openai_encrypted_content: None,
        covers_up_to_turn: 20,
        original_turn_count: 20,
        compacted_count: 20,
        shortened_before: Some(38),
    });
    session.truncate_messages(30);
    let kept = session.compaction.as_ref().unwrap();
    assert_eq!(kept.shortened_before, Some(30));
    // The summary also covers what is dropped now.
    session.truncate_messages(19);
    assert_eq!(session.compaction, None);
}
