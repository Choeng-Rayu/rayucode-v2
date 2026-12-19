use super::{Registry, Tool, ToolContext, ToolOutput, WeakRegistry};
use crate::bus::{BatchProgress, BatchSubcallMetrics, BatchSubcallProgress, BatchSubcallState};
use crate::message::ToolCall;
use anyhow::Result;
use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::time::Instant;

const MAX_PARALLEL: usize = 10;

/// Aggregate byte budget shared across a `batch` invocation or a native
/// parallel read-only wave using water-filling (unused space from smaller
/// results flows to larger results before any result is truncated).
pub(crate) const PARALLEL_OUTPUT_TOTAL_BUDGET_BYTES: usize = 80_000;

/// Water-filling (max-min fair) byte budget allocator.
///
/// Entries that fit within the current fair share keep their full length and
/// return their unused bytes to the remaining pool, so small tool results never
/// starve larger sibling reads in the same batch or parallel wave.
pub(crate) fn allocate_output_budgets(lengths: &[usize], total_budget: usize) -> Vec<usize> {
    let n = lengths.len();
    if n == 0 {
        return Vec::new();
    }
    let total_len: usize = lengths.iter().copied().sum();
    if total_len <= total_budget {
        return lengths.to_vec();
    }

    let mut budgets = vec![0usize; n];
    let mut active: Vec<usize> = (0..n).collect();
    let mut remaining = total_budget;

    while !active.is_empty() {
        let fair_share = remaining / active.len();
        let mut shrunk = false;
        let mut next_active = Vec::with_capacity(active.len());
        for idx in active {
            if lengths[idx] <= fair_share {
                budgets[idx] = lengths[idx];
                remaining = remaining.saturating_sub(lengths[idx]);
                shrunk = true;
            } else {
                next_active.push(idx);
            }
        }
        active = next_active;
        if !shrunk {
            let count = active.len();
            if count > 0 {
                let base = remaining / count;
                let extra = remaining % count;
                for (pos, idx) in active.into_iter().enumerate() {
                    budgets[idx] = base + usize::from(pos < extra);
                }
            }
            break;
        }
    }

    budgets
}

/// Truncate a single tool output cleanly to `max_bytes` at a complete line
/// boundary, preserving actionable continuation instructions and updating
/// `read_range` metadata when a `read` result is shortened.
///
/// Returns `true` when truncation occurred.
pub(crate) fn truncate_output_to_budget(
    tool_name: &str,
    output: &mut ToolOutput,
    max_bytes: usize,
) -> bool {
    let orig_bytes = output.output.len();
    if orig_bytes <= max_bytes {
        return false;
    }

    if tool_name == "read"
        && super::read::truncate_numbered_output(
            output,
            max_bytes,
            "truncated to fit parallel output budget",
        )
    {
        return true;
    }

    const FOOTER_RESERVE_BYTES: usize = 200;
    let body_budget = max_bytes.saturating_sub(FOOTER_RESERVE_BYTES).max(1);
    let safe_cut = output
        .output
        .floor_char_boundary(body_budget.min(orig_bytes));
    let kept = match output.output[..safe_cut].rfind('\n') {
        Some(nl) => &output.output[..=nl],
        None => &output.output[..safe_cut],
    };
    let kept_bytes = kept.len();
    let truncated = format!(
        "{}\n... [truncated to fit parallel output budget ({kept_bytes} of {orig_bytes} bytes shown); narrow the query or re-run standalone with accept_large_output: true if needed]\n",
        kept.trim_end_matches('\n'),
    );
    output.output = truncated;
    true
}

/// Apply the shared water-filling aggregate output budget across a native
/// parallel read-only tool wave (`MAX_PARALLEL_READ_WAVE`). Calls that
/// explicitly set `accept_large_output: true` are excluded from wave shrinking.
pub(crate) fn apply_parallel_wave_budget(
    wave_calls: &[ToolCall],
    wave_results: &mut [(Result<ToolOutput>, std::time::Duration, bool)],
    total_budget: usize,
) {
    let mut eligible_indices = Vec::new();
    let mut lengths = Vec::new();
    for (idx, (tc, (result, _, interrupted))) in
        wave_calls.iter().zip(wave_results.iter()).enumerate()
    {
        if *interrupted || super::accepts_large_output(&tc.input) {
            continue;
        }
        if let Ok(out) = result {
            eligible_indices.push(idx);
            lengths.push(out.output.len());
        }
    }
    if eligible_indices.len() < 2 {
        return;
    }
    let budgets = allocate_output_budgets(&lengths, total_budget);
    for (idx, budget) in eligible_indices.into_iter().zip(budgets) {
        let canonical = Registry::resolve_tool_name(&wave_calls[idx].name);
        if let Ok(out) = &mut wave_results[idx].0 {
            truncate_output_to_budget(canonical, out, budget);
        }
    }
}

const BATCH_DESCRIPTION: &str = "Run independent tool calls in parallel (1-10). Each tool_calls entry contains tool, intent, and the tool's normal arguments as sibling fields. Do not batch dependent calls or nest batch.";

pub(crate) fn generic_batch_schema() -> Value {
    json!({
        "type": "object",
        "required": ["tool_calls"],
        "properties": {
            "intent": super::intent_schema_property(),
            "tool_calls": {
                "type": "array",
                "items": {
                    "type": "object",
                    "required": ["tool", "intent"],
                    "properties": {
                        "tool": {
                            "type": "string",
                            "description": "Tool name."
                        },
                        "intent": super::intent_schema_property()
                    },
                    "additionalProperties": true
                },
                "minItems": 1,
                "maxItems": 10
            }
        }
    })
}

fn ordered_batch_subcalls(
    subcalls: &[(usize, String, Value)],
    running: &HashMap<usize, ToolCall>,
    completed: &HashMap<usize, (BatchSubcallState, BatchSubcallMetrics)>,
) -> Vec<BatchSubcallProgress> {
    let mut ordered: Vec<BatchSubcallProgress> = subcalls
        .iter()
        .map(|(i, tool_name, parameters)| {
            let tool_call = running.get(i).cloned().unwrap_or_else(|| ToolCall {
                id: format!("batch-{}-{}", i + 1, tool_name),
                name: tool_name.clone(),
                input: parameters.clone(),
                intent: ToolCall::intent_from_input(parameters),
                thought_signature: None,
            });
            let (state, metrics) = completed
                .get(i)
                .map(|(state, metrics)| (state.clone(), Some(*metrics)))
                .unwrap_or((BatchSubcallState::Running, None));

            BatchSubcallProgress {
                index: i + 1,
                tool_call,
                state,
                metrics,
            }
        })
        .collect();
    ordered.sort_by_key(|entry| entry.index);
    ordered
}

fn publish_progress(progress: BatchProgress) {
    // Use the same queue as Bash output for clients following this turn.
    // The bus also feeds the coordinator's worker status and legacy clients.
    super::bash_progress::publish_batch_progress(&progress);
    crate::bus::Bus::global().publish(crate::bus::BusEvent::BatchProgress(progress));
}

pub struct BatchTool {
    registry: WeakRegistry,
}

impl BatchTool {
    pub(super) fn new(registry: WeakRegistry) -> Self {
        Self { registry }
    }
}

#[derive(Deserialize)]
struct BatchInput {
    tool_calls: Vec<ToolCallInput>,
}

#[derive(Deserialize, Clone)]
struct ToolCallInput {
    #[serde(alias = "name")]
    tool: String,
    #[serde(default)]
    parameters: Option<Value>,
}

impl ToolCallInput {
    fn resolved_parameters(self) -> (String, Value) {
        if let Some(params) = self.parameters {
            return (self.tool, params);
        }
        (self.tool, Value::Object(Default::default()))
    }
}

/// Try to fix common LLM mistakes in batch tool_calls:
/// - Parameters placed at the same level as "tool" instead of nested under "parameters"
/// - "name" used instead of "tool" for the tool name key
/// - "arguments", "args", or "input" used instead of "parameters"
fn normalize_batch_input(mut input: Value) -> Value {
    if let Some(calls) = input.get_mut("tool_calls").and_then(|v| v.as_array_mut()) {
        for call in calls.iter_mut() {
            if let Some(obj) = call.as_object_mut() {
                // Normalize common tool-name key aliases ("name", "tool_name", "function") -> "tool"
                if !obj.contains_key("tool") {
                    for alias in ["name", "tool_name", "function"] {
                        if let Some(name_val) = obj.remove(alias) {
                            obj.insert("tool".to_string(), name_val);
                            break;
                        }
                    }
                }

                if !obj.contains_key("parameters") {
                    for alias in ["arguments", "args", "input"] {
                        if let Some(alias_val) = obj.remove(alias) {
                            obj.insert("parameters".to_string(), alias_val);
                            break;
                        }
                    }
                }

                // Canonical batch calls may keep the display intent beside
                // `parameters`. Forward it into the effective tool input so
                // live progress events and the nested tool execution retain it.
                let top_level_intent = obj
                    .get("intent")
                    .and_then(|value| value.as_str())
                    .map(str::trim)
                    .filter(|intent| !intent.is_empty())
                    .map(ToString::to_string);
                if let Some(intent) = top_level_intent
                    && let Some(params) = obj.get_mut("parameters").and_then(Value::as_object_mut)
                {
                    params.insert("intent".to_string(), Value::String(intent));
                }

                // Same forwarding for the oversized-output opt-in. The context
                // guard runs per sub-call inside registry.execute(), so a flag
                // left beside `parameters` would be silently dropped and the
                // sub-call withheld again. Models place it at either level.
                let top_level_accept = obj
                    .get(rayucode_tool_core::ACCEPT_LARGE_OUTPUT_KEY)
                    .filter(|value| !value.is_null())
                    .cloned();
                if let Some(accept) = top_level_accept
                    && let Some(params) = obj.get_mut("parameters").and_then(Value::as_object_mut)
                    && !params.contains_key(rayucode_tool_core::ACCEPT_LARGE_OUTPUT_KEY)
                {
                    params.insert(
                        rayucode_tool_core::ACCEPT_LARGE_OUTPUT_KEY.to_string(),
                        accept,
                    );
                }

                if !obj.contains_key("parameters") && obj.contains_key("tool") {
                    let tool_name = obj.get("tool").cloned();
                    let mut params = serde_json::Map::new();
                    let keys: Vec<String> = obj.keys().filter(|k| *k != "tool").cloned().collect();
                    for key in keys {
                        if let Some(val) = obj.remove(&key) {
                            params.insert(key, val);
                        }
                    }
                    if !params.is_empty() {
                        obj.insert("parameters".to_string(), Value::Object(params));
                    }
                    if let Some(name) = tool_name {
                        obj.insert("tool".to_string(), name);
                    }
                }
            }
        }
    }
    input
}

#[async_trait]
impl Tool for BatchTool {
    fn name(&self) -> &str {
        "batch"
    }

    fn description(&self) -> &str {
        BATCH_DESCRIPTION
    }

    fn parameters_schema(&self) -> Value {
        generic_batch_schema()
    }

    async fn execute(&self, input: Value, ctx: ToolContext) -> Result<ToolOutput> {
        let registry = self
            .registry
            .upgrade()
            .ok_or_else(|| anyhow::anyhow!("Batch tool registry is no longer available"))?;
        let batch_accepts_large = super::accepts_large_output(&input);
        let input = normalize_batch_input(input);
        let params: BatchInput = serde_json::from_value(input)?;

        if params.tool_calls.is_empty() {
            return Err(anyhow::anyhow!("No tool calls provided"));
        }

        if params.tool_calls.len() > MAX_PARALLEL {
            return Err(anyhow::anyhow!(
                "Maximum {} parallel tool calls allowed",
                MAX_PARALLEL
            ));
        }

        // Check for disallowed tools
        for tc in &params.tool_calls {
            if Registry::resolve_tool_name(&tc.tool) == "batch" {
                return Err(anyhow::anyhow!("Cannot batch the 'batch' tool"));
            }
            anyhow::ensure!(
                !super::ask_user_question::is_question(&tc.tool),
                "Call ask_user_question directly so it can wait for the user"
            );
        }

        // Execute all tools in parallel, emitting progress events as each completes
        let num_tools = params.tool_calls.len();
        use futures::StreamExt;
        let subcalls: Vec<(usize, String, Value)> = params
            .tool_calls
            .into_iter()
            .enumerate()
            .map(|(i, tc)| {
                let (tool_name, parameters) = tc.resolved_parameters();
                // Display and dispatch the canonical name (e.g. `functions.bash`
                // -> `bash`) while keeping SDK custom tool names intact.
                let tool_name =
                    Registry::resolve_tool_name_for_session(&ctx.session_id, &tool_name)
                        .to_string();
                (i, tool_name, parameters)
            })
            .collect();

        let mut running: HashMap<usize, ToolCall> = subcalls
            .iter()
            .map(|(i, tool_name, parameters)| {
                (
                    *i,
                    ToolCall {
                        id: format!("batch-{}-{}", i + 1, tool_name),
                        name: tool_name.clone(),
                        input: parameters.clone(),
                        intent: ToolCall::intent_from_input(parameters),
                        thought_signature: None,
                    },
                )
            })
            .collect();

        publish_progress(BatchProgress {
            session_id: ctx.session_id.clone(),
            tool_call_id: ctx.tool_call_id.clone(),
            total: num_tools,
            completed: 0,
            last_completed: None,
            running: running.values().cloned().collect(),
            subcalls: ordered_batch_subcalls(&subcalls, &running, &HashMap::new()),
        });

        let mut stream: futures::stream::FuturesUnordered<_> = subcalls
            .iter()
            .map(|(i, tool_name, parameters)| {
                let registry = registry.clone();
                let i = *i;
                let tool_name = tool_name.clone();
                let parameters = parameters.clone();
                let sub_ctx = ctx.for_subcall(format!("batch-{}-{}", i + 1, tool_name.clone()));
                async move {
                    let started = Instant::now();
                    let result = registry.execute(&tool_name, parameters, sub_ctx).await;
                    let duration_ms = started.elapsed().as_millis() as u64;
                    let output_bytes = match &result {
                        Ok(output) => output.output.len(),
                        Err(error) => format!("Error: {error}").len(),
                    } as u64;
                    (
                        i,
                        tool_name,
                        result,
                        BatchSubcallMetrics {
                            duration_ms,
                            output_bytes: Some(output_bytes),
                        },
                    )
                }
            })
            .collect();

        let mut results = Vec::with_capacity(num_tools);
        let mut completed = HashMap::new();
        let mut completed_count = 0usize;
        while let Some((i, tool_name, result, metrics)) = stream.next().await {
            completed_count += 1;
            let state = if result.is_err() {
                BatchSubcallState::Failed
            } else {
                BatchSubcallState::Succeeded
            };
            running.remove(&i);
            completed.insert(i, (state, metrics));
            publish_progress(BatchProgress {
                session_id: ctx.session_id.clone(),
                tool_call_id: ctx.tool_call_id.clone(),
                total: num_tools,
                completed: completed_count,
                last_completed: Some(tool_name.clone()),
                running: running.values().cloned().collect(),
                subcalls: ordered_batch_subcalls(&subcalls, &running, &completed),
            });
            results.push((i, tool_name, result, metrics));
        }
        // Restore original order
        results.sort_by_key(|(i, _, _, _)| *i);

        // Allocate aggregate output budget via water-filling so unused bytes
        // from smaller subcalls flow to larger sibling results, truncating at
        // complete line boundaries with preserved continuation hints.
        if !batch_accepts_large {
            let mut eligible_indices = Vec::new();
            let mut eligible_lengths = Vec::new();
            for (pos, (i, _, result, _)) in results.iter().enumerate() {
                let subcall_accepts_large = subcalls
                    .get(*i)
                    .is_some_and(|(_, _, params)| super::accepts_large_output(params));
                if !subcall_accepts_large
                    && let Ok(out) = result
                {
                    eligible_indices.push(pos);
                    eligible_lengths.push(out.output.len());
                }
            }
            let allocated_budgets =
                allocate_output_budgets(&eligible_lengths, PARALLEL_OUTPUT_TOTAL_BUDGET_BYTES);
            for (pos, budget) in eligible_indices.into_iter().zip(allocated_budgets) {
                let (_, ref tool_name, ref mut result, ref mut metrics) = results[pos];
                if let Ok(out) = result
                    && truncate_output_to_budget(tool_name, out, budget)
                {
                    metrics.output_bytes = Some(out.output.len() as u64);
                }
            }
        }

        // Format results
        let mut output = String::new();
        let mut images = Vec::new();
        let mut delivered_reads = Vec::new();
        let mut batch_subcall_exposures = Vec::new();
        let mut batch_pending_nested = Vec::new();
        let mut success_count = 0;
        let mut error_count = 0;
        let mut failed_tools = Vec::new();

        for (i, tool_name, result, metrics) in results {
            output.push_str(&metrics.section_prefix());
            output.push_str(&format!("--- [{}] {} ---\n", i + 1, tool_name));
            match result {
                Ok(out) => {
                    success_count += 1;
                    // Defer exposure recording and nested-instruction delivery
                    // confirmation until after the outer batch passes
                    // `guard_context_overflow_for_session` and history capping
                    // so a withheld batch never marks unread ranges or unseen
                    // nested instructions as delivered.
                    if let Some((_, _, params)) = subcalls.get(i)
                        && let Some(meta_entry) =
                            super::exposure_store::build_batch_subcall_exposure_meta(
                                &tool_name,
                                params,
                                &out.output,
                            )
                    {
                        batch_subcall_exposures.push(meta_entry);
                    }
                    if tool_name == "read"
                        && let Some(nested) = out
                            .metadata
                            .as_ref()
                            .and_then(|m| m.get("pending_nested_instructions"))
                            .and_then(Value::as_array)
                    {
                        let subcall_whole_read = out
                            .metadata
                            .as_ref()
                            .and_then(|m| m.get("read_range"))
                            .and_then(|r| r.get("has_more"))
                            .and_then(Value::as_bool)
                            == Some(false)
                            && super::read::delivered_read_range_from_output(&out.output).is_some();
                        for entry in nested {
                            let mut cloned = entry.clone();
                            if cloned
                                .get("self_read")
                                .and_then(Value::as_bool)
                                .unwrap_or(false)
                                && let Some(obj) = cloned.as_object_mut()
                            {
                                obj.insert(
                                    "self_read_complete".to_string(),
                                    Value::Bool(subcall_whole_read),
                                );
                            }
                            batch_pending_nested.push(cloned);
                        }
                    }
                    // Preserve attachments in subcall order, just like the text.
                    // The agent emits them against the visible parent batch call
                    // and persists them with its aggregate tool result.
                    images.extend(out.images);
                    if let Some(read_range) = out
                        .metadata
                        .as_ref()
                        .and_then(|meta| meta.get("read_range"))
                    {
                        let file_path = subcalls
                            .get(i)
                            .and_then(|(_, _, params)| params.get("file_path"))
                            .and_then(Value::as_str);
                        delivered_reads.push(json!({
                            "index": i + 1,
                            "file_path": file_path,
                            "read_range": read_range,
                        }));
                    }
                    output.push_str(&out.output);
                }
                Err(e) => {
                    error_count += 1;
                    failed_tools.push(tool_name.clone());
                    output.push_str(&format!("Error: {}", e));
                }
            }
            output.push_str("\n\n");
        }

        if error_count > 0 {
            crate::logging::warn(&format!(
                "[tool:batch] {} of {} subcalls failed for {} in session {}: {}",
                error_count,
                num_tools,
                ctx.tool_call_id,
                ctx.session_id,
                failed_tools.join(", ")
            ));
        }

        output.push_str(&format!(
            "Completed: {} succeeded, {} failed",
            success_count, error_count
        ));

        let mut result = ToolOutput::new(output);
        result.images = images;
        let mut meta_obj = serde_json::Map::new();
        if !delivered_reads.is_empty() {
            meta_obj.insert("delivered_reads".to_string(), Value::Array(delivered_reads));
        }
        if !batch_subcall_exposures.is_empty() {
            meta_obj.insert(
                "batch_subcall_exposures".to_string(),
                Value::Array(batch_subcall_exposures),
            );
        }
        if !batch_pending_nested.is_empty() {
            meta_obj.insert(
                "pending_nested_instructions".to_string(),
                Value::Array(batch_pending_nested),
            );
        }
        if !meta_obj.is_empty() {
            result = result.with_metadata(Value::Object(meta_obj));
        }
        Ok(result)
    }
}

#[cfg(test)]
#[path = "batch_tests.rs"]
mod batch_tests;
