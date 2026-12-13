use super::*;
use crate::tui::DisplayMessage;
use rayucode_tui_messages::{PreparedFileLink, PreparedToolToggle};
use rayucode_tui_style::theme;
use std::borrow::Cow;

/// Default visible wrapped lines of Bash output in main chat (matches `rayu-cli`:
/// 3 lines, or 4 lines when only 1 extra line remains so `+1 line` is never folded).
pub(in crate::tui::ui) const MAX_BASH_PREVIEW_LINES: usize = 3;

/// Safety cap when expanding a huge Bash output inline in main chat.
pub(in crate::tui::ui) const MAX_INLINE_EXPANDED_BASH_LINES: usize = 500;

/// Rendered Bash output rows plus an optional clickable expand/collapse toggle.
#[derive(Clone, Debug, Default)]
pub(in crate::tui::ui) struct RenderedBashOutput {
    pub lines: Vec<Line<'static>>,
    /// Relative line index (0-based within `lines`) for the clickable toggle row.
    pub toggle: Option<PreparedToolToggle>,
}

/// Stable key used to track per-tool inline expansion in `App::expanded_tool_ids`.
pub(in crate::tui::ui) fn tool_expand_key(msg: &DisplayMessage) -> String {
    if let Some(id) = msg
        .tool_data
        .as_ref()
        .map(|t| t.id.trim())
        .filter(|id| !id.is_empty())
    {
        id.to_string()
    } else {
        format!("msg-{:016x}", msg.stable_cache_hash())
    }
}

/// Extract a clean single-line shell command from a Bash/shell tool call.
pub(in crate::tui::ui) fn shell_command_text(tool: &ToolCall) -> Option<String> {
    let raw = tool
        .input
        .get("command")
        .and_then(serde_json::Value::as_str)?
        .trim();
    if raw.is_empty() {
        return None;
    }
    let clean = crate::message::strip_ansi_escape_sequences(raw);
    let collapsed = clean.split_whitespace().collect::<Vec<_>>().join(" ");
    (!collapsed.is_empty()).then_some(collapsed)
}

/// Canonical extractor for the primary file path touched by an edit/write/patch
/// tool call (shared across tool headers, inline diffs, and edit-range tracking).
pub(crate) fn edit_tool_file_path(tool: &ToolCall) -> Option<String> {
    tool.input
        .get("file_path")
        .or_else(|| tool.input.get("path"))
        .or_else(|| tool.input.get("notebook_path"))
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(str::to_string)
        .or_else(|| {
            tool.input
                .get("patch_text")
                .and_then(serde_json::Value::as_str)
                .and_then(
                    |patch_text| match edit_render_name(&tool.name, &tool.input) {
                        "apply_patch" => extract_apply_patch_primary_file(patch_text),
                        "patch" => extract_unified_patch_primary_file(patch_text),
                        _ => None,
                    },
                )
        })
}

/// Extract the primary file path (and optional 1-based start line) for
/// file-oriented tool calls (`Read`, `Edit`, `Write`, `Patch`, `NotebookEdit`).
pub(in crate::tui::ui) fn primary_tool_file_path(
    tool: &ToolCall,
) -> Option<(String, Option<usize>)> {
    match canonical_tool_name(&tool.name) {
        "read" | "file_read" => {
            let path = tool
                .input
                .get("file_path")
                .or_else(|| tool.input.get("path"))
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|p| !p.is_empty())?;
            let line = tool
                .input
                .get("offset")
                .or_else(|| tool.input.get("start_line"))
                .and_then(serde_json::Value::as_u64)
                .map(|n| (n as usize).max(1));
            Some((path.to_string(), line))
        }
        "edit" | "multiedit" | "write" | "patch" | "apply_patch" | "notebook_edit" => {
            let path = edit_tool_file_path(tool)?;
            Some((path, None))
        }
        _ => None,
    }
}

fn tool_label(tool: &ToolCall) -> &str {
    match canonical_tool_name(&tool.name) {
        "bash" | "shell" | "Bash" => "Bash",
        "read" | "file_read" | "Read" => "Read",
        "grep" | "Grep" => "Grep",
        "agentgrep" => "AgentGrep",
        "glob" | "Glob" => "Glob",
        "ls" | "list" | "list_directory" => "List",
        "edit" | "multiedit" => "Edit",
        "write" => "Write",
        "patch" | "apply_patch" => "Patch",
        "notebook_edit" => "NotebookEdit",
        "web_fetch" | "webfetch" => "WebFetch",
        "subagent" | "agent" => "Agent",
        "batch" => "Batch",
        _ => resolve_display_tool_name(&tool.name),
    }
}

pub(in crate::tui::ui) fn tool_header(
    tool: &ToolCall,
    subject: &str,
    color: Color,
    width: usize,
) -> Line<'static> {
    tool_header_with_link(tool, subject, color, width).0
}

pub(in crate::tui::ui) fn tool_header_with_link(
    tool: &ToolCall,
    subject: &str,
    color: Color,
    width: usize,
) -> (Line<'static>, Option<PreparedFileLink>) {
    let label = tool_label(tool);
    let mut spans = vec![
        Span::styled("● ", Style::default().fg(color)),
        Span::styled(
            label.to_owned(),
            Style::default().fg(tool_category_color(&tool.name)).bold(),
        ),
    ];
    let subject = crate::message::strip_ansi_escape_sequences(subject);
    let subject = subject.split_whitespace().collect::<Vec<_>>().join(" ");
    let prefix_width = UnicodeWidthStr::width("● ") + label.width();
    let available = width.saturating_sub(label.width() + 4);
    let mut file_link = None;
    if !subject.is_empty() && available > 0 {
        if let Some((full_path, line_num)) = primary_tool_file_path(tool) {
            let displayed = truncate_path_display(&subject, available);
            let disp_w = displayed.width();
            spans.push(Span::styled("(", Style::default().fg(dim_color())));
            spans.push(Span::styled(
                displayed,
                Style::default()
                    .fg(theme::file_link_color())
                    .add_modifier(Modifier::UNDERLINED),
            ));
            spans.push(Span::styled(")", Style::default().fg(dim_color())));
            let col_start = prefix_width + 1; // right after "("
            if col_start < width && disp_w > 0 {
                file_link = Some(PreparedFileLink {
                    abs_line: 0,
                    col_start,
                    col_width: disp_w.min(width.saturating_sub(col_start)),
                    path: full_path,
                    line_number: line_num,
                });
            }
        } else {
            let displayed = truncate_end_display(&subject, available);
            spans.push(Span::styled(
                format!("({displayed})"),
                Style::default().fg(dim_color()),
            ));
        }
    }
    let line = super::super::truncate_line_with_ellipsis_to_width(&Line::from(spans), width);
    (line, file_link)
}

pub(in crate::tui::ui) fn tool_category_color(name: &str) -> Color {
    use rayucode_tui_tool_display::ToolColorCategory::*;
    match rayucode_tui_tool_display::classify_tool_color_category(name) {
        Execute => theme::tool_execute_color(),
        Read => theme::tool_read_color(),
        Search => theme::tool_search_color(),
        Edit => theme::tool_edit_color(),
        Web => theme::tool_web_color(),
        Task => theme::tool_task_color(),
        Brand => theme::brand_color(),
    }
}

/// Give the call and its metrics separate width budgets so a long intent
/// or path cannot make the duration and token count disappear.
pub(in crate::tui::ui) fn tool_header_with_metrics(
    tool: &ToolCall,
    subject: &str,
    color: Color,
    width: usize,
    metrics: Vec<Span<'static>>,
) -> Vec<Line<'static>> {
    tool_header_with_metrics_and_link(tool, subject, color, width, metrics).0
}

pub(in crate::tui::ui) fn tool_header_with_metrics_and_link(
    tool: &ToolCall,
    subject: &str,
    color: Color,
    width: usize,
    metrics: Vec<Span<'static>>,
) -> (Vec<Line<'static>>, Option<PreparedFileLink>) {
    if metrics.is_empty() {
        let (line, link) = tool_header_with_link(tool, subject, color, width);
        return (vec![line], link);
    }
    let metrics = Line::from(metrics);
    let minimum_header = tool_label(tool).width() + 2 + if subject.is_empty() { 0 } else { 5 };
    if minimum_header + 3 + metrics.width() <= width {
        let (mut header, link) =
            tool_header_with_link(tool, subject, color, width - 3 - metrics.width());
        header
            .spans
            .push(Span::styled(" · ", Style::default().fg(dim_color())));
        header.spans.extend(metrics.spans);
        (vec![header], link)
    } else {
        let (header, link) = tool_header_with_link(tool, subject, color, width);
        let mut detail = Line::from(vec![Span::styled("  ⎿ ", Style::default().fg(dim_color()))]);
        detail.spans.extend(metrics.spans);
        (
            vec![
                header,
                super::super::truncate_line_with_ellipsis_to_width(&detail, width),
            ],
            link,
        )
    }
}

pub(in crate::tui::ui) fn tool_response(text: impl Into<String>, width: usize) -> Line<'static> {
    super::super::truncate_line_with_ellipsis_to_width(
        &Line::from(vec![
            Span::styled("  ⎿ ", Style::default().fg(dim_color())),
            Span::styled(text.into(), Style::default().fg(dim_color())),
        ]),
        width,
    )
}

pub(in crate::tui::ui) fn compact_batch_subcall_lines(
    tool: &ToolCall,
    color: Color,
    width: usize,
    usage: Vec<Span<'static>>,
) -> Vec<Line<'static>> {
    compact_batch_subcall_lines_with_link(tool, color, width, usage).0
}

pub(in crate::tui::ui) fn compact_batch_subcall_lines_with_link(
    tool: &ToolCall,
    color: Color,
    width: usize,
    usage: Vec<Span<'static>>,
) -> (Vec<Line<'static>>, Option<PreparedFileLink>) {
    let cells = width.saturating_sub(4);
    let (mut rows, mut link) = tool_header_with_metrics_and_link(
        tool,
        &tool_description(tool, cells),
        color,
        cells,
        usage,
    );
    for row in &mut rows {
        row.spans.insert(0, Span::raw("    "));
    }
    if let Some(link) = link.as_mut() {
        link.col_start += 4;
    }
    (rows, link)
}

pub(in crate::tui::ui) fn running_metrics_on_header(width: usize) -> bool {
    width >= 40
}

pub(in crate::tui::ui) fn tool_description(tool: &ToolCall, cells: usize) -> Cow<'_, str> {
    if is_shell_tool(tool) || tool.input.get("command").is_some() {
        if let Some(cmd) = shell_command_text(tool) {
            return Cow::Owned(cmd);
        }
        if let Some(intent) = tool
            .intent
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return Cow::Borrowed(intent);
        }
        return Cow::Borrowed("Run command");
    }
    if let Some((path, _)) = primary_tool_file_path(tool) {
        return Cow::Owned(path);
    }
    if let Some(intent) = tool
        .intent
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Cow::Borrowed(intent)
    } else if is_memory_store_tool(tool) {
        Cow::Borrowed("Save memory")
    } else if tool.name.starts_with("mcp__") {
        Cow::Borrowed("")
    } else {
        Cow::Owned(get_tool_summary_with_budget(tool, 50, Some(cells)))
    }
}

pub(in crate::tui::ui) fn running_tool_header(
    tool: &ToolCall,
    metrics: Line<'static>,
    width: usize,
) -> Line<'static> {
    let suffix = width.saturating_sub(metrics.width() + 3);
    let mut header = tool_header(
        tool,
        &tool_description(tool, width),
        super::super::accent_color(),
        suffix,
    );
    header
        .spans
        .push(Span::styled(" · ", Style::default().fg(dim_color())));
    header.spans.extend(metrics.spans);
    super::super::truncate_line_with_ellipsis_to_width(&header, width)
}

pub(in crate::tui::ui) fn tool_command_rows(tool: &ToolCall, width: usize) -> Vec<Line<'static>> {
    let Some(command) = tool
        .input
        .get("command")
        .and_then(serde_json::Value::as_str)
    else {
        return Vec::new();
    };
    let rows = output_rows(command, width, None);
    if rows.is_empty() {
        return rows;
    }
    let mut lines = vec![tool_response("Command", width)];
    lines.extend(rows);
    lines
}

pub(in crate::tui::ui) fn pending_tool_lines(
    message: &DisplayMessage,
    width: u16,
    progress: Option<&crate::protocol::BashProgress>,
    expanded: bool,
) -> Vec<Line<'static>> {
    let Some(tool) = &message.tool_data else {
        return Vec::new();
    };
    let centered = crate::tui::markdown::center_code_blocks();
    let block = if centered {
        super::super::centered_content_block_width(width, 96)
    } else {
        usize::from(width)
    };
    let cells = block.saturating_sub(1);
    let running = message.content == "Running…";
    let activity = if runs_in_background(tool) && running {
        "Starting in background…"
    } else {
        &message.content
    };
    let mut lines = vec![tool_header(
        tool,
        &tool_description(tool, cells),
        if running {
            super::super::accent_color()
        } else {
            dim_color()
        },
        cells,
    )];
    let metrics_below_header = running && !running_metrics_on_header(cells);
    if expanded || metrics_below_header {
        lines.push(tool_response(activity, cells));
    }
    if expanded {
        lines.extend(tool_command_rows(tool, cells));
        if let Some(progress) = progress {
            lines.extend(live_tool_output_rows(&progress.tail, cells));
        }
    } else if is_shell_tool(tool)
        && let Some(progress) = progress
        && !progress.tail.trim().is_empty()
    {
        let mut tail_rows = Vec::new();
        for_each_output_row(&progress.tail, cells, true, |row| tail_rows.push(row));
        let total = tail_rows.len();
        let show_slice: &[String] = if total > MAX_BASH_PREVIEW_LINES + 1 {
            &tail_rows[total - MAX_BASH_PREVIEW_LINES..]
        } else {
            &tail_rows
        };
        let hidden_earlier = total.saturating_sub(show_slice.len());
        let text_style = Style::default().fg(theme::ai_text());
        for (idx, row) in show_slice.iter().enumerate() {
            lines.push(styled_output_row(row.clone(), text_style, cells, idx == 0));
        }
        if hidden_earlier > 0 {
            lines.push(super::super::truncate_line_with_ellipsis_to_width(
                &Line::styled(
                    format!("    … +{hidden_earlier} earlier lines"),
                    Style::default().fg(dim_color()),
                ),
                cells,
            ));
        }
    }
    if centered {
        super::super::left_pad_lines_to_block_width(&mut lines, width, block);
    }
    lines
}

fn styled_output_row(text: String, style: Style, width: usize, first: bool) -> Line<'static> {
    let line = if first {
        Line::from(vec![
            Span::styled("  ⎿ ", Style::default().fg(dim_color())),
            Span::styled(text, style),
        ])
    } else {
        Line::from(vec![Span::raw("    "), Span::styled(text, style)])
    };
    super::super::truncate_line_with_ellipsis_to_width(&line, width)
}

/// Extract a trailing non-zero exit code emitted by the runner (`\n\nExit code: N`).
fn bash_exit_code(tool: &ToolCall, output: &str) -> Option<i32> {
    let output = retained_tool_output(tool, output);
    let (_, code) = output.trim_end().rsplit_once("\n\nExit code: ")?;
    match code.trim().parse::<i32>() {
        Ok(c) if c != 0 => Some(c),
        _ => None,
    }
}

/// Render Bash output for default main chat following `rayu-cli`'s exact
/// `OutputLine` / `terminal.ts` truncation UX:
/// - 0 lines → `  ⎿ (No output)` (or failure diagnostic in `error_color`)
/// - 1..=4 lines (collapsed) → show ALL lines (never fold a single `+1 line`)
/// - 5+ lines (collapsed) → show first 3 lines + clickable `… +N lines (click to expand · ctrl+o)`
/// - expanded inline → show full command (if multiline/truncated) + up to 500
///   lines of wrapped output + clickable `▾ collapse`
pub(in crate::tui::ui) fn bash_preview_output_rows(
    tool: &ToolCall,
    raw_output: &str,
    width: usize,
    failed: bool,
    tool_key: Option<&str>,
    expanded: bool,
) -> RenderedBashOutput {
    let mut out = RenderedBashOutput::default();
    if width <= 4 {
        return out;
    }

    let body = bash_result_output(tool, raw_output);
    // Store only the rows we might actually display (`MAX_BASH_PREVIEW_LINES + 1`
    // collapsed, `MAX_INLINE_EXPANDED_BASH_LINES` expanded) while counting total
    // wrapped lines in O(1) memory so huge command outputs never spike heap use.
    let store_cap = if expanded {
        MAX_INLINE_EXPANDED_BASH_LINES
    } else {
        MAX_BASH_PREVIEW_LINES + 1
    };
    let mut wrapped = Vec::with_capacity(store_cap.min(16));
    let mut total = 0usize;
    for_each_output_row(body, width, true, |row| {
        if wrapped.len() < store_cap {
            wrapped.push(row);
        }
        total += 1;
    });

    let text_style = if failed {
        Style::default().fg(theme::error_color())
    } else {
        Style::default().fg(theme::ai_text())
    };
    let dim_st = Style::default().fg(dim_color());

    let raw_cmd = tool
        .input
        .get("command")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("")
        .trim();
    let cmd_needs_inline_expand =
        raw_cmd.contains('\n') || raw_cmd.width() > width.saturating_sub(14);

    if expanded && cmd_needs_inline_expand && !raw_cmd.is_empty() {
        let mut cmd_rows = Vec::new();
        for_each_output_row(raw_cmd, width, false, |row| cmd_rows.push(row));
        for (idx, row) in cmd_rows.into_iter().enumerate() {
            let prefix = if idx == 0 { "  $ " } else { "    " };
            let line = Line::from(vec![
                Span::styled(prefix, dim_st),
                Span::styled(row, dim_st),
            ]);
            out.lines
                .push(super::super::truncate_line_with_ellipsis_to_width(
                    &line, width,
                ));
        }
    }

    if wrapped.is_empty() {
        if failed {
            let clean = crate::message::strip_ansi_escape_sequences(raw_output);
            let reason = parse_tool_failure(&clean)
                .map(|f| f.reason)
                .filter(|r| !r.trim().is_empty())
                .unwrap_or_else(|| {
                    bash_exit_code(tool, raw_output)
                        .map(|c| format!("Exit code {c}"))
                        .unwrap_or_else(|| "Command failed".to_string())
                });
            let reason = reason.split_whitespace().collect::<Vec<_>>().join(" ");
            out.lines
                .push(styled_output_row(reason, text_style, width, true));
        } else {
            out.lines.push(tool_response("(No output)", width));
        }
        if expanded
            && cmd_needs_inline_expand
            && let Some(key) = tool_key
        {
            let toggle_line = out.lines.len();
            let label = "▾ collapse";
            let label_w = label.width();
            out.lines
                .push(super::super::truncate_line_with_ellipsis_to_width(
                    &Line::from(vec![
                        Span::raw("    "),
                        Span::styled(label, Style::default().fg(theme::accent_color())),
                    ]),
                    width,
                ));
            out.toggle = Some(PreparedToolToggle {
                abs_line: toggle_line,
                col_start: 4,
                col_width: label_w.min(width.saturating_sub(4)),
                tool_key: key.to_string(),
            });
        }
        return out;
    }

    if !expanded {
        let show_count = if total > MAX_BASH_PREVIEW_LINES + 1 {
            MAX_BASH_PREVIEW_LINES
        } else {
            total
        };
        for (idx, row) in wrapped.iter().take(show_count).enumerate() {
            out.lines
                .push(styled_output_row(row.clone(), text_style, width, idx == 0));
        }
        if total > show_count {
            let hidden = total - show_count;
            let toggle_line = out.lines.len();
            let prefix = format!("… +{hidden} lines ");
            let action = if tool_key.is_some() {
                "(click to expand · ctrl+o)"
            } else {
                "(ctrl+o to expand)"
            };
            let full = format!("{prefix}{action}");
            let budget = width.saturating_sub(4);
            let line = if full.width() <= budget {
                Line::from(vec![
                    Span::raw("    "),
                    Span::styled(prefix, dim_st),
                    Span::styled(action, Style::default().fg(theme::accent_color())),
                ])
            } else {
                super::super::truncate_line_with_ellipsis_to_width(
                    &Line::from(vec![Span::raw("    "), Span::styled(full, dim_st)]),
                    width,
                )
            };
            let hit_w = line.width().saturating_sub(4);
            out.lines.push(line);
            if let Some(key) = tool_key
                && hit_w > 0
            {
                out.toggle = Some(PreparedToolToggle {
                    abs_line: toggle_line,
                    col_start: 4,
                    col_width: hit_w,
                    tool_key: key.to_string(),
                });
            }
        }
    } else {
        let show_count = total.min(MAX_INLINE_EXPANDED_BASH_LINES);
        for (idx, row) in wrapped.iter().take(show_count).enumerate() {
            out.lines
                .push(styled_output_row(row.clone(), text_style, width, idx == 0));
        }
        if total > show_count {
            let extra = total - show_count;
            out.lines
                .push(super::super::truncate_line_with_ellipsis_to_width(
                    &Line::styled(
                        format!("    … +{extra} more lines (press ctrl+o for full transcript)"),
                        dim_st,
                    ),
                    width,
                ));
        }
        if (total > MAX_BASH_PREVIEW_LINES + 1 || cmd_needs_inline_expand)
            && let Some(key) = tool_key
        {
            let toggle_line = out.lines.len();
            let label = "▾ collapse";
            let label_w = label.width();
            out.lines
                .push(super::super::truncate_line_with_ellipsis_to_width(
                    &Line::from(vec![
                        Span::raw("    "),
                        Span::styled(label, Style::default().fg(theme::accent_color())),
                    ]),
                    width,
                ));
            out.toggle = Some(PreparedToolToggle {
                abs_line: toggle_line,
                col_start: 4,
                col_width: label_w.min(width.saturating_sub(4)),
                tool_key: key.to_string(),
            });
        }
    }

    if failed && let Some(code) = bash_exit_code(tool, raw_output) {
        out.lines
            .push(super::super::truncate_line_with_ellipsis_to_width(
                &Line::from(vec![
                    Span::raw("    "),
                    Span::styled(
                        format!("Exit code {code}"),
                        Style::default().fg(theme::error_color()),
                    ),
                ]),
                width,
            ));
    }

    out
}

pub(in crate::tui::ui) fn live_tool_output_rows(output: &str, width: usize) -> Vec<Line<'static>> {
    let mut rows = Vec::new();
    for_each_output_row(output, width, true, |row| {
        rows.push(output_row(row, width, rows.is_empty()));
    });
    rows
}

fn output_row(text: String, width: usize, first: bool) -> Line<'static> {
    if first {
        tool_response(text, width)
    } else {
        Line::styled(format!("    {text}"), Style::default().fg(dim_color()))
    }
}

fn overflow_row(hidden: usize, width: usize) -> Line<'static> {
    super::super::truncate_line_with_ellipsis_to_width(
        &Line::styled(
            format!("    … +{hidden} lines"),
            Style::default().fg(dim_color()),
        ),
        width,
    )
}

pub(in crate::tui::ui) fn output_rows(
    output: &str,
    width: usize,
    limit: Option<usize>,
) -> Vec<Line<'static>> {
    let mut rows = Vec::new();
    let mut total = 0usize;
    for_each_output_row(output, width, false, |row| {
        if limit.is_none_or(|cap| total < cap) {
            rows.push(output_row(row, width, total == 0));
        }
        total += 1;
    });
    if let Some(cap) = limit
        && total > cap
    {
        rows.push(overflow_row(total - cap, width));
    }
    rows
}

fn for_each_output_row(
    output: &str,
    width: usize,
    carriage_return_updates: bool,
    mut append: impl FnMut(String),
) {
    use unicode_segmentation::UnicodeSegmentation;

    if width <= 4 {
        return;
    }
    let clean = crate::message::strip_ansi_escape_sequences(output);
    let cells = width - 4;
    for raw in clean.trim_end().lines() {
        let raw = if carriage_return_updates {
            raw.trim_end_matches('\r')
                .rsplit('\r')
                .next()
                .unwrap_or_default()
        } else {
            raw
        };
        let mut row = String::new();
        let mut used = 0usize;
        for grapheme in raw.graphemes(true) {
            let grapheme = if grapheme == "\t" { "    " } else { grapheme };
            if grapheme.chars().any(char::is_control) {
                continue;
            }
            let span = grapheme.width();
            if span > cells {
                continue;
            }
            if used + span > cells {
                append(std::mem::take(&mut row));
                used = 0;
            }
            row.push_str(grapheme);
            used += span;
        }
        append(row);
    }
}

pub(in crate::tui::ui) fn outcome_color(failed: bool, partial: bool) -> Color {
    match (failed, partial) {
        (true, _) => theme::error_color(),
        (_, true) => theme::warning_color(),
        _ => theme::success_color(),
    }
}

pub(in crate::tui::ui) fn is_shell_tool(tool: &ToolCall) -> bool {
    matches!(tool.name.as_str(), "bash" | "Bash" | "shell")
}

fn runs_in_background(tool: &ToolCall) -> bool {
    tool.input
        .get("run_in_background")
        .and_then(serde_json::Value::as_bool)
        == Some(true)
}

pub(in crate::tui::ui) fn retained_tool_output<'a>(tool: &ToolCall, output: &'a str) -> &'a str {
    // The remote transcript tags the first line with the tool name. The
    // inline header already identifies the call.
    output
        .strip_prefix('[')
        .and_then(|text| text.strip_prefix(&tool.name))
        .and_then(|text| text.strip_prefix("] "))
        .unwrap_or(output)
}

pub(in crate::tui::ui) fn bash_result_output<'a>(tool: &ToolCall, output: &'a str) -> &'a str {
    let output = retained_tool_output(tool, output);
    if output.trim() == "Command completed successfully (no output)" {
        return "";
    }
    // The runner appends this status to the captured bytes. The failure row
    // shows the diagnostic separately from the output preview.
    if let Some((body, code)) = output.trim_end().rsplit_once("\n\nExit code: ")
        && code.parse::<i32>().is_ok_and(|code| code != 0)
    {
        return body;
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pending_bash_shows_command_and_live_tail_in_main_chat() {
        let tool = ToolCall {
            id: "shell".into(),
            name: "bash".into(),
            intent: Some("Check the fixture".into()),
            input: serde_json::json!({"command": "printf example", "timeout": 90000}),
            ..Default::default()
        };
        let mut message = DisplayMessage::tool("Running…", tool);
        message.role = crate::tui::core::PENDING_TOOL_ROLE.into();
        let progress = crate::protocol::BashProgress {
            call_id: "shell".into(),
            elapsed_ms: 800,
            output_bytes: 13,
            tail: "fixture output".into(),
        };
        let compact = pending_tool_lines(&message, 80, Some(&progress), false);
        assert_eq!(compact.len(), 2);
        assert!(compact[0].to_string().contains("Bash(printf example)"));
        assert!(compact[1].to_string().contains("fixture output"));
        let details = pending_tool_lines(&message, 80, Some(&progress), true)
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            details.contains("printf example") && details.contains("fixture output"),
            "{details}"
        );
        assert!(
            !details.contains("Arguments") && !details.contains("90000"),
            "{details}"
        );
    }

    #[test]
    fn bash_preview_follows_three_line_plus_one_no_fold_rule() {
        let tool = ToolCall {
            id: "bash-1".into(),
            name: "bash".into(),
            input: serde_json::json!({"command": "cargo test"}),
            ..Default::default()
        };

        // Empty output -> (No output)
        let empty = bash_preview_output_rows(&tool, "", 80, false, Some("bash-1"), false);
        assert_eq!(empty.lines.len(), 1);
        assert!(empty.lines[0].to_string().contains("(No output)"));
        assert!(empty.toggle.is_none());

        // 4 lines -> show all 4 directly, never fold "+1 line"
        let four =
            bash_preview_output_rows(&tool, "l1\nl2\nl3\nl4", 80, false, Some("bash-1"), false);
        assert_eq!(four.lines.len(), 4);
        assert!(four.lines[3].to_string().contains("l4"));
        assert!(four.toggle.is_none());

        // 5 lines -> show 3 lines + clickable fold row "+2 lines"
        let five = bash_preview_output_rows(
            &tool,
            "l1\nl2\nl3\nl4\nl5",
            80,
            false,
            Some("bash-1"),
            false,
        );
        assert_eq!(five.lines.len(), 4);
        assert!(five.lines[2].to_string().contains("l3"));
        assert!(five.lines[3].to_string().contains("+2 lines"));
        let toggle = five
            .toggle
            .expect("5-line bash output should be expandable");
        assert_eq!(toggle.abs_line, 3);
        assert_eq!(toggle.tool_key, "bash-1");

        // Expanded -> all 5 lines + clickable collapse row
        let expanded =
            bash_preview_output_rows(&tool, "l1\nl2\nl3\nl4\nl5", 80, false, Some("bash-1"), true);
        assert_eq!(expanded.lines.len(), 6);
        assert!(expanded.lines[4].to_string().contains("l5"));
        assert!(expanded.lines[5].to_string().contains("collapse"));
        assert_eq!(expanded.toggle.unwrap().abs_line, 5);
    }

    #[test]
    fn live_tool_output_keeps_full_tail_and_replaces_carriage_return_updates() {
        let output = "old row\nsecond old row\n  indented 界\n10%\r\x1b[31m90%\x1b[0m\r\nfinished";
        let rows: Vec<_> = live_tool_output_rows(output, 50)
            .iter()
            .map(ToString::to_string)
            .collect();
        assert_eq!(
            rows,
            [
                "  ⎿ old row",
                "    second old row",
                "      indented 界",
                "    90%",
                "    finished"
            ]
        );
    }

    #[test]
    fn bash_preview_excludes_runner_exit_status() {
        let tool = ToolCall {
            name: "bash".into(),
            ..ToolCall::default()
        };
        let output = "[bash] warning line\nactual diagnostic\n\nExit code: 7";
        assert_eq!(
            bash_result_output(&tool, output),
            "warning line\nactual diagnostic"
        );
        assert!(
            bash_result_output(&tool, "[bash] Command completed successfully (no output)")
                .is_empty()
        );
    }

    #[test]
    fn bash_live_metrics_fit_below_the_header_in_a_short_terminal() {
        let usage = Line::from(live_tool_usage(
            std::time::Duration::from_millis(845),
            Some(92),
        ));
        let fitted = compact_tool_usage(usage, 14);
        assert_eq!(fitted.to_string(), "800ms ~23 tok");
        assert!(fitted.width() <= 14);
    }
}
