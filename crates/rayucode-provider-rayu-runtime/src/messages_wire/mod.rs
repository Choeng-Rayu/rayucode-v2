//! Anthropic Messages HTTP wire codec used by the Rayu hosted gateway
//! (`POST {gateway}/anthropic/v1/messages`).
//!
//! Pure request serialization, prompt-cache breakpoint placement, tool schema
//! normalization, Gemini-3 thought-signature propagation, and persisted history
//! repair. Kept self-contained inside `rayucode-provider-rayu-runtime` so the
//! Rayu runtime has no dependency on third-party provider crates.

mod history_repair;
use history_repair::{
    answer_unpaired_tool_uses, apply_tool_references, dedupe_tool_results, dedupe_tool_uses,
    hoist_late_tool_results, repair_dangling_anthropic_server_tools, rewrite_orphaned_tool_results,
};

use rayucode_message_types::{
    ContentBlock, Message, Role, TOOL_OUTPUT_MISSING_TEXT, ToolDefinition, sanitize_tool_id,
};
use serde::Serialize;
use serde_json::Value;

/// Minimal user turn appended when a formatted conversation would otherwise end
/// on an assistant message, which Anthropic-surface models reject on non-prefill
/// endpoints.
pub(crate) const CONTINUATION_USER_TURN: &str = "Continue.";

pub(crate) fn format_messages(messages: &[Message], model: &str) -> Vec<ApiMessage> {
    format_messages_with_native(messages, &[], false, accepts_unsigned_thinking(model))
}

/// Whether thinking without a signature can be sent back to `model`.
///
/// Claude rejects a thinking block whose signature is not its own. The other
/// hosted models never sign, and the gateway marks their thinking with an
/// empty signature. They need it back to go on with a plan after a tool call.
fn accepts_unsigned_thinking(model: &str) -> bool {
    !model.to_ascii_lowercase().contains("claude")
}

pub(crate) fn format_messages_with_native(
    messages: &[Message],
    api_tools: &[ApiTool],
    native_replay: bool,
    unsigned_thinking: bool,
) -> Vec<ApiMessage> {
    use std::collections::HashSet;
    let available: HashSet<&str> = api_tools.iter().map(|tool| tool.name.as_str()).collect();

    let repaired_messages = repair_dangling_anthropic_server_tools(messages);
    let repaired_messages = dedupe_tool_uses(&repaired_messages);
    let messages = &dedupe_tool_results(&repaired_messages);
    let messages = &hoist_late_tool_results(messages);

    let mut tool_use_ids: HashSet<String> = HashSet::new();
    let mut tool_result_ids: HashSet<String> = HashSet::new();

    for msg in messages {
        for block in &msg.content {
            match block {
                ContentBlock::ToolUse { id, .. } => {
                    tool_use_ids.insert(id.clone());
                }
                ContentBlock::ToolResult { tool_use_id, .. } => {
                    tool_result_ids.insert(tool_use_id.clone());
                }
                _ => {}
            }
        }
    }

    let dangling: HashSet<_> = tool_use_ids.difference(&tool_result_ids).cloned().collect();
    if !dangling.is_empty() {
        rayucode_logging::info(&format!(
            "[rayu-wire] Repairing {} dangling tool_use(s) by injecting synthetic tool_results",
            dangling.len()
        ));
    }

    let mut result: Vec<ApiMessage> = Vec::new();

    for msg in messages {
        let role = match msg.role {
            Role::User => "user",
            Role::Assistant => "assistant",
        };

        let mut content =
            format_content_blocks_with_native(&msg.content, native_replay, unsigned_thinking);
        apply_tool_references(&mut content, &msg.content, &available);

        if !content.is_empty() {
            result.push(ApiMessage {
                role: role.to_string(),
                content,
            });
        }

        if matches!(msg.role, Role::Assistant) {
            let mut synthetic_results: Vec<ApiContentBlock> = Vec::new();
            for block in &msg.content {
                if let ContentBlock::ToolUse { id, .. } = block
                    && dangling.contains(id)
                {
                    synthetic_results.push(ApiContentBlock::ToolResult {
                        tool_use_id: sanitize_tool_id(id),
                        content: ToolResultContent::Text(
                            "[Session interrupted before tool execution completed]".to_string(),
                        ),
                        is_error: true,
                    });
                }
            }
            if !synthetic_results.is_empty() {
                result.push(ApiMessage {
                    role: "user".to_string(),
                    content: synthetic_results,
                });
            }
        }
    }

    let pre_merge_count = result.len();
    let mut merged: Vec<ApiMessage> = Vec::new();
    for msg in result {
        if let Some(last) = merged.last_mut()
            && last.role == msg.role
        {
            last.content.extend(msg.content);
            continue;
        }
        merged.push(msg);
    }

    if merged.len() != pre_merge_count {
        rayucode_logging::info(&format!(
            "[rayu-wire] Merged {} consecutive same-role messages",
            pre_merge_count - merged.len()
        ));
    }

    for msg in merged.iter_mut().filter(|m| m.role == "user") {
        let first_non_result = msg
            .content
            .iter()
            .position(|b| !matches!(b, ApiContentBlock::ToolResult { .. }));
        let needs_reorder = first_non_result.is_some_and(|start| {
            msg.content[start..]
                .iter()
                .any(|b| matches!(b, ApiContentBlock::ToolResult { .. }))
        });
        if needs_reorder {
            let (results, rest): (Vec<_>, Vec<_>) = std::mem::take(&mut msg.content)
                .into_iter()
                .partition(|b| matches!(b, ApiContentBlock::ToolResult { .. }));
            msg.content = results;
            msg.content.extend(rest);
        }
    }

    rewrite_orphaned_tool_results(&mut merged);
    answer_unpaired_tool_uses(&mut merged);

    if merged
        .last()
        .is_some_and(|last| last.role == "assistant" && !is_paused_server_tool_turn(last))
    {
        rayucode_logging::warn(
            "[rayu-wire] Conversation ended with an assistant message; appending a \
             continuation user turn to avoid a model prefill rejection (400)",
        );
        merged.push(ApiMessage {
            role: "user".to_string(),
            content: vec![ApiContentBlock::Text {
                text: CONTINUATION_USER_TURN.to_string(),
                cache_control: None,
            }],
        });
    }

    for (i, msg) in merged.iter().enumerate() {
        if msg.role == "assistant" {
            let tool_uses: Vec<&String> = msg
                .content
                .iter()
                .filter_map(|b| {
                    if let ApiContentBlock::ToolUse { id, .. } = b {
                        Some(id)
                    } else {
                        None
                    }
                })
                .collect();

            if !tool_uses.is_empty() {
                if let Some(next) = merged.get(i + 1) {
                    if next.role != "user" {
                        rayucode_logging::warn(&format!(
                            "[rayu-wire] Message {} has tool_use but next message is {} (should be user)",
                            i, next.role
                        ));
                    } else {
                        let tool_results: std::collections::HashSet<&String> = next
                            .content
                            .iter()
                            .filter_map(|b| {
                                if let ApiContentBlock::ToolResult { tool_use_id, .. } = b {
                                    Some(tool_use_id)
                                } else {
                                    None
                                }
                            })
                            .collect();

                        for tu_id in &tool_uses {
                            if !tool_results.contains(*tu_id) {
                                rayucode_logging::warn(&format!(
                                    "[rayu-wire] Message {} has tool_use {} but no matching tool_result in message {}",
                                    i,
                                    tu_id,
                                    i + 1
                                ));
                            }
                        }
                    }
                } else {
                    rayucode_logging::warn(&format!(
                        "[rayu-wire] Message {} has tool_use but no next message",
                        i
                    ));
                }
            }
        }
    }

    merged
}

fn is_paused_server_tool_turn(message: &ApiMessage) -> bool {
    matches!(message.content.last(), Some(ApiContentBlock::Raw(_)))
}

fn format_content_blocks_with_native(
    blocks: &[ContentBlock],
    native_replay: bool,
    unsigned_thinking: bool,
) -> Vec<ApiContentBlock> {
    let mut result: Vec<ApiContentBlock> = Vec::new();
    let mut native_call_inputs: std::collections::HashMap<String, Value> =
        std::collections::HashMap::new();
    for block in blocks {
        match block {
            ContentBlock::ProviderNative { provider, item } => {
                use rayucode_message_types::provider_native;
                let display = provider_native::provider_native_display(provider, item);
                if let Some(display) = &display
                    && display.output.is_none()
                    && let Some(input) = &display.input
                {
                    native_call_inputs.insert(display.id.clone(), input.clone());
                }
                let is_anthropic_block = provider == provider_native::PROVIDER_NATIVE_ANTHROPIC
                    && item
                        .get("type")
                        .and_then(Value::as_str)
                        .is_some_and(provider_native::is_anthropic_server_tool_block);
                if native_replay && is_anthropic_block {
                    result.push(ApiContentBlock::Raw(item.clone()));
                } else if let Some(text) = provider_native::provider_native_text_fallback(
                    provider,
                    item,
                    display
                        .as_ref()
                        .and_then(|display| native_call_inputs.get(&display.id)),
                ) {
                    result.push(ApiContentBlock::Text {
                        text,
                        cache_control: None,
                    });
                }
            }
            ContentBlock::Text { text, .. } => {
                if let Some(ApiContentBlock::ToolResult {
                    content: ToolResultContent::Blocks(blocks),
                    ..
                }) = result.last_mut()
                    && blocks
                        .iter()
                        .any(|b| matches!(b, ToolResultContentBlock::Image { .. }))
                {
                    blocks.push(ToolResultContentBlock::Text { text: text.clone() });
                } else {
                    result.push(ApiContentBlock::Text {
                        text: text.clone(),
                        cache_control: None,
                    });
                }
            }
            ContentBlock::AnthropicThinking {
                thinking,
                signature,
            } => {
                result.push(ApiContentBlock::Thinking {
                    thinking: thinking.clone(),
                    signature: signature.clone(),
                });
            }
            ContentBlock::Reasoning { text } if unsigned_thinking && !text.trim().is_empty() => {
                // The model thinks before it writes, but the text is stored first.
                let position = result
                    .iter()
                    .take_while(|block| matches!(block, ApiContentBlock::Thinking { .. }))
                    .count();
                result.insert(
                    position,
                    ApiContentBlock::Thinking {
                        thinking: text.clone(),
                        signature: String::new(),
                    },
                );
            }
            ContentBlock::ToolUse {
                id, name, input, ..
            } => {
                result.push(ApiContentBlock::ToolUse {
                    id: sanitize_tool_id(id),
                    name: name.clone(),
                    input: if input.is_object() {
                        input.clone()
                    } else {
                        serde_json::json!({})
                    },
                    cache_control: None,
                    thought_signature: None,
                });
            }
            ContentBlock::ToolResult {
                tool_use_id,
                content,
                is_error,
            } => {
                result.push(ApiContentBlock::ToolResult {
                    tool_use_id: sanitize_tool_id(tool_use_id),
                    content: ToolResultContent::Text(content.clone()),
                    is_error: is_error.unwrap_or(false),
                });
            }
            ContentBlock::Image { media_type, data } => {
                let img_block = ToolResultContentBlock::Image {
                    source: ApiImageSource {
                        kind: "base64".to_string(),
                        media_type: media_type.clone(),
                        data: data.clone(),
                    },
                };
                if let Some(ApiContentBlock::ToolResult { content, .. }) = result.last_mut() {
                    match content {
                        ToolResultContent::Text(text) => {
                            let text_block = ToolResultContentBlock::Text {
                                text: std::mem::take(text),
                            };
                            *content = ToolResultContent::Blocks(vec![text_block, img_block]);
                        }
                        ToolResultContent::Blocks(blocks) => {
                            blocks.push(img_block);
                        }
                    }
                } else {
                    result.push(ApiContentBlock::Image {
                        source: ApiImageSource {
                            kind: "base64".to_string(),
                            media_type: media_type.clone(),
                            data: data.clone(),
                        },
                    });
                }
            }
            _ => {}
        }
    }
    // Thinking without an answer or a tool call is an empty reply. Leave it out.
    if result.iter().all(
        |block| matches!(block, ApiContentBlock::Thinking { signature, .. } if signature.is_empty()),
    ) {
        result.clear();
    }
    result
}

fn anthropic_input_schema(schema: &Value) -> Value {
    rayucode_schema_dialect::normalize(schema, &rayucode_schema_dialect::registry::ANTHROPIC)
}

pub(crate) fn format_tools(tools: &[ToolDefinition], cache_ttl_1h: bool) -> Vec<ApiTool> {
    let out = tools
        .iter()
        .map(|tool| ApiTool {
            name: tool.name.clone(),
            description: tool.description.clone(),
            input_schema: anthropic_input_schema(&tool.input_schema),
            cache_control: None,
            defer_loading: tool.defer_loading,
        })
        .collect();
    finish_tool_list(out, cache_ttl_1h)
}

fn finish_tool_list(tools: Vec<ApiTool>, cache_ttl_1h: bool) -> Vec<ApiTool> {
    let (mut out, mut deferred): (Vec<ApiTool>, Vec<ApiTool>) =
        tools.into_iter().partition(|tool| !tool.defer_loading);
    if out.is_empty() {
        for tool in &mut deferred {
            tool.defer_loading = false;
        }
        std::mem::swap(&mut out, &mut deferred);
    }
    if let Some(last) = out.last_mut() {
        last.cache_control = Some(CacheControlParam::ephemeral(cache_ttl_1h));
    }
    out.extend(deferred);
    out
}

#[derive(Serialize, Clone)]
pub(crate) struct ApiRequest {
    pub model: String,
    pub max_tokens: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub system: Option<ApiSystem>,
    pub messages: Vec<ApiMessage>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tools: Option<Vec<ApiToolParam>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<ApiMetadata>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thinking: Option<ApiThinking>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_config: Option<ApiOutputConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub service_tier: Option<String>,
    pub stream: bool,
}

#[derive(Serialize, Clone)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum ApiThinking {
    Adaptive {
        #[serde(skip_serializing_if = "Option::is_none")]
        display: Option<&'static str>,
        #[serde(skip_serializing_if = "Option::is_none")]
        block_binding: Option<ApiThinkingBlockBinding>,
    },
    Enabled {
        budget_tokens: u32,
    },
    Disabled,
}

#[derive(Serialize, Clone)]
pub(crate) struct ApiThinkingBlockBinding {
    pub prefix_mismatch_behavior: &'static str,
}

#[derive(Serialize, Clone)]
pub(crate) struct ApiOutputConfig {
    pub effort: String,
}

#[derive(Serialize, Clone)]
pub(crate) struct ApiMetadata {
    pub user_id: String,
}

#[derive(Serialize, Clone)]
#[serde(untagged)]
pub(crate) enum ApiSystem {
    Blocks(Vec<ApiSystemBlock>),
}

#[derive(Serialize, Clone)]
pub(crate) struct CacheControlParam {
    #[serde(rename = "type")]
    pub kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ttl: Option<&'static str>,
}

impl CacheControlParam {
    fn ephemeral(cache_ttl_1h: bool) -> Self {
        if cache_ttl_1h {
            Self {
                kind: "ephemeral",
                ttl: Some("1h"),
            }
        } else {
            Self {
                kind: "ephemeral",
                ttl: None,
            }
        }
    }
}

#[derive(Serialize, Clone)]
pub(crate) struct ApiSystemBlock {
    #[serde(rename = "type")]
    pub block_type: &'static str,
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_control: Option<CacheControlParam>,
}

pub(crate) fn build_system_param_split(
    static_part: &str,
    dynamic_part: &str,
    cache_ttl_1h: bool,
) -> Option<ApiSystem> {
    let has_static = !static_part.is_empty();
    let has_dynamic = !dynamic_part.is_empty();

    if !has_static && !has_dynamic {
        None
    } else {
        let mut blocks = Vec::new();
        if has_static {
            blocks.push(ApiSystemBlock {
                block_type: "text",
                text: static_part.to_string(),
                cache_control: Some(CacheControlParam::ephemeral(cache_ttl_1h)),
            });
        }
        if has_dynamic {
            blocks.push(ApiSystemBlock {
                block_type: "text",
                text: dynamic_part.to_string(),
                cache_control: None,
            });
        }
        Some(ApiSystem::Blocks(blocks))
    }
}

/// Attach `thought_signature` values from source `ContentBlock::ToolUse` blocks
/// onto the matching formatted `ApiContentBlock::ToolUse` blocks (by sanitized
/// tool id) so Gemini-3 tool-call continuations stay stateless across gateway
/// instances.
pub(crate) fn attach_tool_thought_signatures(
    api_messages: &mut [ApiMessage],
    source_messages: &[Message],
) {
    let mut sigs: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    for msg in source_messages {
        for block in &msg.content {
            if let ContentBlock::ToolUse {
                id,
                thought_signature: Some(sig),
                ..
            } = block
                && !sig.is_empty()
            {
                sigs.insert(sanitize_tool_id(id), sig.clone());
            }
        }
    }
    if sigs.is_empty() {
        return;
    }
    for msg in api_messages {
        for block in &mut msg.content {
            if let ApiContentBlock::ToolUse {
                id,
                thought_signature,
                ..
            } = block
                && let Some(sig) = sigs.get(id)
            {
                *thought_signature = Some(sig.clone());
            }
        }
    }
}

pub(crate) fn format_messages_with_cache(
    mut messages: Vec<ApiMessage>,
    cache_ttl_1h: bool,
) -> Vec<ApiMessage> {
    add_message_cache_breakpoint(&mut messages, cache_ttl_1h);
    messages
}

pub(crate) fn add_message_cache_breakpoint(messages: &mut [ApiMessage], cache_ttl_1h: bool) {
    rayucode_logging::info(&format!(
        "Conversation caching: {} messages to process",
        messages.len()
    ));

    if messages.len() < 3 {
        rayucode_logging::info("Conversation caching: too few messages, skipping");
        return;
    }

    let mut assistant_indices: Vec<usize> = Vec::with_capacity(2);
    for (i, msg) in messages.iter().enumerate().rev() {
        if msg.role == "assistant" {
            assistant_indices.push(i);
            if assistant_indices.len() == 2 {
                break;
            }
        }
    }

    if assistant_indices.is_empty() {
        rayucode_logging::info("Conversation caching: no assistant message found");
        return;
    }

    let total = assistant_indices.len();
    for (slot, &idx) in assistant_indices.iter().enumerate() {
        let label = if slot == 0 {
            "WRITE (newest)"
        } else {
            "READ (prev-turn)"
        };
        let mut added = false;
        if let Some(msg) = messages.get_mut(idx) {
            for block in msg.content.iter_mut().rev() {
                match block {
                    ApiContentBlock::Text { cache_control, .. }
                    | ApiContentBlock::ToolUse { cache_control, .. } => {
                        *cache_control = Some(CacheControlParam::ephemeral(cache_ttl_1h));
                        added = true;
                        break;
                    }
                    _ => {}
                }
            }
        }
        if added {
            rayucode_logging::info(&format!(
                "Conversation caching: breakpoint {}/{} at message {} [{}]",
                slot + 1,
                total,
                idx,
                label
            ));
        } else {
            rayucode_logging::info(&format!(
                "Conversation caching: no cacheable block in assistant message {} [{}]",
                idx, label
            ));
        }
    }
}

#[derive(Serialize, Clone)]
pub(crate) struct ApiMessage {
    pub role: String,
    pub content: Vec<ApiContentBlock>,
}

#[derive(Serialize, Clone)]
#[serde(tag = "type")]
pub(crate) enum ApiContentBlock {
    #[serde(rename = "text")]
    Text {
        text: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        cache_control: Option<CacheControlParam>,
    },
    #[serde(rename = "tool_use")]
    ToolUse {
        id: String,
        name: String,
        input: Value,
        #[serde(skip_serializing_if = "Option::is_none")]
        cache_control: Option<CacheControlParam>,
        #[serde(skip_serializing_if = "Option::is_none")]
        thought_signature: Option<String>,
    },
    #[serde(rename = "tool_result")]
    ToolResult {
        tool_use_id: String,
        content: ToolResultContent,
        #[serde(skip_serializing_if = "std::ops::Not::not")]
        is_error: bool,
    },
    #[serde(rename = "thinking")]
    Thinking { thinking: String, signature: String },
    #[serde(rename = "image")]
    Image { source: ApiImageSource },
    #[serde(untagged)]
    Raw(Value),
}

#[derive(Serialize, Clone)]
#[serde(untagged)]
pub(crate) enum ToolResultContent {
    Text(String),
    Blocks(Vec<ToolResultContentBlock>),
}

#[derive(Serialize, Clone)]
#[serde(tag = "type")]
pub(crate) enum ToolResultContentBlock {
    #[serde(rename = "text")]
    Text { text: String },
    #[serde(rename = "image")]
    Image { source: ApiImageSource },
    #[serde(rename = "tool_reference")]
    ToolReference { tool_name: String },
}

#[derive(Serialize, Clone)]
pub(crate) struct ApiImageSource {
    #[serde(rename = "type")]
    pub kind: String,
    pub media_type: String,
    pub data: String,
}

#[derive(Serialize, Clone)]
pub(crate) struct ApiTool {
    pub name: String,
    pub description: String,
    pub input_schema: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_control: Option<CacheControlParam>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub defer_loading: bool,
}

#[derive(Serialize, Clone)]
#[serde(untagged)]
pub(crate) enum ApiToolParam {
    Custom(ApiTool),
    Server(Value),
}

pub(crate) fn request_tools(custom: Vec<ApiTool>, server: Vec<Value>) -> Option<Vec<ApiToolParam>> {
    let (eager, deferred): (Vec<ApiTool>, Vec<ApiTool>) =
        custom.into_iter().partition(|tool| !tool.defer_loading);
    let mut out: Vec<ApiToolParam> = eager.into_iter().map(ApiToolParam::Custom).collect();
    out.extend(server.into_iter().map(ApiToolParam::Server));
    out.extend(deferred.into_iter().map(ApiToolParam::Custom));
    (!out.is_empty()).then_some(out)
}

#[cfg(test)]
mod tests;
