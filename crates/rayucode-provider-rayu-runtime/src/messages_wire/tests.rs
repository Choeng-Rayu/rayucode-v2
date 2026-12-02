use super::*;
use rayucode_message_types::{ContentBlock, Message, Role};
use serde_json::json;

fn text_msg(role: Role, text: &str) -> Message {
    Message {
        role,
        content: vec![ContentBlock::Text {
            text: text.to_string(),
            cache_control: None,
        }],
        timestamp: None,
        tool_duration_ms: None,
    }
}

fn base_conversation() -> Vec<Message> {
    vec![
        text_msg(Role::User, "Q1"),
        text_msg(Role::Assistant, "A1"),
        text_msg(Role::User, "Q2"),
        text_msg(Role::Assistant, "A2"),
        text_msg(Role::User, "Q3"),
    ]
}

fn breakpoint_anchors(messages: &[ApiMessage]) -> Vec<(usize, String)> {
    messages
        .iter()
        .enumerate()
        .filter_map(|(i, msg)| {
            let has_bp = msg.content.iter().any(|block| {
                matches!(
                    block,
                    ApiContentBlock::Text {
                        cache_control: Some(_),
                        ..
                    } | ApiContentBlock::ToolUse {
                        cache_control: Some(_),
                        ..
                    }
                )
            });
            has_bp.then(|| (i, msg.role.clone()))
        })
        .collect()
}

fn cached_prefix_json(messages: &[ApiMessage]) -> String {
    let last_bp = breakpoint_anchors(messages)
        .last()
        .map(|(idx, _)| *idx)
        .expect("expected at least one cache breakpoint");
    serde_json::to_string(&messages[..=last_bp]).expect("serialize cached prefix")
}

#[test]
fn breakpoints_anchor_on_assistant_messages_and_survive_trailing_memory() {
    let base = base_conversation();
    let mut with_memory = base.clone();
    with_memory.push(text_msg(
        Role::User,
        "<memory>relevant recall injected for this turn</memory>",
    ));

    let base_api = format_messages_with_cache(format_messages(&base), false);
    let mem_api = format_messages_with_cache(format_messages(&with_memory), false);

    assert_eq!(breakpoint_anchors(&base_api), breakpoint_anchors(&mem_api));
    assert_eq!(cached_prefix_json(&base_api), cached_prefix_json(&mem_api));
}

#[test]
fn format_tools_removes_top_level_combinators_for_gateway() {
    let tool = ToolDefinition {
        name: "custom".to_string(),
        description: "schema compatibility regression".to_string(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "action": {"type": "string"},
                "nested_union": {
                    "anyOf": [{"type": "string"}, {"type": "array", "items": {"type": "string"}}]
                }
            },
            "required": ["action"],
            "oneOf": [
                {"type": "object", "properties": {"label": {"type": "string"}}},
                {"type": "object", "properties": {"task_id": {"type": "string"}}}
            ],
            "allOf": [
                {"type": "object", "properties": {"intent": {"type": "string"}}, "required": ["intent"]}
            ]
        }),
        defer_loading: false,
    };

    let formatted = format_tools(&[tool], false);
    let schema = &formatted[0].input_schema;
    for keyword in ["oneOf", "anyOf", "allOf"] {
        assert!(schema.get(keyword).is_none());
    }
    for property in ["action", "nested_union", "label", "task_id", "intent"] {
        assert!(schema["properties"].get(property).is_some());
    }
    assert!(schema["properties"]["nested_union"].get("anyOf").is_some());
    assert_eq!(schema["required"], json!(["action", "intent"]));
}

#[test]
fn trailing_assistant_message_gets_continuation_user_turn() {
    let messages = vec![
        text_msg(Role::User, "Hello"),
        text_msg(Role::Assistant, "Partial reply"),
    ];
    let formatted = format_messages(&messages);
    assert_eq!(formatted.len(), 3);
    assert_eq!(formatted[2].role, "user");
}
