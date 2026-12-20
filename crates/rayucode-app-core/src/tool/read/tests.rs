use super::*;
use crate::tool::{ToolContext, ToolExecutionMode};
use serde_json::json;

fn make_ctx(working_dir: std::path::PathBuf) -> ToolContext {
    ToolContext {
        session_id: "test-session".to_string(),
        message_id: "test-message".to_string(),
        tool_call_id: "test-call".to_string(),
        working_dir: Some(working_dir),
        stdin_request_tx: None,
        graceful_shutdown_signal: None,
        execution_mode: ToolExecutionMode::Direct,
    }
}

#[test]
fn normalize_read_range_supports_start_and_end_lines() {
    let params: ReadInput = serde_json::from_value(json!({
        "file_path": "src/lib.rs",
        "start_line": 10,
        "end_line": 20
    }))
    .expect("deserialize params");

    let range = normalize_read_range(&params).expect("normalize range");
    assert_eq!(
        range,
        NormalizedReadRange {
            offset: 9,
            limit: 11,
            style: ReadRangeStyle::StartEnd,
        }
    );
}

#[test]
fn normalize_read_range_supports_start_line_and_limit() {
    let params: ReadInput = serde_json::from_value(json!({
        "file_path": "src/lib.rs",
        "start_line": 10,
        "limit": 20
    }))
    .expect("deserialize params");

    let range = normalize_read_range(&params).expect("start_line + limit should work");
    assert_eq!(
        range,
        NormalizedReadRange {
            offset: 9,
            limit: 20,
            style: ReadRangeStyle::StartEnd,
        }
    );
}

#[test]
fn normalize_read_range_prefers_end_line_over_limit() {
    let params: ReadInput = serde_json::from_value(json!({
        "file_path": "src/lib.rs",
        "start_line": 10,
        "end_line": 20,
        "limit": 999
    }))
    .expect("deserialize params");

    let range = normalize_read_range(&params).expect("end_line should take precedence");
    assert_eq!(
        range,
        NormalizedReadRange {
            offset: 9,
            limit: 11,
            style: ReadRangeStyle::StartEnd,
        }
    );
}

#[test]
fn normalize_read_range_rejects_start_line_and_offset() {
    let params: ReadInput = serde_json::from_value(json!({
        "file_path": "src/lib.rs",
        "start_line": 10,
        "offset": 20
    }))
    .expect("deserialize params");

    let err = normalize_read_range(&params).expect_err("mixed range styles should fail");
    assert!(
        err.to_string().contains("Use either start_line/end_line")
            || err.to_string().contains("not both"),
        "unexpected error: {err}"
    );
}

#[test]
fn normalize_read_range_accepts_matching_start_line_and_offset() {
    let params: ReadInput = serde_json::from_value(json!({
        "file_path": "src/lib.rs",
        "start_line": 10,
        "offset": 9,
        "limit": 20
    }))
    .expect("deserialize params");

    let range = normalize_read_range(&params).expect("matching range styles should work");
    assert_eq!(
        range,
        NormalizedReadRange {
            offset: 9,
            limit: 20,
            style: ReadRangeStyle::StartEnd,
        }
    );
}

#[test]
fn normalize_read_range_accepts_end_line_with_zero_offset() {
    let params: ReadInput = serde_json::from_value(json!({
        "file_path": "src/lib.rs",
        "end_line": 20,
        "offset": 0
    }))
    .expect("deserialize params");

    let range = normalize_read_range(&params).expect("redundant zero offset should work");
    assert_eq!(
        range,
        NormalizedReadRange {
            offset: 0,
            limit: 20,
            style: ReadRangeStyle::StartEnd,
        }
    );
}

#[test]
fn normalize_read_range_rejects_invalid_end_before_start() {
    let params: ReadInput = serde_json::from_value(json!({
        "file_path": "src/lib.rs",
        "start_line": 20,
        "end_line": 10
    }))
    .expect("deserialize params");

    let err = normalize_read_range(&params).expect_err("invalid range should fail");
    assert!(
        err.to_string()
            .contains("greater than or equal to start_line"),
        "unexpected error: {err}"
    );
}

#[test]
fn read_tool_schema_avoids_openai_incompatible_combinators() {
    let schema = ReadTool::new().parameters_schema();

    assert_eq!(schema.get("type"), Some(&json!("object")));
    assert!(schema.get("allOf").is_none());
    assert!(schema.get("not").is_none());
}

#[test]
fn read_tool_schema_advertises_only_canonical_public_fields() {
    let schema = ReadTool::new().parameters_schema();
    let properties = schema["properties"]
        .as_object()
        .expect("read schema properties should be an object");

    assert!(properties.contains_key("file_path"));
    assert!(properties.contains_key("start_line"));
    assert!(properties.contains_key("limit"));
    assert!(!properties.contains_key("end_line"));
    assert!(!properties.contains_key("offset"));
}

#[test]
fn read_tool_description_advertises_supported_file_types() {
    let tool = ReadTool::new();
    let description = tool.description().to_lowercase();
    assert!(description.contains("text"), "description={description}");
    assert!(description.contains("image"), "description={description}");
    assert!(description.contains("pdf"), "description={description}");

    let schema = tool.parameters_schema();
    let file_path_description = schema["properties"]["file_path"]["description"]
        .as_str()
        .expect("file_path should have a description");
    assert_eq!(file_path_description, "Path to a file.");
}

#[tokio::test]
async fn read_tool_supports_start_line_and_end_line() {
    let temp = tempfile::tempdir().expect("tempdir");
    let path = temp.path().join("sample.txt");
    std::fs::write(&path, "one\ntwo\nthree\nfour\nfive\n").expect("write sample file");

    let tool = ReadTool::new();
    let output = tool
        .execute(
            json!({
                "file_path": "sample.txt",
                "start_line": 2,
                "end_line": 4
            }),
            make_ctx(temp.path().to_path_buf()),
        )
        .await
        .expect("read execution should succeed");

    assert!(
        output.output.contains("2\ttwo"),
        "output={:?}",
        output.output
    );
    assert!(
        output.output.contains("3\tthree"),
        "output={:?}",
        output.output
    );
    assert!(
        output.output.contains("4\tfour"),
        "output={:?}",
        output.output
    );
    assert!(
        !output.output.contains("1\tone"),
        "output={:?}",
        output.output
    );
    assert!(
        !output.output.contains("5\tfive"),
        "output={:?}",
        output.output
    );
}

#[tokio::test]
async fn read_tool_continuation_hint_matches_start_line_style() {
    let temp = tempfile::tempdir().expect("tempdir");
    let path = temp.path().join("sample.txt");
    std::fs::write(&path, "one\ntwo\nthree\nfour\nfive\n").expect("write sample file");

    let tool = ReadTool::new();
    let output = tool
        .execute(
            json!({
                "file_path": "sample.txt",
                "start_line": 2,
                "end_line": 3
            }),
            make_ctx(temp.path().to_path_buf()),
        )
        .await
        .expect("read execution should succeed");

    assert!(
        output.output.contains("use start_line=4 to continue"),
        "output={:?}",
        output.output
    );
}

#[tokio::test]
async fn read_tool_supports_start_line_with_limit() {
    let temp = tempfile::tempdir().expect("tempdir");
    let path = temp.path().join("sample.txt");
    std::fs::write(&path, "one\ntwo\nthree\nfour\nfive\n").expect("write sample file");

    let tool = ReadTool::new();
    let output = tool
        .execute(
            json!({
                "file_path": "sample.txt",
                "start_line": 2,
                "limit": 2
            }),
            make_ctx(temp.path().to_path_buf()),
        )
        .await
        .expect("read execution should succeed");

    assert!(
        output.output.contains("2\ttwo"),
        "output={:?}",
        output.output
    );
    assert!(
        output.output.contains("3\tthree"),
        "output={:?}",
        output.output
    );
    assert!(
        !output.output.contains("4\tfour"),
        "output={:?}",
        output.output
    );
    assert!(
        output.output.contains("use start_line=4 to continue"),
        "output={:?}",
        output.output
    );
}

#[tokio::test]
async fn read_tool_prefers_end_line_over_limit() {
    let temp = tempfile::tempdir().expect("tempdir");
    let path = temp.path().join("sample.txt");
    std::fs::write(&path, "one\ntwo\nthree\nfour\nfive\n").expect("write sample file");

    let tool = ReadTool::new();
    let output = tool
        .execute(
            json!({
                "file_path": "sample.txt",
                "start_line": 2,
                "end_line": 3,
                "limit": 50
            }),
            make_ctx(temp.path().to_path_buf()),
        )
        .await
        .expect("read execution should succeed");

    assert!(
        output.output.contains("2\ttwo"),
        "output={:?}",
        output.output
    );
    assert!(
        output.output.contains("3\tthree"),
        "output={:?}",
        output.output
    );
    assert!(
        !output.output.contains("4\tfour"),
        "output={:?}",
        output.output
    );
    assert!(
        output.output.contains("use start_line=4 to continue"),
        "output={:?}",
        output.output
    );
}

fn tiny_bmp_bytes() -> Vec<u8> {
    // 2x2 24-bit BMP, rows padded to 4 bytes.
    let row: [u8; 8] = [0, 0, 255, 0, 255, 0, 0, 0];
    let pixels: Vec<u8> = row.iter().chain(row.iter()).copied().collect();
    let mut out = Vec::new();
    out.extend_from_slice(b"BM");
    out.extend_from_slice(&(54 + pixels.len() as u32).to_le_bytes());
    out.extend_from_slice(&[0, 0, 0, 0]);
    out.extend_from_slice(&54u32.to_le_bytes());
    out.extend_from_slice(&40u32.to_le_bytes());
    out.extend_from_slice(&2i32.to_le_bytes());
    out.extend_from_slice(&2i32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&24u16.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&(pixels.len() as u32).to_le_bytes());
    out.extend_from_slice(&2835i32.to_le_bytes());
    out.extend_from_slice(&2835i32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&pixels);
    out
}

/// #1712: reading a BMP must attach a PNG, never `image/bmp`, which every
/// provider rejects and which used to brick the session.
#[tokio::test]
async fn read_tool_converts_bmp_to_png_image_block() {
    let temp = tempfile::tempdir().expect("tempdir");
    std::fs::write(temp.path().join("pic.bmp"), tiny_bmp_bytes()).expect("write bmp");

    let output = ReadTool::new()
        .execute(
            json!({"file_path": "pic.bmp"}),
            make_ctx(temp.path().to_path_buf()),
        )
        .await
        .expect("read execution should succeed");

    assert_eq!(output.images.len(), 1, "output={:?}", output.output);
    assert_eq!(output.images[0].media_type, "image/png");
    let bytes = base64::Engine::decode(
        &base64::engine::general_purpose::STANDARD,
        &output.images[0].data,
    )
    .expect("valid base64");
    assert!(bytes.starts_with(b"\x89PNG\r\n\x1a\n"));
    assert!(
        output.output.contains("Converted from BMP"),
        "{}",
        output.output
    );
}

/// Garbage behind an image extension produces text only, with a reason.
#[tokio::test]
async fn read_tool_refuses_undecodable_image_without_image_block() {
    let temp = tempfile::tempdir().expect("tempdir");
    std::fs::write(temp.path().join("fake.png"), b"not really a png").expect("write");

    let output = ReadTool::new()
        .execute(
            json!({"file_path": "fake.png"}),
            make_ctx(temp.path().to_path_buf()),
        )
        .await
        .expect("read execution should succeed");

    assert!(output.images.is_empty());
    assert!(
        output.output.contains("Not sent to the model"),
        "{}",
        output.output
    );
}

#[tokio::test]
async fn read_tool_renders_jupyter_notebook_cells_and_attached_images() {
    const TINY_PNG_B64: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNkYAAAAAYAAjCB0C8AAAAASUVORK5CYII=";
    let temp = tempfile::tempdir().expect("tempdir");
    let nb = json!({
        "cells": [
            {
                "cell_type": "markdown",
                "id": "intro",
                "metadata": {},
                "source": ["# Notebook\n"]
            },
            {
                "cell_type": "code",
                "id": "plot-1",
                "execution_count": 1,
                "metadata": {},
                "source": ["show_plot()"],
                "outputs": [
                    {
                        "output_type": "display_data",
                        "data": {
                            "text/plain": ["<Plot>"],
                            "image/png": TINY_PNG_B64
                        },
                        "metadata": {}
                    }
                ]
            }
        ],
        "metadata": {"language_info": {"name": "python"}},
        "nbformat": 4,
        "nbformat_minor": 5
    });
    std::fs::write(
        temp.path().join("report.ipynb"),
        serde_json::to_string_pretty(&nb).unwrap(),
    )
    .expect("write ipynb");

    let output = ReadTool::new()
        .execute(
            json!({"file_path": "report.ipynb"}),
            make_ctx(temp.path().to_path_buf()),
        )
        .await
        .expect("read notebook should succeed");

    assert!(output.output.contains(
        "<cell id=\"intro\"><cell_type>markdown</cell_type># Notebook\n</cell id=\"intro\">"
    ));
    assert!(
        output
            .output
            .contains("<cell id=\"plot-1\">show_plot()</cell id=\"plot-1\">")
    );
    assert!(output.output.contains("<Plot>"));
    assert_eq!(output.images.len(), 1);
    assert_eq!(output.images[0].media_type, "image/png");
    assert_eq!(
        output.images[0].label.as_deref(),
        Some("report.ipynb#plot-1")
    );
}

#[tokio::test]
async fn read_tool_falls_back_to_raw_text_for_malformed_ipynb() {
    let temp = tempfile::tempdir().expect("tempdir");
    std::fs::write(temp.path().join("broken.ipynb"), "{ not valid json\n").expect("write");

    let output = ReadTool::new()
        .execute(
            json!({"file_path": "broken.ipynb"}),
            make_ctx(temp.path().to_path_buf()),
        )
        .await
        .expect("fallback read should succeed");

    assert!(output.output.contains("1\t{ not valid json"));
    assert!(
        output
            .output
            .contains("could not parse as Jupyter notebook")
    );
}

#[tokio::test]
async fn read_tool_slices_notebook_images_by_line_range_and_handles_binary_ipynb() {
    const TINY_PNG_B64: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNkYAAAAAYAAjCB0C8AAAAASUVORK5CYII=";
    let temp = tempfile::tempdir().expect("tempdir");
    let nb = json!({
        "cells": [
            {
                "cell_type": "markdown",
                "id": "intro",
                "metadata": {},
                "source": ["# Header\n", "Line 2\n", "Line 3"]
            },
            {
                "cell_type": "code",
                "id": "plot-cell",
                "execution_count": 1,
                "metadata": {},
                "source": ["show_plot()"],
                "outputs": [{
                    "output_type": "display_data",
                    "data": { "text/plain": ["<Plot>"], "image/png": TINY_PNG_B64 },
                    "metadata": {}
                }]
            }
        ],
        "metadata": {},
        "nbformat": 4,
        "nbformat_minor": 5
    });
    std::fs::write(
        temp.path().join("sliced.ipynb"),
        serde_json::to_string_pretty(&nb).unwrap(),
    )
    .expect("write ipynb");

    // Slice covering ONLY cell 0 (lines 1..=2) should NOT attach cell 1's image.
    let head = ReadTool::new()
        .execute(
            json!({"file_path": "sliced.ipynb", "start_line": 1, "limit": 2}),
            make_ctx(temp.path().to_path_buf()),
        )
        .await
        .expect("head slice should succeed");
    assert!(head.output.contains("# Header"));
    assert!(head.output.contains("use start_line=3 to continue"));
    assert!(
        head.images.is_empty(),
        "image from outside slice must be omitted"
    );

    // Slice covering cell 1 (lines 4..=6) SHOULD attach cell 1's image.
    let tail = ReadTool::new()
        .execute(
            json!({"file_path": "sliced.ipynb", "start_line": 4, "limit": 10}),
            make_ctx(temp.path().to_path_buf()),
        )
        .await
        .expect("tail slice should succeed");
    assert!(tail.output.contains("show_plot()"));
    assert_eq!(tail.images.len(), 1);
    assert_eq!(
        tail.images[0].label.as_deref(),
        Some("sliced.ipynb#plot-cell")
    );

    // Out-of-range slice should return an explicit empty-range notice.
    let past_eof = ReadTool::new()
        .execute(
            json!({"file_path": "sliced.ipynb", "start_line": 999, "limit": 10}),
            make_ctx(temp.path().to_path_buf()),
        )
        .await
        .expect("past-eof slice should succeed");
    assert!(
        past_eof.output.contains("empty range"),
        "{}",
        past_eof.output
    );

    // Non-UTF-8 binary .ipynb should fall back cleanly to binary detection instead of crashing.
    std::fs::write(
        temp.path().join("corrupt.ipynb"),
        [0xff_u8, 0x00, 0xfe, 0x00],
    )
    .expect("write");
    let binary = ReadTool::new()
        .execute(
            json!({"file_path": "corrupt.ipynb"}),
            make_ctx(temp.path().to_path_buf()),
        )
        .await
        .expect("binary ipynb fallback should succeed");
    assert!(
        binary.output.contains("Binary file detected"),
        "{}",
        binary.output
    );
}

#[tokio::test]
async fn read_tool_defaults_to_200_lines_and_continues_cleanly() {
    let temp = tempfile::tempdir().expect("tempdir");
    let path = temp.path().join("six_hundred.rs");
    let content: String = (1..=600)
        .map(|i| format!("let line_{i} = {i};\n"))
        .collect();
    std::fs::write(&path, content).expect("write fixture");

    let tool = ReadTool::new();
    let first = tool
        .execute(
            json!({"file_path": "six_hundred.rs"}),
            make_ctx(temp.path().to_path_buf()),
        )
        .await
        .expect("default read should succeed");

    assert_eq!(DEFAULT_LIMIT, 200);
    assert_eq!(
        delivered_read_range_from_output(&first.output),
        Some((1, 200))
    );
    assert!(
        first.output.contains("use start_line=201 to continue"),
        "expected start_line=201 continuation hint, got:\n{}",
        &first.output[first.output.len().saturating_sub(240)..]
    );
    let meta = first.metadata.as_ref().expect("read_range metadata");
    assert_eq!(meta["read_range"]["start_line"], 1);
    assert_eq!(meta["read_range"]["end_line"], 200);
    assert_eq!(meta["read_range"]["has_more"], true);
    assert_eq!(meta["read_range"]["truncated_by_budget"], false);

    // Follow-up slice reads remaining lines to EOF cleanly with no continuation notice.
    let second = tool
        .execute(
            json!({"file_path": "six_hundred.rs", "start_line": 201, "limit": 400}),
            make_ctx(temp.path().to_path_buf()),
        )
        .await
        .expect("continuation read should succeed");
    assert_eq!(
        delivered_read_range_from_output(&second.output),
        Some((201, 600))
    );
    assert!(!second.output.contains("to continue"));
    assert_eq!(
        second.metadata.as_ref().unwrap()["read_range"]["has_more"],
        false
    );

    // Explicit limit larger than default and explicit unchanged re-reads must be preserved.
    let explicit_full = tool
        .execute(
            json!({"file_path": "six_hundred.rs", "start_line": 1, "limit": 650}),
            make_ctx(temp.path().to_path_buf()),
        )
        .await
        .expect("explicit full read should succeed");
    assert_eq!(
        delivered_read_range_from_output(&explicit_full.output),
        Some((1, 600))
    );
    let reread = tool
        .execute(
            json!({"file_path": "six_hundred.rs", "start_line": 1, "limit": 650}),
            make_ctx(temp.path().to_path_buf()),
        )
        .await
        .expect("explicit re-read must return content");
    assert_eq!(reread.output, explicit_full.output);
}

#[tokio::test]
async fn read_tool_implicit_byte_budget_breaks_at_line_boundary_with_continuation() {
    let temp = tempfile::tempdir().expect("tempdir");
    let path = temp.path().join("wide.txt");
    // 250 lines x ~300 bytes = ~75 KiB, exceeding READ_DEFAULT_MAX_BYTES (16 KiB)
    // while under the 200-line default cap.
    let filler = "x".repeat(280);
    let content: String = (1..=250)
        .map(|i| format!("row_{i:03}_{filler}\n"))
        .collect();
    std::fs::write(&path, content).expect("write wide fixture");

    let output = ReadTool::new()
        .execute(
            json!({"file_path": "wide.txt"}),
            make_ctx(temp.path().to_path_buf()),
        )
        .await
        .expect("wide file read should succeed");

    let (start_line, end_line) =
        delivered_read_range_from_output(&output.output).expect("delivered range");
    assert_eq!(start_line, 1);
    assert!(
        end_line > 10 && end_line < 200,
        "expected soft byte cap to stop before line 200, got end_line={end_line}"
    );
    let expected_hint = format!("use start_line={} to continue", end_line + 1);
    assert!(
        output.output.contains(&expected_hint),
        "expected {expected_hint} in output tail:\n{}",
        &output.output[output.output.len().saturating_sub(240)..]
    );
    // Confirm the last delivered content line was not sliced mid-line.
    let expected_last_line = format!("{:>5}\trow_{:03}_{}", end_line, end_line, filler);
    assert!(output.output.contains(&expected_last_line));
    let meta = output.metadata.as_ref().expect("metadata");
    assert_eq!(meta["read_range"]["end_line"], end_line);
    assert_eq!(meta["read_range"]["truncated_by_budget"], true);
}

#[test]
fn normalize_read_range_uses_default_limit_for_both_styles() {
    let default_range = normalize_read_range(&ReadInput {
        file_path: "a.rs".into(),
        start_line: None,
        end_line: None,
        offset: None,
        limit: None,
    })
    .unwrap();
    assert_eq!(default_range.start_line_1based(), 1);
    assert_eq!(default_range.limit, DEFAULT_LIMIT);
    assert_eq!(default_range.style, ReadRangeStyle::StartEnd);

    let offset_range = normalize_read_range(&ReadInput {
        file_path: "a.rs".into(),
        start_line: None,
        end_line: None,
        offset: Some(100),
        limit: None,
    })
    .unwrap();
    assert_eq!(offset_range.start_line_1based(), 101);
    assert_eq!(offset_range.limit, DEFAULT_LIMIT);
    assert_eq!(offset_range.style, ReadRangeStyle::OffsetLimit);
}

#[test]
fn delivered_read_range_stops_at_footer_and_ignores_hook_feedback_numbers() {
    let output = "    1\tfirst\n    2\tsecond\n\n[post_tool_feedback]\n  9999\tlinter line\n";
    assert_eq!(delivered_read_range_from_output(output), Some((1, 2)));

    // Non-numbered output (such as a PDF or notebook header followed by TSV rows) must return None.
    let pdf_like = "PDF: report.pdf (12 KB)\n--- Page 1 ---\n1\tcol_a\n2\tcol_b\n";
    assert_eq!(delivered_read_range_from_output(pdf_like), None);
}

#[tokio::test]
async fn read_tool_handles_crlf_and_preserves_bare_cr_at_eof() {
    let temp = tempfile::tempdir().expect("tempdir");
    let path = temp.path().join("endings.txt");
    std::fs::write(&path, b"alpha\r\nbeta\r").expect("write endings");

    let output = ReadTool::new()
        .execute(
            json!({"file_path": "endings.txt"}),
            make_ctx(temp.path().to_path_buf()),
        )
        .await
        .expect("read should succeed");

    assert!(output.output.contains("    1\talpha\n"));
    assert!(!output.output.contains("alpha\r"));
    assert!(output.output.contains("    2\tbeta\r\n"));
}

#[tokio::test]
async fn read_line_bounded_caps_memory_for_huge_single_line() {
    // 256 KiB minified single line followed by a second short line.
    let mut payload = vec![b'x'; 256 * 1024];
    payload.push(b'\n');
    payload.extend_from_slice(b"second line\n");

    let mut reader = BufReader::with_capacity(4096, std::io::Cursor::new(payload));
    let mut buf = Vec::with_capacity(256);

    let first = read_line_bounded(&mut reader, &mut buf)
        .await
        .expect("first line");
    assert!(matches!(
        first,
        BoundedLine::Line {
            truncated_at_cap: true
        }
    ));
    assert_eq!(buf.len(), LINE_CAPTURE_LIMIT);
    assert!(
        buf.capacity() <= LINE_CAPTURE_LIMIT * 2,
        "buffer capacity grew beyond bounded capture limit: {}",
        buf.capacity()
    );

    let second = read_line_bounded(&mut reader, &mut buf)
        .await
        .expect("second line");
    assert!(matches!(
        second,
        BoundedLine::Line {
            truncated_at_cap: false
        }
    ));
    assert_eq!(buf, b"second line\n");

    let eof = read_line_bounded(&mut reader, &mut buf).await.expect("eof");
    assert!(matches!(eof, BoundedLine::Eof));
}

#[tokio::test]
async fn read_tool_skips_huge_line_and_handles_capture_cap_utf8_and_crlf_boundaries() {
    let temp = tempfile::tempdir().expect("tempdir");
    let tool = ReadTool::new();

    // 1. Skipping a huge line before start_line=2 reads line 2 cleanly with O(1) skip.
    let skip_path = temp.path().join("huge_first.txt");
    let mut skip_bytes = vec![b'a'; 512 * 1024];
    skip_bytes.push(b'\n');
    skip_bytes.extend_from_slice(b"target line two\n");
    std::fs::write(&skip_path, skip_bytes).expect("write huge_first");
    let skipped = tool
        .execute(
            json!({"file_path": "huge_first.txt", "start_line": 2, "limit": 5}),
            make_ctx(temp.path().to_path_buf()),
        )
        .await
        .expect("skip huge line");
    assert_eq!(skipped.output, "    2\ttarget line two\n");

    // 2. Boundary cases around MAX_LINE_LEN (2000) and LINE_CAPTURE_LIMIT (2004):
    // - Line 1: exactly 2000 ASCII bytes + "\r\n" -> MUST NOT truncate.
    // - Line 2: 2001 ASCII bytes + 4-byte emoji (split across capture cap!) + "\n" -> truncates cleanly to 2000 ASCII bytes + "...".
    // - Line 3: 1998 ASCII bytes + 4-byte emoji + "\r\n" (2004 bytes total) -> truncates cleanly to 1998 ASCII bytes + "...".
    // - Line 4: 64 KiB single line with no trailing newline -> truncates cleanly to 2000 bytes + "...".
    let boundary_path = temp.path().join("boundaries.txt");
    let mut data = Vec::new();
    data.extend_from_slice(&vec![b'a'; MAX_LINE_LEN]);
    data.extend_from_slice(b"\r\n");
    data.extend_from_slice(&vec![b'b'; MAX_LINE_LEN + 1]);
    data.extend_from_slice("🦀\n".as_bytes());
    data.extend_from_slice(&vec![b'c'; MAX_LINE_LEN - 2]);
    data.extend_from_slice("🦀\r\n".as_bytes());
    data.extend_from_slice(&vec![b'd'; 64 * 1024]);
    std::fs::write(&boundary_path, data).expect("write boundaries");

    let out = tool
        .execute(
            json!({"file_path": "boundaries.txt"}),
            make_ctx(temp.path().to_path_buf()),
        )
        .await
        .expect("read boundaries");

    let lines: Vec<&str> = out.output.lines().collect();
    assert_eq!(lines.len(), 4);
    assert_eq!(lines[0], format!("    1\t{}", "a".repeat(MAX_LINE_LEN)));
    assert_eq!(lines[1], format!("    2\t{}...", "b".repeat(MAX_LINE_LEN)));
    assert_eq!(
        lines[2],
        format!("    3\t{}...", "c".repeat(MAX_LINE_LEN - 2))
    );
    assert_eq!(lines[3], format!("    4\t{}...", "d".repeat(MAX_LINE_LEN)));

    // 3. Genuine invalid UTF-8 in prefix and truncated UTF-8 at exact capture-cap EOF still error.
    let bad_prefix = temp.path().join("bad_prefix.txt");
    let mut bad_bytes = b"hello ".to_vec();
    bad_bytes.push(0xFF);
    bad_bytes.extend_from_slice(&vec![b'z'; 4096]);
    std::fs::write(&bad_prefix, bad_bytes).expect("write bad_prefix");
    assert!(
        tool.execute(
            json!({"file_path": "bad_prefix.txt"}),
            make_ctx(temp.path().to_path_buf()),
        )
        .await
        .is_err(),
        "invalid UTF-8 byte in prefix must fail"
    );

    let bad_eof = temp.path().join("bad_eof.txt");
    let mut eof_bytes = vec![b'e'; LINE_CAPTURE_LIMIT - 1];
    eof_bytes.push(0xF0); // incomplete 4-byte UTF-8 sequence at exact cap EOF
    std::fs::write(&bad_eof, eof_bytes).expect("write bad_eof");
    assert!(
        tool.execute(
            json!({"file_path": "bad_eof.txt"}),
            make_ctx(temp.path().to_path_buf()),
        )
        .await
        .is_err(),
        "incomplete UTF-8 at EOF without trailing line bytes must fail"
    );
}

#[tokio::test]
async fn default_read_appends_compact_symbol_outline_for_unread_tail_lines() {
    let temp = tempfile::tempdir().expect("tempdir");
    let path = temp.path().join("pagination.rs");

    let mut lines: Vec<String> = (1..=759).map(|i| format!("// filler line {i}")).collect();
    lines.push("pub fn paginate_items<T>(items: &[T], page: usize) -> Vec<T> {".to_string()); // L760
    lines.push("    Vec::new()".to_string()); // L761
    lines.push("}".to_string()); // L762
    lines.push("pub const MAX_PAGE_SIZE: usize = 64;".to_string()); // L763
    lines.push("mod tests {".to_string()); // L764
    lines.push("    fn helper_check() {}".to_string()); // L765
    lines.push("}".to_string()); // L766
    std::fs::write(&path, lines.join("\n") + "\n").expect("write pagination fixture");

    let tool = ReadTool::new();
    let default_out = tool
        .execute(
            json!({"file_path": "pagination.rs"}),
            make_ctx(temp.path().to_path_buf()),
        )
        .await
        .expect("default read should succeed");

    assert_eq!(
        delivered_read_range_from_output(&default_out.output),
        Some((1, 200))
    );
    assert!(
        default_out.output.contains("Symbols later in file:"),
        "expected remainder outline footer, got tail:\n{}",
        &default_out.output[default_out.output.len().saturating_sub(320)..]
    );
    assert!(
        default_out.output.contains("L760 pub fn paginate_items"),
        "expected exact L760 symbol in outline footer, got tail:\n{}",
        &default_out.output[default_out.output.len().saturating_sub(320)..]
    );
    assert!(
        default_out.output.contains("L763 pub const MAX_PAGE_SIZE"),
        "expected exact L763 const in outline footer"
    );
    assert!(
        default_out.output.contains("L764 mod tests"),
        "expected exact L764 mod tests in outline footer"
    );

    // Explicit limit reads must omit the remainder outline and preserve exact behavior.
    let explicit_out = tool
        .execute(
            json!({"file_path": "pagination.rs", "start_line": 1, "limit": 50}),
            make_ctx(temp.path().to_path_buf()),
        )
        .await
        .expect("explicit read should succeed");
    assert_eq!(
        delivered_read_range_from_output(&explicit_out.output),
        Some((1, 50))
    );
    assert!(!explicit_out.output.contains("Symbols later in file:"));
}

#[tokio::test]
async fn remainder_outline_supports_ts_python_go_and_markdown() {
    let temp = tempfile::tempdir().expect("tempdir");
    let tool = ReadTool::new();

    for (file_name, filler, target_decl, expected) in [
        (
            "service.ts",
            "// filler",
            "export async function fetchSession(id: string) {",
            "L220 export function fetchSession",
        ),
        (
            "worker.py",
            "# filler",
            "def run_pipeline(items):",
            "L220 def run_pipeline",
        ),
        (
            "router.go",
            "// filler",
            "func (s *Server) HandleHealth() {",
            "L220 func HandleHealth",
        ),
        (
            "GUIDE.md",
            "plain text line",
            "## Architecture Overview",
            "L220 ## Architecture Overview",
        ),
    ] {
        let mut lines: Vec<String> = (1..=219).map(|_| filler.to_string()).collect();
        lines.push(target_decl.to_string()); // L220
        lines.push(filler.to_string());
        std::fs::write(temp.path().join(file_name), lines.join("\n") + "\n").unwrap();

        let out = tool
            .execute(
                json!({"file_path": file_name}),
                make_ctx(temp.path().to_path_buf()),
            )
            .await
            .expect("read should succeed");
        assert!(
            out.output.contains(expected),
            "expected `{expected}` in {file_name} outline footer, got:\n{}",
            &out.output[out.output.len().saturating_sub(320)..]
        );
    }
}
