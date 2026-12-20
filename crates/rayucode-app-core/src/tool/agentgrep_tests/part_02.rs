use super::*;

#[test]
fn read_exposure_tracks_only_delivered_numbered_lines() {
    let temp = tempfile::tempdir().expect("tempdir");
    let file = temp.path().join("sample.rs");
    std::fs::write(&file, "fn main() {}\n").unwrap();
    let ctx = test_ctx(temp.path());

    // 1. Delivered output lines take precedence over requested input range (e.g. truncated read).
    let truncated_content = "    1\tline one\n    2\tline two\n    3\tline three\n\n... more lines available (use start_line=4 to continue)\n";
    let input = json!({"file_path": "sample.rs"});
    let mut harness_ctx = AgentGrepHarnessContext {
        version: 1,
        ..Default::default()
    };
    let mut focus = HashSet::new();
    let mut mtime_cache = HashMap::new();
    let exposure = ExposureDescriptor {
        timestamp: None,
        message_index: 0,
        total_messages: 1,
        compaction_cutoff: None,
    };
    super::context::collect_read_exposure(
        &input,
        truncated_content,
        temp.path(),
        &ctx,
        &mut harness_ctx,
        &mut focus,
        exposure,
        &mut mtime_cache,
    );
    assert_eq!(harness_ctx.known_regions.len(), 1);
    assert_eq!(harness_ctx.known_regions[0].start_line, 1);
    assert_eq!(harness_ctx.known_regions[0].end_line, 3);
    assert!(focus.contains("sample.rs"));

    // 2. Non-delivered outputs (empty, empty range, withheld, binary, error text) must NOT
    // fall back to marking 500 unread lines as seen.
    let non_delivered_outputs = [
        "",
        "(empty file)",
        "(empty range: file has 10 lines)",
        "Binary file detected: sample.rs\nUse appropriate tools to handle binary files.",
        "⚠️ OUTPUT WITHHELD: this result is ~80.0k tokens",
        "⚠️ CONTEXT LIMIT REACHED: cannot return this tool output",
        "File not found: sample.rs",
    ];
    for content in non_delivered_outputs {
        let mut no_exposure_ctx = AgentGrepHarnessContext {
            version: 1,
            ..Default::default()
        };
        let mut no_focus = HashSet::new();
        super::context::collect_read_exposure(
            &input,
            content,
            temp.path(),
            &ctx,
            &mut no_exposure_ctx,
            &mut no_focus,
            exposure,
            &mut mtime_cache,
        );
        assert!(
            no_exposure_ctx.known_regions.is_empty(),
            "unexpected known_regions for non-delivered read output {content:?}: {:?}",
            no_exposure_ctx.known_regions
        );
        assert!(
            no_exposure_ctx.known_files.is_empty(),
            "unexpected known_files for non-delivered read output {content:?}"
        );
        assert!(
            no_focus.is_empty(),
            "unexpected focus for non-delivered read output {content:?}"
        );
    }
}

#[test]
fn harness_context_skips_failed_withheld_and_empty_reads_in_session() {
    let temp = tempfile::tempdir().expect("tempdir");
    for name in [
        "failed.rs",
        "withheld.rs",
        "empty_range.rs",
        "ok.rs",
        "outlined.rs",
    ] {
        std::fs::write(temp.path().join(name), "fn main() {}\n").unwrap();
    }
    let ctx = test_ctx(temp.path());
    let mut session = Session::create(None, None);

    // 1. Failed read (is_error = Some(true)), even if content superficially resembles numbered lines.
    session.add_message(
        crate::message::Role::Assistant,
        vec![ContentBlock::ToolUse {
            id: "t-err".into(),
            name: "read".into(),
            input: json!({"file_path": "failed.rs"}),
            thought_signature: None,
        }],
    );
    session.add_message(
        crate::message::Role::User,
        vec![ContentBlock::ToolResult {
            tool_use_id: "t-err".into(),
            content: "    1\tnot actually delivered".into(),
            is_error: Some(true),
        }],
    );

    // 2. Context-guard withheld read (is_error = None).
    session.add_message(
        crate::message::Role::Assistant,
        vec![ContentBlock::ToolUse {
            id: "t-withheld".into(),
            name: "read".into(),
            input: json!({"file_path": "withheld.rs"}),
            thought_signature: None,
        }],
    );
    session.add_message(
        crate::message::Role::User,
        vec![ContentBlock::ToolResult {
            tool_use_id: "t-withheld".into(),
            content: "⚠️ OUTPUT WITHHELD: this result is ~60.0k tokens".into(),
            is_error: None,
        }],
    );

    // 3. Context-guard withheld outline (is_error = None) must not mark structure seen.
    session.add_message(
        crate::message::Role::Assistant,
        vec![ContentBlock::ToolUse {
            id: "t-outline".into(),
            name: "agentgrep".into(),
            input: json!({"mode": "outline", "file": "outlined.rs"}),
            thought_signature: None,
        }],
    );
    session.add_message(
        crate::message::Role::User,
        vec![ContentBlock::ToolResult {
            tool_use_id: "t-outline".into(),
            content: "⚠️ CONTEXT LIMIT REACHED: cannot return this tool output".into(),
            is_error: None,
        }],
    );

    // 4. Empty-range read (is_error = None).
    session.add_message(
        crate::message::Role::Assistant,
        vec![ContentBlock::ToolUse {
            id: "t-empty".into(),
            name: "read".into(),
            input: json!({"file_path": "empty_range.rs", "start_line": 99}),
            thought_signature: None,
        }],
    );
    session.add_message(
        crate::message::Role::User,
        vec![ContentBlock::ToolResult {
            tool_use_id: "t-empty".into(),
            content: "(empty range: file has 1 lines)".into(),
            is_error: None,
        }],
    );

    // 5. Real successful read delivering lines 1..=2.
    session.add_message(
        crate::message::Role::Assistant,
        vec![ContentBlock::ToolUse {
            id: "t-ok".into(),
            name: "read".into(),
            input: json!({"file_path": "ok.rs"}),
            thought_signature: None,
        }],
    );
    session.add_message(
        crate::message::Role::User,
        vec![ContentBlock::ToolResult {
            tool_use_id: "t-ok".into(),
            content: "    1\tfn main() {}\n    2\t// end\n".into(),
            is_error: None,
        }],
    );

    let params = grep_input("main", None);
    let harness_ctx = super::context::build_harness_context_from_session(&session, &params, &ctx)
        .expect("successful read should produce harness context");

    assert_eq!(harness_ctx.focus_files, vec!["ok.rs".to_string()]);
    assert_eq!(harness_ctx.known_regions.len(), 1);
    assert_eq!(harness_ctx.known_regions[0].path, "ok.rs");
    assert_eq!(harness_ctx.known_regions[0].start_line, 1);
    assert_eq!(harness_ctx.known_regions[0].end_line, 2);
    assert_eq!(harness_ctx.known_files.len(), 1);
    assert_eq!(harness_ctx.known_files[0].path, "ok.rs");
}
