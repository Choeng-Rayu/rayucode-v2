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

    let base_api = format_messages_with_cache(format_messages(&base, "claude-test"), false);
    let mem_api = format_messages_with_cache(format_messages(&with_memory, "claude-test"), false);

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
    let formatted = format_messages(&messages, "claude-test");
    assert_eq!(formatted.len(), 3);
    assert_eq!(formatted[2].role, "user");
}

/// One step of a tool loop, stored the way the agent stores it.
fn tool_step(thinking: ContentBlock) -> Vec<Message> {
    let mut step = text_msg(Role::Assistant, "I read the code first.");
    step.content.extend([
        thinking,
        ContentBlock::ToolUse {
            id: "call_1".to_string(),
            name: "read".to_string(),
            input: json!({"file_path": "app.py"}),
            thought_signature: None,
        },
    ]);
    let mut result = text_msg(Role::User, "");
    result.content = vec![ContentBlock::ToolResult {
        tool_use_id: "call_1".to_string(),
        content: "print('app')".to_string(),
        is_error: None,
    }];
    vec![text_msg(Role::User, "Use Option A"), step, result]
}

fn unsigned(text: &str) -> ContentBlock {
    ContentBlock::Reasoning {
        text: text.to_string(),
    }
}

fn wire(messages: &[Message], model: &str) -> Value {
    serde_json::to_value(format_messages(messages, model)).expect("serialize messages")
}

#[test]
fn a_model_that_does_not_sign_gets_its_thinking_back_in_a_tool_loop() {
    let messages = tool_step(unsigned("Plan for Option A: read, write, finish."));
    for model in ["deepseek-4.1-flash-1017-special", "glm-5.4", "qwen4-max"] {
        let sent = wire(&messages, model);
        assert_eq!(
            sent[1]["content"][0],
            json!({
                "type": "thinking",
                "thinking": "Plan for Option A: read, write, finish.",
                "signature": ""
            }),
            "{model} would have to plan again"
        );
        assert_eq!(sent[1]["content"][1]["type"], "text");
        assert_eq!(sent[1]["content"][2]["type"], "tool_use");
        assert_eq!(sent[2]["content"][0]["type"], "tool_result");
    }
}

#[test]
fn claude_never_gets_thinking_without_a_signature() {
    let messages = tool_step(unsigned("from another model"));
    let sent = wire(&messages, "claude-sonnet-5.5");
    assert_eq!(sent[1]["content"][0]["type"], "text");
    assert!(!sent.to_string().contains("thinking"));

    let signed = tool_step(ContentBlock::AnthropicThinking {
        thinking: "my own".to_string(),
        signature: "sig-1".to_string(),
    });
    assert!(
        wire(&signed, "claude-sonnet-5.5")
            .to_string()
            .contains("sig-1")
    );
}

#[test]
fn thinking_alone_is_not_sent_as_an_answer() {
    let mut empty_reply = text_msg(Role::Assistant, "");
    empty_reply.content = vec![unsigned("I wonder...")];
    let messages = vec![
        text_msg(Role::User, "Hello"),
        empty_reply,
        text_msg(Role::User, "Go on"),
    ];
    let sent = wire(&messages, "deepseek-4.1-flash-1017-special");
    assert_eq!(sent.as_array().map(Vec::len), Some(1));
    assert_eq!(sent[0]["role"], "user");
}
