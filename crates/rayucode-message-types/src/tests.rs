use super::*;

#[test]
fn suffix_correction_preserves_unicode_prefix_and_rejects_stale_snapshots() {
    let mut text = "先前 🦀. raw citation".to_string();
    assert_eq!(
        replace_text_suffix(&mut text, "raw citation", "[Source](https://a.example)"),
        Some("先前 🦀. ".len())
    );
    assert_eq!(text, "先前 🦀. [Source](https://a.example)");
    let before = text.clone();
    assert_eq!(
        replace_text_suffix(&mut text, "raw citation", "wrong"),
        None
    );
    assert_eq!(replace_text_suffix(&mut text, "", "wrong"), None);
    assert_eq!(text, before);
}

fn text_of(message: &Message) -> &str {
    match message.content.first() {
        Some(ContentBlock::Text { text, .. }) => text,
        other => panic!("expected text block, got {:?}", other),
    }
}

fn assert_role_text(message: &Message, role: Role, text: &str) {
    assert_eq!(message.role, role);
    assert_eq!(text_of(message), text);
}

#[test]
fn dynamic_context_is_inserted_after_current_user_prompt() {
    let messages = vec![
        Message::user("first user"),
        Message::assistant_text("assistant"),
        Message::user("current user"),
    ];

    let out = messages_with_dynamic_system_context(&messages, "# Environment\nTime: 10:00:00 UTC");

    assert_eq!(out.len(), 4);
    assert_eq!(text_of(&out[0]), "first user");
    assert_eq!(text_of(&out[1]), "assistant");
    assert_eq!(text_of(&out[2]), "current user");
    assert!(text_of(&out[3]).starts_with("<system-reminder>\n# Environment"));
}

#[test]
fn dynamic_context_does_not_move_existing_history_prefix() {
    let messages = vec![
        Message::user("stable cached user"),
        Message::assistant_text("stable cached assistant"),
        Message::user("latest prompt"),
    ];

    let out_a = messages_with_dynamic_system_context(&messages, "Time: 10:00:00 UTC");
    let out_b = messages_with_dynamic_system_context(&messages, "Time: 10:00:01 UTC");

    assert_role_text(&out_a[0], Role::User, "stable cached user");
    assert_role_text(&out_a[1], Role::Assistant, "stable cached assistant");
    assert_role_text(&out_b[0], Role::User, "stable cached user");
    assert_role_text(&out_b[1], Role::Assistant, "stable cached assistant");
    assert_role_text(&out_a[2], Role::User, "latest prompt");
    assert_role_text(&out_b[2], Role::User, "latest prompt");
    assert_ne!(text_of(&out_a[3]), text_of(&out_b[3]));
}

#[test]
fn empty_dynamic_context_leaves_messages_unchanged() {
    let messages = vec![Message::user("hello")];
    let out = messages_with_dynamic_system_context(&messages, "\n  \n");
    assert_eq!(out.len(), 1);
    assert_role_text(&out[0], Role::User, "hello");
}

#[test]
fn dynamic_context_prepends_when_no_turn_boundary_exists() {
    let messages = vec![
        Message::assistant_text("assistant"),
        Message::user("<system-reminder>\ninternal\n</system-reminder>"),
    ];

    let out = messages_with_dynamic_system_context(&messages, "Time: 10:00:00 UTC");

    assert_eq!(out.len(), 3);
    assert!(text_of(&out[0]).contains("Time: 10:00:00 UTC"));
    assert_role_text(&out[1], Role::Assistant, "assistant");
    assert_role_text(
        &out[2],
        Role::User,
        "<system-reminder>\ninternal\n</system-reminder>",
    );
}

#[test]
fn dynamic_context_stays_anchored_across_tool_rounds() {
    for boundary in [
        Message::user("prompt"),
        Message {
            role: Role::User,
            content: vec![ContentBlock::OpenAICompaction {
                encrypted_content: "compact".into(),
            }],
            timestamp: None,
            tool_duration_ms: None,
        },
    ] {
        let mut messages = vec![Message::user("older prompt"), boundary];
        let before = messages_with_dynamic_system_context(&messages, "wake");
        messages.push(Message::assistant_text("tool round"));
        let mut result = Message::tool_result("call", "output", false);
        result.content.push(ContentBlock::Text {
            text: "tool-associated text is not a prompt".into(),
            cache_control: None,
        });
        messages.push(result);
        messages.push(Message::user("<system-reminder>internal</system-reminder>"));
        let after = messages_with_dynamic_system_context(&messages, "wake");
        assert_eq!(
            cache_relevant_messages(&before),
            cache_relevant_messages(&after[..before.len()])
        );
        assert!(text_of(&after[2]).contains("wake"));

        messages.push(Message::user("fresh prompt"));
        let fresh = messages_with_dynamic_system_context(&messages, "new turn");
        assert!(text_of(fresh.last().unwrap()).contains("new turn"));
    }
}

#[test]
fn cache_relevant_hashes_ignore_non_transmitted_metadata() {
    // A persisted memory-injection message is re-serialized on the next
    // turn with a later struct-level timestamp (and possibly a backfilled
    // tool_duration_ms, a hopped cache_control breakpoint, or a
    // history-only ReasoningTrace block). None of that is sent upstream,
    // so the cache-relevant hash must be identical across both copies.
    let sent = Message {
        role: Role::User,
        content: vec![ContentBlock::Text {
            text: "<system-reminder>\n# Memory\n</system-reminder>".to_string(),
            cache_control: None,
        }],
        timestamp: Some(chrono::Utc::now()),
        tool_duration_ms: None,
    };
    let persisted = Message {
        role: Role::User,
        content: vec![
            ContentBlock::Text {
                text: "<system-reminder>\n# Memory\n</system-reminder>".to_string(),
                cache_control: Some(CacheControl::ephemeral(None)),
            },
            ContentBlock::ReasoningTrace {
                text: "history-only scratch".to_string(),
            },
        ],
        timestamp: Some(chrono::Utc::now() + chrono::Duration::seconds(7)),
        tool_duration_ms: Some(42),
    };

    assert_eq!(
        cache_relevant_message_hashes(std::slice::from_ref(&sent)),
        cache_relevant_message_hashes(std::slice::from_ref(&persisted)),
        "non-transmitted metadata must not change the cache-relevant hash"
    );
    assert_eq!(
        cache_relevant_messages(&[sent]),
        cache_relevant_messages(&[persisted]),
        "cache-relevant projections must be byte-identical"
    );
}

#[test]
fn cache_relevant_hashes_detect_real_content_change() {
    let original = Message::user("original prompt");
    let mut edited = original.clone();
    if let Some(ContentBlock::Text { text, .. }) = edited.content.first_mut() {
        *text = "edited prompt".to_string();
    }

    assert_ne!(
        cache_relevant_message_hashes(&[original]),
        cache_relevant_message_hashes(&[edited]),
        "real content edits must still change the hash"
    );
}
