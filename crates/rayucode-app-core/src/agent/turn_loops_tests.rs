use super::*;

fn user_text(text: &str) -> Message {
    Message {
        role: Role::User,
        content: vec![ContentBlock::Text {
            text: text.to_string(),
            cache_control: None,
        }],
        timestamp: None,
        tool_duration_ms: None,
    }
}

fn tool_result(id: &str, content: &str) -> Message {
    Message {
        role: Role::User,
        content: vec![ContentBlock::ToolResult {
            tool_use_id: id.to_string(),
            content: content.to_string(),
            is_error: None,
        }],
        timestamp: None,
        tool_duration_ms: Some(1),
    }
}

#[test]
fn messages_end_with_tool_result_detects_tool_continuation_context() {
    let messages = vec![
        user_text("tell me about the desktop application"),
        tool_result("functions.read:0", "desktop architecture docs"),
        tool_result("functions.agentgrep:4", "desktop source summary"),
    ];

    assert!(Agent::messages_end_with_tool_result(&messages));
}

#[test]
fn messages_end_with_tool_result_allows_memory_after_tool_results() {
    let messages = vec![
        user_text("tell me about the desktop application"),
        tool_result("functions.read:0", "desktop architecture docs"),
        user_text("<system-reminder>Relevant memory</system-reminder>"),
    ];

    assert!(Agent::messages_end_with_tool_result(&messages));
}

#[test]
fn recovery_reminder_alone_is_not_a_tool_result() {
    // The recovery continuation is itself a User-role `<system-reminder>`. If the
    // predicate counted it, the injected reminder would keep
    // `prompt_has_recent_tool_result` true on the following turn even with no
    // tool result anywhere near, so every whitespace-only provider response
    // would inject another recovery reminder, up to the attempt cap, spending
    // an API call each time.
    let messages = vec![user_text(
        "<system-reminder>The previous provider response was empty after tool results. Provide the final answer to the user's last request using the tool results above. Do not call more tools unless absolutely necessary.</system-reminder>",
    )];

    assert!(
        !Agent::messages_end_with_tool_result(&messages),
        "a recovery reminder must not count as evidence of tool results"
    );
}

#[test]
fn messages_end_with_tool_result_ignores_plain_user_prompt() {
    let messages = vec![user_text("hello")];

    assert!(!Agent::messages_end_with_tool_result(&messages));
}

#[test]
fn messages_end_with_tool_result_ignores_initial_session_context_reminder() {
    let messages = vec![
        user_text(
            "<system-reminder>\n# Session Context\nWorking directory: /repo\n</system-reminder>",
        ),
        user_text("hello"),
    ];

    assert!(
        !Agent::messages_end_with_tool_result(&messages),
        "initial # Session Context reminder must not make messages_end_with_tool_result always true"
    );
}

#[test]
fn messages_end_with_tool_result_stops_at_assistant_boundary() {
    let messages = vec![
        user_text("run check"),
        tool_result("call_1", "ok"),
        Message::assistant_text("Done."),
        user_text("now explain the architecture"),
    ];

    assert!(
        !Agent::messages_end_with_tool_result(&messages),
        "older tool results before an assistant reply must not trigger post-tool continuation"
    );
}

#[test]
fn parallel_safe_read_only_classifier_excludes_mutating_and_stateful_tools() {
    for safe in [
        "read",
        "agentgrep",
        "webfetch",
        "websearch",
        "session_search",
        "conversation_search",
    ] {
        assert!(
            Agent::is_parallel_safe_read_only_tool(safe),
            "{safe} should be parallel-safe"
        );
    }
    for unsafe_tool in [
        "edit",
        "write",
        "apply_patch",
        "notebook_edit",
        "bash",
        "todo",
        "memory",
        "swarm",
        "batch",
        "codemode",
        "ask_user_question",
    ] {
        assert!(
            !Agent::is_parallel_safe_read_only_tool(unsafe_tool),
            "{unsafe_tool} must remain sequential"
        );
    }
}

#[test]
fn repeated_failure_tracker_triggers_at_three_and_resets_on_success_or_change() {
    let mut tracker = super::turn_loops::RepeatedFailureTracker::default();
    let input = serde_json::json!({"command": "cargo test"});
    assert!(!tracker.record_failure("bash", &input));
    assert!(!tracker.record_failure("bash", &input));
    assert!(tracker.record_failure("bash", &input));

    tracker.record_success();
    assert!(!tracker.record_failure("bash", &input));

    let other = serde_json::json!({"command": "cargo check"});
    assert!(!tracker.record_failure("bash", &other));
    assert!(!tracker.record_failure("bash", &other));
    assert!(tracker.record_failure("bash", &other));
}

#[test]
fn sequential_tool_rounds_trigger_after_three_single_calls() {
    let mut rounds = 0;
    for _ in 0..3 {
        rounds = Agent::update_sequential_tool_rounds(rounds, 1, false);
    }

    assert_eq!(rounds, Agent::SEQUENTIAL_TOOL_ROUNDS_BEFORE_BATCH_NUDGE);
}

#[test]
fn parallel_or_batch_calls_reset_sequential_tool_rounds() {
    assert_eq!(Agent::update_sequential_tool_rounds(2, 2, false), 0);
    assert_eq!(Agent::update_sequential_tool_rounds(2, 1, true), 0);
    assert_eq!(Agent::update_sequential_tool_rounds(2, 0, false), 0);
}

#[test]
fn pending_nudge_is_injected_only_when_batch_is_available() {
    assert!(Agent::should_inject_batch_nudge(true, true));
    assert!(!Agent::should_inject_batch_nudge(false, true));
    assert!(!Agent::should_inject_batch_nudge(true, false));
    assert!(Agent::BATCH_NUDGE.contains("use the batch tool"));
    assert!(Agent::BATCH_NUDGE.contains("result is required"));
}

#[test]
fn post_compaction_reinject_merges_into_text_summary_without_splitting_tool_pairs() {
    let reinject = user_text("<system-reminder># Session Context</system-reminder>");

    // Case 1: Plain-text summary at index 0 merges cleanly into messages[0].content.
    let mut with_summary = vec![
        user_text("## Previous Conversation Summary\n\nSummary body"),
        Message {
            role: Role::Assistant,
            content: vec![ContentBlock::ToolUse {
                id: "call_1".to_string(),
                name: "read".to_string(),
                input: serde_json::json!({"file_path": "a.rs"}),
                thought_signature: None,
            }],
            timestamp: None,
            tool_duration_ms: None,
        },
        tool_result("call_1", "contents"),
    ];
    Agent::insert_post_compaction_reinject_message(&mut with_summary, reinject.clone(), true);
    assert_eq!(
        with_summary.len(),
        3,
        "must not insert an extra User message"
    );
    assert_eq!(with_summary[0].content.len(), 2);
    assert!(matches!(with_summary[1].role, Role::Assistant));
    assert!(matches!(
        with_summary[2].content[0],
        ContentBlock::ToolResult { .. }
    ));

    // Case 2: No active summary with [Assistant(ToolUse), User(ToolResult)] must prepend at 0,
    // NEVER insert at index 1 between ToolUse and ToolResult.
    let mut no_summary_tool_pair = vec![
        Message {
            role: Role::Assistant,
            content: vec![ContentBlock::ToolUse {
                id: "call_2".to_string(),
                name: "read".to_string(),
                input: serde_json::json!({"file_path": "b.rs"}),
                thought_signature: None,
            }],
            timestamp: None,
            tool_duration_ms: None,
        },
        tool_result("call_2", "contents"),
    ];
    Agent::insert_post_compaction_reinject_message(
        &mut no_summary_tool_pair,
        reinject.clone(),
        false,
    );
    assert_eq!(no_summary_tool_pair.len(), 3);
    assert!(matches!(no_summary_tool_pair[0].role, Role::User));
    assert!(matches!(no_summary_tool_pair[1].role, Role::Assistant));
    assert!(matches!(
        no_summary_tool_pair[2].content[0],
        ContentBlock::ToolResult { .. }
    ));

    // Case 3: OpenAI native compaction block at index 0 inserts after it when next is not ToolResult.
    let mut native_compaction = vec![
        Message {
            role: Role::User,
            content: vec![ContentBlock::OpenAICompaction {
                encrypted_content: "enc".to_string(),
            }],
            timestamp: None,
            tool_duration_ms: None,
        },
        Message::assistant_text("Continuing work"),
    ];
    Agent::insert_post_compaction_reinject_message(&mut native_compaction, reinject, true);
    assert_eq!(native_compaction.len(), 3);
    assert!(matches!(
        native_compaction[0].content[0],
        ContentBlock::OpenAICompaction { .. }
    ));
    assert!(matches!(native_compaction[1].role, Role::User));
    assert!(matches!(native_compaction[2].role, Role::Assistant));
}

#[test]
fn todo_nudge_fires_once_after_threshold_when_todos_empty() {
    let over_threshold = Agent::TOOL_CALLS_BEFORE_TODO_NUDGE + 1;
    assert!(Agent::should_inject_todo_nudge(
        false,
        over_threshold,
        true,
        true
    ));
    assert!(!Agent::should_inject_todo_nudge(
        true,
        over_threshold,
        true,
        true
    ));
    assert!(!Agent::should_inject_todo_nudge(
        false,
        Agent::TOOL_CALLS_BEFORE_TODO_NUDGE,
        true,
        true
    ));
    assert!(!Agent::should_inject_todo_nudge(
        false,
        over_threshold,
        false,
        true
    ));
    assert!(!Agent::should_inject_todo_nudge(
        false,
        over_threshold,
        true,
        false
    ));
    assert!(Agent::TODO_NUDGE.contains("\"phases\""));
    assert!(Agent::TODO_NUDGE.contains("\"lanes\""));
}
