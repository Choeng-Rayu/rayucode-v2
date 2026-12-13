//! Compact main-chat tool rendering with clickable file-path links,
//! expandable 3–4 line Bash output previews, and framed inline structured diffs.

use super::*;
use rayucode_tui_messages::{PreparedFileLink, PreparedToolToggle};
use std::path::Path;

#[derive(Clone, Debug, Default)]
pub(in crate::tui::ui) struct RenderedToolBlock {
    pub lines: Vec<Line<'static>>,
    pub file_links: Vec<PreparedFileLink>,
    pub tool_toggles: Vec<PreparedToolToggle>,
}

#[cfg(test)]
pub(in crate::tui::ui) fn render_compact_tool_message(
    msg: &DisplayMessage,
    width: u16,
    diff_mode: crate::config::DiffDisplayMode,
) -> Vec<Line<'static>> {
    render_compact_tool_message_with_links(msg, width, diff_mode, false, None).lines
}

pub(in crate::tui::ui) fn render_compact_tool_message_with_links(
    msg: &DisplayMessage,
    width: u16,
    diff_mode: crate::config::DiffDisplayMode,
    tool_expanded: bool,
    working_dir: Option<&Path>,
) -> RenderedToolBlock {
    let centered = markdown::center_code_blocks();
    let block = if centered {
        super::super::centered_content_block_width(width, 96)
    } else {
        usize::from(width)
    };
    let cells = block.saturating_sub(1);
    let unnamed = ToolCall {
        name: "Tool".into(),
        ..Default::default()
    };
    let tool = msg.tool_data.as_ref().unwrap_or(&unnamed);
    let interrupted = is_interrupted_batch(msg);
    let batch_counts = (tool.name == "batch")
        .then(|| tools_ui::parse_batch_completion_counts(&msg.content))
        .flatten();
    let (failed, partial) = batch_counts.map_or_else(
        || (tools_ui::tool_output_looks_failed(&msg.content), false),
        |counts| {
            (
                counts.failed > 0 && counts.succeeded == 0,
                counts.failed > 0 && counts.succeeded > 0,
            )
        },
    );
    let badge = tool_message_output_badge(msg, interrupted);
    let tokens = if badge.label.is_empty() {
        badge.label
    } else {
        format!("~{}", badge.label)
    };
    let usage = tools_ui::tool_usage_label(&tokens, msg.duration_secs, &msg.content);
    let (mut lines, header_link) = tools_ui::tool_header_with_metrics_and_link(
        tool,
        &tools_ui::tool_description(tool, cells),
        tools_ui::outcome_color(interrupted || failed, partial),
        cells,
        tools_ui::tool_usage_spans(usage, badge.color, msg.duration_secs, &msg.content),
    );
    let mut file_links = Vec::new();
    let mut tool_toggles = Vec::new();
    if let Some(link) = header_link {
        file_links.push(link);
    }

    let tool_key = tools_ui::tool_expand_key(msg);

    if tool.name == "batch" {
        let results = tools_ui::parse_batch_sub_outputs_by_index(&msg.content);
        for (i, child) in batch_child_tools(tool).enumerate() {
            let result = results.get(&(i + 1));
            let child_failed = result.map_or(failed || interrupted, |result| result.errored);
            let usage = tools_ui::batch_subcall_usage(
                result
                    .filter(|_| !interrupted)
                    .map(|result| result.content.as_str()),
                result.and_then(|result| result.metrics),
            );
            let sub_start = lines.len();
            let (sub_rows, sub_link) = tools_ui::compact_batch_subcall_lines_with_link(
                &child,
                tools_ui::outcome_color(child_failed, false),
                cells,
                usage,
            );
            lines.extend(sub_rows);
            if let Some(mut link) = sub_link {
                link.abs_line += sub_start;
                file_links.push(link);
            }
        }
    } else if tools_ui::is_shell_tool(tool) {
        let body_start = lines.len();
        let preview = tools_ui::bash_preview_output_rows(
            tool,
            &msg.content,
            cells,
            interrupted || failed,
            Some(&tool_key),
            tool_expanded,
        );
        lines.extend(preview.lines);
        if let Some(mut toggle) = preview.toggle {
            toggle.abs_line += body_start;
            tool_toggles.push(toggle);
        }
    } else if tools_ui::is_edit_tool_name(&tool.name) {
        if diff_mode.is_inline() && !interrupted && !failed {
            let rows = crate::tui::ui_structured_diff::structured_diff_rows_for_tool(
                tool,
                &msg.content,
                working_dir,
            );
            if !rows.is_empty() {
                let fold_limit = if tool_expanded || diff_mode.is_full_inline() {
                    None
                } else {
                    Some(crate::tui::ui_structured_diff::MAX_INLINE_DIFF_LINES)
                };
                let body_start = lines.len();
                let rendered = crate::tui::ui_structured_diff::render_inline_structured_diff(
                    &rows,
                    tools_ui::transcript::edit_tool_file_path(tool).as_deref(),
                    cells,
                    "  ",
                    fold_limit,
                    Some(&tool_key),
                    tool_expanded,
                );
                lines.extend(rendered.lines);
                for mut link in rendered.file_links {
                    link.abs_line += body_start;
                    file_links.push(link);
                }
                if let Some(mut toggle) = rendered.toggle {
                    toggle.abs_line += body_start;
                    tool_toggles.push(toggle);
                }
            }
        } else if failed {
            lines.push(render_tool_failure_reason(&msg.content, cells, 2));
        }
    }

    if centered {
        let pad = (width as usize).saturating_sub(block.min(width as usize)) / 2;
        super::super::left_pad_lines_to_block_width(&mut lines, width, block);
        if pad > 0 {
            for link in &mut file_links {
                link.col_start += pad;
            }
            for toggle in &mut tool_toggles {
                toggle.col_start += pad;
            }
        }
    }

    RenderedToolBlock {
        lines,
        file_links,
        tool_toggles,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expanded_diff_rows_preserve_source_and_align_continuations() {
        let source = "    let result = compute(\"界界 e\u{301}\", argument);";
        let parsed = ParsedDiffLine {
            kind: DiffLineKind::Add,
            prefix: "9+ ".into(),
            content: source.into(),
            file_path: None,
        };
        let rows = expanded_diff_row(&parsed, Some("rs"), 3, 24);
        assert!(rows.len() > 1);
        assert!(extract_line_text(&rows[0]).starts_with("│   9 +     let"));
        let mut reconstructed = String::new();
        for (index, row) in rows.iter().enumerate() {
            assert!(row.width() <= 24, "{row:?}");
            assert_eq!(row.alignment, Some(Alignment::Left));
            if index > 0 {
                assert!(extract_line_text(row).starts_with("│     ↪ "));
            }
            for span in row.spans.iter().skip(if index == 0 { 2 } else { 1 }) {
                reconstructed.push_str(&span.content);
            }
        }
        assert_eq!(reconstructed, source);
        assert_eq!(rows[0].spans[1].style.bg, Some(diff_added_bg()));
        assert_eq!(
            rows[0].spans[1].style.fg,
            Some(ensure_contrast_on_bg(
                diff_add_color(),
                diff_added_bg(),
                4.5
            ))
        );
    }

    #[test]
    fn expanded_diff_rows_fit_narrow_widths_and_expand_tabs() {
        let parsed = ParsedDiffLine {
            kind: DiffLineKind::Del,
            prefix: "123- ".into(),
            content: "\t界\tvalue".into(),
            file_path: None,
        };
        for width in 0..60 {
            let rows = expanded_diff_row(&parsed, None, 3, width);
            assert!(
                rows.iter().all(|row| row.width() <= width),
                "{width}: {rows:?}"
            );
        }
        let rows = expanded_diff_row(&parsed, None, 3, 60);
        assert_eq!(extract_line_text(&rows[0]), "│ 123 -     界  value");
        assert_eq!(rows[0].spans[1].style.bg, Some(diff_removed_bg()));
        assert_eq!(
            rows[0].spans[1].style.fg,
            Some(ensure_contrast_on_bg(
                diff_del_color(),
                diff_removed_bg(),
                4.5
            ))
        );
        let blank = ParsedDiffLine {
            content: String::new(),
            ..parsed
        };
        assert_eq!(expanded_diff_row(&blank, None, 3, 60).len(), 1);
    }
}
