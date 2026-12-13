use super::*;

#[test]
fn rows_from_strings_preserves_context_and_line_numbers() {
    let old = "line1\nline2\nold_val\nline4\nline5\n";
    let new = "line1\nline2\nnew_val\nline4\nline5\n";
    let rows = rows_from_strings(old, new, 2, Some("src/a.rs"), 10, 10);
    assert_eq!(rows.len(), 6);
    assert_eq!(rows[0].kind, StructuredDiffRowKind::Context);
    assert_eq!(rows[0].old_line, Some(10));
    assert_eq!(rows[0].new_line, Some(10));
    assert_eq!(rows[1].kind, StructuredDiffRowKind::Context);
    assert_eq!(rows[2].kind, StructuredDiffRowKind::Del);
    assert_eq!(rows[2].old_line, Some(12));
    assert_eq!(rows[3].kind, StructuredDiffRowKind::Add);
    assert_eq!(rows[3].new_line, Some(12));
    assert_eq!(rows[4].kind, StructuredDiffRowKind::Context);
    assert_eq!(rows[4].new_line, Some(13));
}

#[test]
fn word_diff_highlights_localized_token_change_and_skips_full_rewrite() {
    let (old_r, new_r) = compute_word_diff_ranges(
        "let count = compute_total(items, false);",
        "let count = compute_total(items, true);",
    )
    .expect("localized change should produce word diff ranges");
    assert_eq!(old_r.len(), 1);
    assert_eq!(new_r.len(), 1);
    assert_eq!(
        &"let count = compute_total(items, false);"[old_r[0].clone()],
        "false"
    );
    assert_eq!(
        &"let count = compute_total(items, true);"[new_r[0].clone()],
        "true"
    );

    assert!(
        compute_word_diff_ranges(
            "fn completely_different_a() { foo(); }",
            "struct BrandNewThing { bar: usize }",
        )
        .is_none(),
        "full rewrite above 0.45 threshold must skip word-level highlight"
    );
}

#[test]
fn inline_diff_does_not_fold_single_remaining_line() {
    let new_13 = (1..=13)
        .map(|i| format!("let v{i} = {i};"))
        .collect::<Vec<_>>()
        .join("\n");
    let rows = rows_from_strings("", &new_13, 0, Some("src/demo.rs"), 1, 1);
    assert_eq!(rows.len(), 13);

    let rendered = render_inline_structured_diff(
        &rows,
        Some("src/demo.rs"),
        80,
        "  ",
        Some(MAX_INLINE_DIFF_LINES),
        Some("tool-1"),
        false,
    );
    assert!(
        rendered.toggle.is_none(),
        "13 lines (limit+1) must render all 13 without folding +1 line"
    );
    let text: Vec<String> = rendered.lines.iter().map(Line::to_string).collect();
    assert!(text.iter().any(|l| l.contains("v13")));
    assert!(!text.iter().any(|l| l.contains("more lines")));
}

#[test]
fn inline_diff_folds_above_13_lines_and_respects_row_widths() {
    let new_20 = (1..=20)
        .map(|i| format!("pub fn example_{i}(arg: &str) -> usize {{ arg.len() + {i} }}"))
        .collect::<Vec<_>>()
        .join("\n");
    let rows = rows_from_strings("", &new_20, 0, Some("src/demo.rs"), 1, 1);

    for width in [48usize, 80, 120, 160] {
        let rendered = render_inline_structured_diff(
            &rows,
            Some("src/demo.rs"),
            width,
            "  ",
            Some(MAX_INLINE_DIFF_LINES),
            Some("tool-2"),
            false,
        );
        assert!(
            rendered.toggle.is_some(),
            "width {width} should emit toggle"
        );
        assert_eq!(rendered.file_links.len(), 1);
        assert_eq!(rendered.file_links[0].path, "src/demo.rs");

        for line in &rendered.lines {
            assert!(
                line.width() <= width,
                "line exceeded width {width}: got {} cells in {:?}",
                line.width(),
                line.to_string()
            );
        }

        // Added rows should be full-width padded with diff_added_bg.
        let add_line = &rendered.lines[1];
        assert_eq!(add_line.width(), width);
        assert!(
            add_line
                .spans
                .iter()
                .any(|s| s.style.bg == Some(diff_added_bg())),
            "added row must carry theme diff_added_bg"
        );
    }
}

#[test]
fn unified_diff_parser_preserves_context_and_hunk_line_numbers() {
    let patch = "\
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -10,4 +10,4 @@
 fn keep() {}
-let x = 1;
+let x = 2;
 fn after() {}
";
    let rows = rows_from_unified_diff(patch, None);
    assert_eq!(rows.len(), 4);
    assert_eq!(rows[0].kind, StructuredDiffRowKind::Context);
    assert_eq!(rows[0].old_line, Some(10));
    assert_eq!(rows[0].new_line, Some(10));
    assert_eq!(rows[1].kind, StructuredDiffRowKind::Del);
    assert_eq!(rows[1].old_line, Some(11));
    assert_eq!(rows[2].kind, StructuredDiffRowKind::Add);
    assert_eq!(rows[2].new_line, Some(11));
    assert_eq!(rows[3].kind, StructuredDiffRowKind::Context);
    assert_eq!(rows[3].new_line, Some(12));
}

#[test]
fn context_line_with_checkmark_colon_is_not_misparsed_as_file_header() {
    let patch = "\
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -1,3 +1,3 @@
 ✓ ok: keep this context line
-let a = 1;
+let a = 2;
";
    let rows = rows_from_unified_diff(patch, None);
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0].kind, StructuredDiffRowKind::Context);
    assert_eq!(rows[0].file_path.as_deref(), Some("src/lib.rs"));
    assert_eq!(rows[1].file_path.as_deref(), Some("src/lib.rs"));
}

#[test]
fn narrow_inline_diff_never_exceeds_row_width_and_handles_blank_lines() {
    let rows = rows_from_strings(
        "a\n\nb\n",
        "a\n\nc\n",
        1,
        Some("very/long/dir/file.rs"),
        1,
        1,
    );
    for width in [16usize, 24, 32] {
        let rendered = render_inline_structured_diff(
            &rows,
            Some("very/long/dir/file.rs"),
            width,
            "  ",
            Some(MAX_INLINE_DIFF_LINES),
            Some("t"),
            false,
        );
        for line in &rendered.lines {
            assert!(
                line.width() <= width,
                "width={width}: line exceeded budget ({} cells): {:?}",
                line.width(),
                line.to_string()
            );
        }
        // Header must preserve the filename rather than truncating it away.
        assert!(
            rendered.lines[0].to_string().contains("file.rs"),
            "width={width}: header lost filename: {:?}",
            rendered.lines[0].to_string()
        );
    }
}

#[test]
fn context_line_starting_with_digits_plus_inside_hunk_stays_context() {
    let patch = "\
--- a/math.rs
+++ b/math.rs
@@ -10,3 +10,3 @@
 1+ 2
-let x = 3;
+let x = 4;
";
    let rows = rows_from_unified_diff(patch, None);
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0].kind, StructuredDiffRowKind::Context);
    assert_eq!(rows[0].old_line, Some(10));
    assert_eq!(rows[0].new_line, Some(10));
    assert_eq!(rows[0].content, "1+ 2");
}

#[test]
fn render_hunk_lines_expands_tabs_and_pads_exact_width() {
    let rows = rows_from_strings("\told_call()\n", "\tnew_call()\n", 0, Some("main.go"), 1, 1);
    let lines = render_hunk_lines(&rows, Some("go"), true, Some(60));
    assert_eq!(lines.len(), 2);
    for line in &lines {
        let text = line.to_string();
        assert!(!text.contains('\t'), "tab must be expanded: {text:?}");
        assert_eq!(line.width(), 60, "padded width must match fill_width");
    }
}
