use super::*;
use serde_json::json;
use std::sync::Arc;

struct EchoTool;

#[async_trait::async_trait]
impl Tool for EchoTool {
    fn name(&self) -> &str {
        "echo"
    }

    fn description(&self) -> &str {
        "Echo test input"
    }

    fn parameters_schema(&self) -> Value {
        json!({"type": "object"})
    }

    async fn execute(&self, input: Value, _ctx: ToolContext) -> Result<ToolOutput> {
        Ok(ToolOutput::new(input["text"].as_str().unwrap_or_default()))
    }
}

fn test_context() -> ToolContext {
    ToolContext {
        session_id: "batch-registry-lifetime".to_string(),
        message_id: "message".to_string(),
        tool_call_id: "batch-call".to_string(),
        working_dir: None,
        stdin_request_tx: None,
        graceful_shutdown_signal: None,
        execution_mode: super::super::ToolExecutionMode::Direct,
    }
}

async fn registry_with_batch_and_echo() -> Registry {
    let registry = Registry::empty();
    let mut tools = registry.tools.write().await;
    tools.insert("echo".to_string(), Arc::new(EchoTool));
    tools.insert(
        "batch".to_string(),
        Arc::new(BatchTool::new(registry.downgrade())),
    );
    drop(tools);
    registry
}

#[tokio::test]
async fn registry_tool_map_drops_after_external_owners_are_dropped() {
    let registry = Registry::empty();
    let tools = Arc::downgrade(&registry.tools);

    registry.tools.write().await.insert(
        "batch".to_string(),
        Arc::new(BatchTool::new(registry.downgrade())) as Arc<dyn Tool>,
    );

    drop(registry);

    assert!(
        tools.upgrade().is_none(),
        "BatchTool must not strongly retain the registry tool map that owns it"
    );
}

#[tokio::test]
async fn batch_executes_through_surviving_registry_clone() {
    let registry = registry_with_batch_and_echo().await;
    let surviving_clone = registry.clone();
    drop(registry);

    let output = surviving_clone
        .execute(
            "batch",
            json!({
                "tool_calls": [{
                    "tool": "echo",
                    "intent": "Verify the surviving registry clone",
                    "parameters": {"text": "still alive"}
                }]
            }),
            test_context(),
        )
        .await
        .expect("batch should use the surviving registry clone's tool map");

    assert!(output.output.contains("still alive"));
    assert!(output.output.contains("Completed: 1 succeeded, 0 failed"));
}

#[tokio::test]
async fn batch_fails_cleanly_after_registry_tool_map_is_dropped() {
    let registry = registry_with_batch_and_echo().await;
    let batch = registry
        .tools
        .read()
        .await
        .get("batch")
        .cloned()
        .expect("batch tool should be registered");
    drop(registry);

    let error = batch
        .execute(
            json!({
                "tool_calls": [{
                    "tool": "echo",
                    "intent": "Verify clean teardown",
                    "parameters": {"text": "unreachable"}
                }]
            }),
            test_context(),
        )
        .await
        .expect_err("batch should reject execution after its registry is gone");

    assert_eq!(
        error.to_string(),
        "Batch tool registry is no longer available"
    );
}

#[test]
fn description_is_compact_and_explains_flat_parallel_calls() {
    assert!(BATCH_DESCRIPTION.contains("Run independent tool calls in parallel"));
    assert!(BATCH_DESCRIPTION.contains("sibling fields"));
    assert!(BATCH_DESCRIPTION.contains("tool, intent"));
    assert!(BATCH_DESCRIPTION.contains("Do not batch dependent calls or nest batch"));
    assert!(BATCH_DESCRIPTION.len() <= 200);
}

#[test]
fn test_normalize_flat_params() {
    let input = json!({
        "tool_calls": [
            {"tool": "read", "file_path": "file1.txt"},
            {"tool": "read", "file_path": "file2.txt"}
        ]
    });

    let normalized = normalize_batch_input(input);
    let parsed: BatchInput = serde_json::from_value(normalized).unwrap();
    assert_eq!(parsed.tool_calls.len(), 2);
    assert_eq!(parsed.tool_calls[0].tool, "read");
    let params = parsed.tool_calls[0].parameters.as_ref().unwrap();
    assert_eq!(params["file_path"], "file1.txt");
}

#[test]
fn test_normalize_already_nested() {
    let input = json!({
        "tool_calls": [
            {"tool": "read", "parameters": {"file_path": "file1.txt"}}
        ]
    });

    let normalized = normalize_batch_input(input);
    let parsed: BatchInput = serde_json::from_value(normalized).unwrap();
    assert_eq!(parsed.tool_calls.len(), 1);
    let params = parsed.tool_calls[0].parameters.as_ref().unwrap();
    assert_eq!(params["file_path"], "file1.txt");
}

#[test]
fn test_normalize_forwards_top_level_intent_into_nested_parameters() {
    let input = json!({
        "tool_calls": [{
            "tool": "read",
            "intent": "Inspect the batch renderer",
            "parameters": {"file_path": "src/tui/ui_messages.rs"}
        }]
    });

    let normalized = normalize_batch_input(input);
    let parsed: BatchInput = serde_json::from_value(normalized).unwrap();
    let params = parsed.tool_calls[0].parameters.as_ref().unwrap();

    assert_eq!(params["intent"], "Inspect the batch renderer");
    assert_eq!(params["file_path"], "src/tui/ui_messages.rs");
}

#[test]
fn test_normalize_name_key_to_tool() {
    let input = json!({
        "tool_calls": [
            {"name": "read", "parameters": {"file_path": "file1.txt"}},
            {"name": "grep", "pattern": "foo", "path": "src/"}
        ]
    });

    let normalized = normalize_batch_input(input);
    let parsed: BatchInput = serde_json::from_value(normalized).unwrap();
    assert_eq!(parsed.tool_calls.len(), 2);
    assert_eq!(parsed.tool_calls[0].tool, "read");
    let params0 = parsed.tool_calls[0].parameters.as_ref().unwrap();
    assert_eq!(params0["file_path"], "file1.txt");
    assert_eq!(parsed.tool_calls[1].tool, "grep");
    let params1 = parsed.tool_calls[1].parameters.as_ref().unwrap();
    assert_eq!(params1["pattern"], "foo");
}

#[test]
fn test_normalize_mixed_tool_and_name_keys() {
    let input = json!({
        "tool_calls": [
            {"tool": "read", "parameters": {"file_path": "a.rs"}},
            {"name": "read", "parameters": {"file_path": "b.rs"}},
            {"tool": "grep", "pattern": "test"}
        ]
    });

    let normalized = normalize_batch_input(input);
    let parsed: BatchInput = serde_json::from_value(normalized).unwrap();
    assert_eq!(parsed.tool_calls.len(), 3);
    assert_eq!(parsed.tool_calls[0].tool, "read");
    assert_eq!(parsed.tool_calls[1].tool, "read");
    assert_eq!(parsed.tool_calls[2].tool, "grep");
}

#[test]
fn test_normalize_arguments_aliases_to_parameters() {
    let input = json!({
        "tool_calls": [
            {"tool": "read", "arguments": {"file_path": "a.rs"}},
            {"tool": "read", "args": {"file_path": "b.rs"}},
            {"tool": "read", "input": {"file_path": "c.rs"}}
        ]
    });

    let normalized = normalize_batch_input(input);
    let parsed: BatchInput = serde_json::from_value(normalized).unwrap();

    assert_eq!(parsed.tool_calls.len(), 3);
    assert_eq!(
        parsed.tool_calls[0].parameters.as_ref().unwrap()["file_path"],
        "a.rs"
    );
    assert_eq!(
        parsed.tool_calls[1].parameters.as_ref().unwrap()["file_path"],
        "b.rs"
    );
    assert_eq!(
        parsed.tool_calls[2].parameters.as_ref().unwrap()["file_path"],
        "c.rs"
    );
}

#[test]
fn test_schema_only_requires_tool() {
    let registry = Registry {
        mcp_policy: Arc::default(),
        tools: std::sync::Arc::new(tokio::sync::RwLock::new(std::collections::HashMap::new())),
        skills: std::sync::Arc::new(tokio::sync::RwLock::new(
            crate::skill::SkillRegistry::default(),
        )),
        compaction: std::sync::Arc::new(tokio::sync::RwLock::new(
            crate::compaction::CompactionManager::new(),
        )),
    };
    let schema = BatchTool::new(registry.downgrade()).parameters_schema();

    assert_eq!(
        schema["properties"]["tool_calls"]["items"]["required"],
        // Nested batch entries require `intent` alongside `tool` so every
        // fanned-out call carries a display label, matching the central
        // intent requirement in `ensure_intent_in_schema` (8505080a6).
        json!(["tool", "intent"])
    );
    assert_eq!(
        schema["properties"]["tool_calls"]["items"]["additionalProperties"],
        json!(true)
    );
    assert_eq!(
        schema["properties"]["tool_calls"]["items"]["properties"]["tool"]["description"],
        json!("Tool name.")
    );
    assert!(schema["properties"]["tool_calls"]["items"]["properties"]["intent"].is_object());
    assert!(schema["properties"]["tool_calls"]["items"]["properties"]["parameters"].is_null());
}

#[test]
fn test_schema_keeps_flat_generic_subcall_shape() {
    let schema = generic_batch_schema();

    assert!(schema["properties"]["tool_calls"]["description"].is_null());
    assert!(schema["properties"]["tool_calls"]["items"]["description"].is_null());
    assert_eq!(
        schema["properties"]["tool_calls"]["items"]["properties"]
            .as_object()
            .map(|props| props.len()),
        Some(2)
    );
    assert!(schema["properties"]["tool_calls"]["items"]["oneOf"].is_null());
}

#[test]
fn subcall_level_accept_large_output_is_forwarded_into_parameters() {
    // Models place the flag beside `tool` rather than inside `parameters`, the
    // same mistake they already make with `intent`. The guard runs per sub-call
    // on that sub-call's parameters, so a flag left at the wrong level is
    // silently dropped and the sub-call withheld again.
    let input = serde_json::json!({
        "tool_calls": [{
            "tool": "agentgrep",
            "accept_large_output": true,
            "parameters": { "query": "x" },
        }]
    });
    let out = super::normalize_batch_input(input);
    assert_eq!(
        out["tool_calls"][0]["parameters"][rayucode_tool_core::ACCEPT_LARGE_OUTPUT_KEY],
        serde_json::json!(true),
        "flag beside `tool` must reach the sub-call parameters"
    );
}

#[test]
fn subcall_level_accept_large_output_does_not_override_an_explicit_value() {
    // An explicit `false` inside parameters is a deliberate choice for that one
    // sub-call and must win over a blanket flag beside `tool`.
    let input = serde_json::json!({
        "tool_calls": [{
            "tool": "agentgrep",
            "accept_large_output": true,
            "parameters": { "query": "x", "accept_large_output": false },
        }]
    });
    let out = super::normalize_batch_input(input);
    assert_eq!(
        out["tool_calls"][0]["parameters"][rayucode_tool_core::ACCEPT_LARGE_OUTPUT_KEY],
        serde_json::json!(false),
        "explicit per-subcall value must win"
    );
}

struct ImageTool;

#[async_trait::async_trait]
impl Tool for ImageTool {
    fn name(&self) -> &str {
        "test_image"
    }
    fn description(&self) -> &str {
        "Image fixture"
    }
    fn parameters_schema(&self) -> Value {
        json!({"type": "object"})
    }
    async fn execute(&self, input: Value, _ctx: ToolContext) -> Result<ToolOutput> {
        if input["fail"] == true {
            anyhow::bail!("fixture failure");
        }
        if input["slow"] == true {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        let data = input["data"].as_str().unwrap();
        Ok(ToolOutput::new("image").with_labeled_image("image/png", data, format!("{data}.png")))
    }
}

#[tokio::test]
async fn batch_preserves_images_in_input_order_across_failures() {
    let registry = registry_with_batch_and_echo().await;
    registry
        .tools
        .write()
        .await
        .insert("test_image".into(), Arc::new(ImageTool));
    let output = registry
        .execute(
            "batch",
            json!({"tool_calls": [
                {"tool": "test_image", "parameters": {"data": "first", "slow": true}},
                {"tool": "test_image", "parameters": {"fail": true}},
                {"tool": "test_image", "parameters": {"data": "last"}}
            ]}),
            test_context(),
        )
        .await
        .unwrap();
    assert_eq!(
        output
            .images
            .iter()
            .map(|i| i.data.as_str())
            .collect::<Vec<_>>(),
        ["first", "last"]
    );
    assert_eq!(output.images[0].label.as_deref(), Some("first.png"));
    assert_eq!(output.images[1].media_type, "image/png");
    assert!(output.output.contains("Completed: 2 succeeded, 1 failed"));
}

#[test]
fn allocate_output_budgets_redistributes_unused_space_fairly() {
    // 3 tiny results + 1 large result fit cleanly under total budget without truncating the large one.
    let small_plus_large = allocate_output_budgets(&[200, 300, 400, 22_000], 50_000);
    assert_eq!(small_plus_large, vec![200, 300, 400, 22_000]);

    // When over total budget, small results keep their full size and surplus flows evenly to large ones.
    let over = allocate_output_budgets(&[100, 200, 50_000, 50_000], 50_000);
    assert_eq!(over, vec![100, 200, 24_850, 24_850]);
    assert_eq!(over.iter().sum::<usize>(), 50_000);
}

#[tokio::test]
async fn batch_reallocates_unused_budget_and_truncates_reads_at_line_boundaries() {
    let temp = tempfile::tempdir().expect("tempdir");
    // Create a ~22 KiB file (500 lines x ~45 bytes): under old equal-split 50k/4 = 12.5k,
    // a 4-tool batch always truncated it mid-line.
    let content: String = (1..=500)
        .map(|i| format!("let entry_{i:03} = \"value_padding_{i:03}\";\n"))
        .collect();
    std::fs::write(temp.path().join("medium.rs"), &content).expect("write medium");

    let registry = Registry::empty();
    {
        let mut tools = registry.tools.write().await;
        tools.insert("echo".to_string(), Arc::new(EchoTool));
        tools.insert(
            "read".to_string(),
            Arc::new(super::super::read::ReadTool::new()),
        );
        tools.insert(
            "batch".to_string(),
            Arc::new(BatchTool::new(registry.downgrade())),
        );
    }

    let mut ctx = test_context();
    ctx.working_dir = Some(temp.path().to_path_buf());

    // 3 small echo calls + 1 22 KiB read call: water-filling must keep all 500 lines intact.
    let mixed = registry
        .execute(
            "batch",
            json!({
                "tool_calls": [
                    {"tool": "echo", "intent": "Small 1", "parameters": {"text": "ok1"}},
                    {"tool": "echo", "intent": "Small 2", "parameters": {"text": "ok2"}},
                    {"tool": "echo", "intent": "Small 3", "parameters": {"text": "ok3"}},
                    {"tool": "read", "intent": "Read medium", "parameters": {"file_path": "medium.rs", "limit": 500}}
                ]
            }),
            ctx.clone(),
        )
        .await
        .expect("mixed batch should succeed");
    assert!(mixed.output.contains("  500\tlet entry_500"));
    assert!(
        !mixed
            .output
            .contains("truncated to fit parallel output budget"),
        "unused space from small siblings should prevent truncating medium.rs"
    );

    // Now exceed PARALLEL_OUTPUT_TOTAL_BUDGET_BYTES with 5 large explicit reads (~25 KiB each = ~125 KiB)
    // and verify clean line-boundary truncation + preserved continuation hint + delivered_reads metadata.
    let big_content: String = (1..=600)
        .map(|i| format!("let item_{i:03} = \"long_payload_for_budget_check_{i:03}\";\n"))
        .collect();
    for idx in 1..=5 {
        std::fs::write(temp.path().join(format!("big_{idx}.rs")), &big_content).unwrap();
    }
    let big_batch = registry
        .execute(
            "batch",
            json!({
                "tool_calls": (1..=5).map(|idx| json!({
                    "tool": "read",
                    "intent": format!("Read big_{idx}"),
                    "parameters": {"file_path": format!("big_{idx}.rs"), "start_line": 1, "limit": 600}
                })).collect::<Vec<_>>()
            }),
            ctx,
        )
        .await
        .expect("big batch should succeed");

    assert!(
        big_batch
            .output
            .contains("truncated to fit parallel output budget")
    );
    let delivered = big_batch
        .metadata
        .as_ref()
        .and_then(|meta| meta.get("delivered_reads"))
        .and_then(Value::as_array)
        .expect("delivered_reads metadata must record actual ranges");
    assert_eq!(delivered.len(), 5);
    for entry in delivered {
        let end_line = entry["read_range"]["end_line"].as_u64().unwrap() as usize;
        assert!(end_line > 10 && end_line < 600, "end_line={end_line}");
        assert_eq!(entry["read_range"]["truncated_by_budget"], true);
        let expected_hint = format!("use start_line={} to continue", end_line + 1);
        assert!(
            big_batch.output.contains(&expected_hint),
            "missing continuation hint {expected_hint}"
        );
    }
}

#[test]
fn apply_parallel_wave_budget_respects_accept_large_output_and_truncates_at_lines() {
    let make_read_output = |lines: usize| {
        let text: String = (1..=lines)
            .map(|i| format!("{:>5}\tlet row_{i:03} = \"payload_{i:03}\";\n", i))
            .collect();
        ToolOutput::new(text).with_metadata(json!({
            "read_range": {
                "start_line": 1,
                "end_line": lines,
                "has_more": false,
                "truncated_by_budget": false,
                "style": "start_line",
            }
        }))
    };

    let wave_calls = vec![
        ToolCall {
            id: "c1".into(),
            name: "read".into(),
            input: json!({"file_path": "a.rs"}),
            intent: None,
            thought_signature: None,
        },
        ToolCall {
            id: "c2".into(),
            name: "read".into(),
            input: json!({"file_path": "b.rs"}),
            intent: None,
            thought_signature: None,
        },
        ToolCall {
            id: "c3".into(),
            name: "read".into(),
            input: json!({"file_path": "c.rs", "accept_large_output": true}),
            intent: None,
            thought_signature: None,
        },
    ];
    let mut wave_results = vec![
        (
            Ok(make_read_output(400)),
            std::time::Duration::from_millis(5),
            false,
        ),
        (
            Ok(make_read_output(400)),
            std::time::Duration::from_millis(5),
            false,
        ),
        (
            Ok(make_read_output(400)),
            std::time::Duration::from_millis(5),
            false,
        ),
    ];

    apply_parallel_wave_budget(&wave_calls, &mut wave_results, 6_000);

    // c1 and c2 are truncated cleanly at line boundaries with updated metadata.
    for idx in [0usize, 1usize] {
        let out = wave_results[idx].0.as_ref().unwrap();
        let (_, end_line) = super::super::read::delivered_read_range_from_output(&out.output)
            .expect("delivered lines");
        assert!(end_line < 400);
        assert!(
            out.output
                .contains(&format!("use start_line={} to continue", end_line + 1))
        );
        assert_eq!(
            out.metadata.as_ref().unwrap()["read_range"]["end_line"],
            end_line
        );
    }
    // c3 opted into accept_large_output: true and stays intact.
    let opted_in = wave_results[2].0.as_ref().unwrap();
    assert_eq!(
        super::super::read::delivered_read_range_from_output(&opted_in.output),
        Some((1, 400))
    );
}

#[test]
fn truncate_output_to_budget_avoids_false_continuations_on_midline_eof_or_pdf() {
    // 1. Mid-line cut on a huge single line must NOT falsely claim start_line=2.
    let huge_line = format!("    1\t{}\n", "a".repeat(1500));
    let mut midline = ToolOutput::new(huge_line).with_metadata(json!({
        "read_range": {
            "start_line": 1,
            "end_line": 1,
            "has_more": true,
            "truncated_by_budget": false,
            "style": "start_line",
        }
    }));
    assert!(truncate_output_to_budget("read", &mut midline, 600));
    assert!(
        !midline.output.contains("use start_line=2 to continue"),
        "mid-line truncation of line 1 must not skip to line 2: {}",
        midline.output
    );
    assert!(
        midline
            .output
            .contains("truncated to fit parallel output budget")
    );
    assert!(
        midline
            .metadata
            .as_ref()
            .unwrap()
            .get("read_range")
            .is_none()
    );
    assert!(super::super::read::delivered_read_range_from_output(&midline.output).is_none());
    assert!(midline.output.contains("start_line=1"));

    // 2. Complete file (has_more=false) whose appended hook feedback caused truncation
    // must NOT falsely tell the model to read past EOF.
    let eof_with_feedback = format!(
        "    1\tone\n    2\ttwo\n    3\tthree\n\n[post_tool_feedback]\n{}\n",
        "w".repeat(1200)
    );
    let mut eof_out = ToolOutput::new(eof_with_feedback).with_metadata(json!({
        "read_range": {
            "start_line": 1,
            "end_line": 3,
            "has_more": false,
            "truncated_by_budget": false,
            "style": "start_line",
        }
    }));
    assert!(truncate_output_to_budget("read", &mut eof_out, 500));
    assert!(
        !eof_out.output.contains("use start_line=4 to continue"),
        "must not suggest reading past EOF when only hook feedback was truncated: {}",
        eof_out.output
    );

    // 3. Non-numbered `read` output (e.g. PDF with TSV table) must use generic truncation.
    let pdf_out_text = format!(
        "PDF: doc.pdf\n--- Page 1 ---\n1\trow\n{}\n",
        "p".repeat(1000)
    );
    let mut pdf_out = ToolOutput::new(pdf_out_text);
    assert!(truncate_output_to_budget("read", &mut pdf_out, 500));
    assert!(!pdf_out.output.contains("use start_line="));
    assert!(pdf_out.metadata.is_none());
}

#[tokio::test]
async fn batch_parent_accept_large_output_skips_aggregate_truncation() {
    let temp = tempfile::tempdir().expect("tempdir");
    let big_content: String = (1..=600)
        .map(|i| format!("let item_{i:03} = \"long_payload_for_budget_check_{i:03}\";\n"))
        .collect();
    for idx in 1..=4 {
        std::fs::write(temp.path().join(format!("big_{idx}.rs")), &big_content).unwrap();
    }

    let registry = Registry::empty();
    {
        let mut tools = registry.tools.write().await;
        tools.insert(
            "read".to_string(),
            Arc::new(super::super::read::ReadTool::new()),
        );
        tools.insert(
            "batch".to_string(),
            Arc::new(BatchTool::new(registry.downgrade())),
        );
    }

    let mut ctx = test_context();
    ctx.working_dir = Some(temp.path().to_path_buf());

    let out = registry
        .execute(
            "batch",
            json!({
                "accept_large_output": true,
                "tool_calls": (1..=4).map(|idx| json!({
                    "tool": "read",
                    "intent": format!("Read big_{idx}"),
                    "parameters": {"file_path": format!("big_{idx}.rs"), "start_line": 1, "limit": 600}
                })).collect::<Vec<_>>()
            }),
            ctx,
        )
        .await
        .expect("batch with top-level accept_large_output should succeed");

    assert!(
        !out.output
            .contains("truncated to fit parallel output budget"),
        "top-level accept_large_output: true should bypass batch truncation"
    );
    assert!(out.output.contains("  600\tlet item_600"));
}
