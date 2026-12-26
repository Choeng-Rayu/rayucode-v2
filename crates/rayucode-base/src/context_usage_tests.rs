use super::*;
use crate::session::{StoredCompactionState, StoredMessage, StoredTokenUsage};

fn text(tokens: usize) -> ContentBlock {
    ContentBlock::Text {
        text: "word".repeat(tokens),
        cache_control: None,
    }
}

fn message(role: Role, content: Vec<ContentBlock>) -> StoredMessage {
    StoredMessage {
        id: String::new(),
        role,
        content,
        display_role: None,
        timestamp: None,
        tool_duration_ms: None,
        token_usage: None,
    }
}

fn answer(tokens: usize, request: u64) -> StoredMessage {
    let mut answer = message(Role::Assistant, vec![text(tokens)]);
    answer.token_usage =
        StoredTokenUsage::from_report(request, Some(request), Some(1), None, None, None);
    answer
}

fn tool_round(name: &str, input: serde_json::Value, tokens: usize) -> [StoredMessage; 2] {
    let id = format!("call-{name}-{tokens}");
    [
        message(
            Role::Assistant,
            vec![ContentBlock::ToolUse {
                id: id.clone(),
                name: name.into(),
                input,
                thought_signature: None,
            }],
        ),
        message(
            Role::User,
            vec![ContentBlock::ToolResult {
                tool_use_id: id,
                content: "word".repeat(tokens),
                is_error: None,
            }],
        ),
    ]
}

fn chat(messages: Vec<StoredMessage>) -> Session {
    let mut session = Session::create_with_id("context-usage-test".into(), None, None);
    session.working_dir = Some("/work/shop".into());
    session.messages = messages;
    session
}

fn tool(name: &str, tokens: usize) -> ToolDefinition {
    let mut tool = ToolDefinition {
        name: name.into(),
        description: String::new(),
        input_schema: serde_json::json!({}),
        defer_loading: false,
    };
    tool.description = "x".repeat(tokens * CHARS_PER_TOKEN - tool.prompt_chars());
    tool
}

/// 10,000 tokens of instructions and tools, and this chat.
fn estimate(session: &Session) -> Estimate {
    let mut estimate = Estimate::default();
    estimate.add(PartId::SystemPrompt, "Base", 16_000);
    estimate.add(PartId::InstructionFiles, "AGENTS.md", 4_000);
    estimate.add_tools(&[tool("bash", 2_000), tool("read", 1_000)]);
    estimate.add_tools(&[
        tool("mcp__github__issue", 1_500),
        tool("mcp__github__pull", 500),
    ]);
    estimate.add_tools(&[tool("mcp__figma__open", 9_000).deferred()]);
    estimate.add_chat(session);
    estimate
}

fn usage(session: &Session, tokens: Option<u64>) -> ContextUsage {
    let size = tokens.map(|tokens| ContextSize {
        tokens,
        measured: true,
    });
    let usage = estimate(session).usage("model".into(), 200_000, size, None);
    let sum: u64 = usage.parts.iter().map(|part| part.tokens).sum();
    assert_eq!(sum, usage.used, "the parts are the whole context");
    if let Some(tokens) = tokens {
        assert_eq!(usage.used, tokens, "the same number as in the footer");
    }
    usage
}

fn items(usage: &ContextUsage, id: PartId) -> Vec<(&str, u64)> {
    let part = usage.parts.iter().find(|part| part.id == id);
    part.into_iter()
        .flat_map(|part| &part.items)
        .map(|item| (item.name.as_str(), item.tokens))
        .collect()
}

#[test]
fn everything_lands_in_its_part() {
    let mut messages = vec![
        message(Role::User, vec![text(100)]),
        message(Role::Assistant, vec![text(300)]),
    ];
    messages.extend(tool_round(
        "read",
        serde_json::json!({"file_path": "/work/shop/src/app.rs"}),
        2_000,
    ));
    messages.extend(tool_round("bash", serde_json::json!({}), 4_000));
    let usage = usage(&chat(messages), None);
    assert!(!usage.measured);
    assert_eq!(usage.tokens(PartId::SystemPrompt), 4_000);
    assert_eq!(usage.tokens(PartId::InstructionFiles), 1_000);
    assert_eq!(usage.tokens(PartId::BuiltInTools), 3_000);
    // The deferred tool is not part of a request.
    assert_eq!(items(&usage, PartId::McpTools), [("github", 2_000)]);
    assert_eq!(items(&usage, PartId::Files), [("src/app.rs", 2_005)]);
    let messages = items(&usage, PartId::Messages);
    assert_eq!(messages[0], ("bash results", 4_005));
    assert!(messages.contains(&("Your messages", 100)));
    assert_eq!(usage.tokens(PartId::Skills), 0);
    assert_eq!(usage.free(), 200_000 - usage.used);
}

#[test]
fn a_chat_in_another_language_gets_what_the_provider_counted() {
    // Khmer needs far more tokens than its length suggests.
    let session = chat(vec![
        message(Role::User, vec![text(20)]),
        answer(0, 10_020),
        message(Role::User, vec![text(5_000)]),
        answer(0, 40_020),
    ]);
    let usage = usage(&session, Some(40_020));
    assert_eq!(usage.tokens(PartId::SystemPrompt), 4_000);
    assert_eq!(usage.tokens(PartId::BuiltInTools), 3_000);
    assert_eq!(usage.tokens(PartId::Messages), 30_020);
}

#[test]
fn the_first_request_shows_how_big_the_fixed_parts_really_are() {
    let session = chat(vec![message(Role::User, vec![text(20)]), answer(0, 12_020)]);
    let usage = usage(&session, Some(12_020));
    // Not "2,020 tokens of messages" after a single "hi".
    assert_eq!(usage.tokens(PartId::Messages), 20);
    assert_eq!(usage.tokens(PartId::BuiltInTools), 3_600);
}

#[test]
fn a_summary_takes_the_place_of_what_was_compacted() {
    let mut session = chat(
        (0..40)
            .map(|_| message(Role::User, vec![text(1_000)]))
            .collect(),
    );
    assert_eq!(usage(&session, None).tokens(PartId::Messages), 40_000);
    session.compaction = Some(StoredCompactionState {
        summary_text: "word".repeat(700),
        covers_up_to_turn: 30,
        original_turn_count: 30,
        compacted_count: 30,
        ..Default::default()
    });
    let after = usage(&session, None);
    assert_eq!(after.tokens(PartId::Summary), 700);
    assert_eq!(after.tokens(PartId::Messages), 10_000);
    assert_eq!(after.used, 20_700);
}

#[test]
fn the_parts_always_add_up() {
    let session = chat(vec![message(Role::User, vec![text(7_777)])]);
    for total in [1, 999, 10_000, 12_345, 33_333, 177_777, 1_000_001] {
        usage(&session, Some(total));
    }
    let nothing = Estimate::default().usage("model".into(), 0, None, None);
    assert_eq!((nothing.used, nothing.percent(5)), (0, 0.0));
}

#[test]
fn long_lists_end_with_a_sum() {
    let mut estimate = Estimate::default();
    for n in 1..=100 {
        estimate.add(PartId::Skills, format!("skill-{n:03}"), n * CHARS_PER_TOKEN);
    }
    let usage = estimate.usage("model".into(), 200_000, None, None);
    let skills = items(&usage, PartId::Skills);
    assert_eq!(skills.len(), MAX_ITEMS);
    assert_eq!(skills[0], ("skill-100", 100));
    assert_eq!(skills[MAX_ITEMS - 1], ("61 more", (1..=61).sum()));
}

#[test]
fn a_running_turn_is_followed_without_its_agent() {
    let session = chat(vec![message(Role::User, vec![text(1_000)])]);
    let estimate = estimate(&session);
    let before = estimate.usage("model".into(), 200_000, None, None);
    note_request("running-test", estimate, before.clone());
    assert_eq!(of_running_turn("running-test"), Some(before));
    note_measured("running-test", 60_000);
    let now = of_running_turn("running-test").unwrap();
    assert_eq!((now.used, now.measured), (60_000, true));
    assert_eq!(now.model, "model");
    assert!(of_running_turn("another-chat").is_none());
}

#[test]
fn sizes_are_short() {
    for (tokens, short) in [
        (0, "0"),
        (359, "359"),
        (3_900, "3.9k"),
        (10_000, "10k"),
        (71_940, "71.9k"),
        (99_960, "100k"),
        (187_400, "187k"),
        (999_600, "1M"),
        (1_050_000, "1.05M"),
    ] {
        assert_eq!(short_tokens(tokens), short, "{tokens}");
    }
}

#[test]
fn the_report_says_what_to_do() {
    let mut messages = tool_round("bash", serde_json::json!({}), 80_000).to_vec();
    // The last 10 messages stay as they are, so there is nothing to free yet.
    assert_eq!(usage(&chat(messages.clone()), Some(100_000)).tip, None);
    messages.extend((0..10).map(|_| message(Role::User, vec![text(10)])));
    let mut full = usage(&chat(messages), Some(100_000));
    assert!(
        (80_000..95_000).contains(&full.compactable),
        "{}",
        full.compactable
    );
    let tip = full.tip.clone().unwrap();
    assert!(
        tip.starts_with("Older messages take ") && tip.contains("/compact"),
        "{tip}"
    );

    full.auto_compact = Some(AutoCompact {
        at: 105_000,
        automatic: 160_000,
        chosen: true,
        price_step: None,
        sizes: vec![],
    });
    let report = full.report();
    for line in [
        "Context: 100k of 200k tokens · 50% used",
        "Auto-compact at 105k (52%), chosen by you",
        "Free space: 100k (50.0%)",
    ] {
        assert!(report.contains(line), "{line} in\n{report}");
    }
    assert!(
        report::tip(&full)
            .unwrap()
            .contains("soon compacts by itself, at 105k")
    );
    let small = usage(&chat(vec![message(Role::User, vec![text(100)])]), None);
    assert_eq!(small.tip, None);
}
