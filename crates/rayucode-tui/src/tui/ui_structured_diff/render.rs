use super::*;

/// Split styled spans into display-cell chunks of at most `max_width` cells.
/// Keeps every output visual row strictly `<= max_width` display cells.
pub(crate) fn wrap_spans_to_cell_width(
    spans: &[Span<'static>],
    max_width: usize,
) -> Vec<Vec<Span<'static>>> {
    if max_width == 0 {
        return vec![Vec::new()];
    }
    if spans.is_empty() {
        return vec![Vec::new()];
    }

    let mut rows: Vec<Vec<Span<'static>>> = Vec::new();
    let mut current: Vec<Span<'static>> = Vec::new();
    let mut current_width = 0usize;

    for span in spans {
        let style = span.style;
        let mut buf = String::new();
        for ch in span.content.chars() {
            // Expand tabs cleanly to 4 spaces so cell width is deterministic.
            if ch == '\t' {
                for _ in 0..4 {
                    if current_width + 1 > max_width && current_width > 0 {
                        if !buf.is_empty() {
                            current.push(Span::styled(std::mem::take(&mut buf), style));
                        }
                        rows.push(std::mem::take(&mut current));
                        current_width = 0;
                    }
                    buf.push(' ');
                    current_width += 1;
                }
                continue;
            }
            let ch_w = UnicodeWidthChar::width(ch).unwrap_or(0);
            if current_width + ch_w > max_width && current_width > 0 {
                if !buf.is_empty() {
                    current.push(Span::styled(std::mem::take(&mut buf), style));
                }
                rows.push(std::mem::take(&mut current));
                current_width = 0;
            }
            buf.push(ch);
            current_width += ch_w;
        }
        if !buf.is_empty() {
            current.push(Span::styled(buf, style));
        }
    }

    if !current.is_empty() || rows.is_empty() {
        rows.push(current);
    }

    rows
}

/// Exact number of visual rows `wrap_spans_to_cell_width` will emit for `text`
/// at `max_width` display cells (expanding `\t` to 4 spaces).
pub(crate) fn wrapped_cell_row_count(text: &str, max_width: usize) -> usize {
    if max_width == 0 || text.is_empty() {
        return 1;
    }
    let mut rows = 1usize;
    let mut current_width = 0usize;
    for ch in text.chars() {
        if ch == '\t' {
            for _ in 0..4 {
                if current_width + 1 > max_width && current_width > 0 {
                    rows += 1;
                    current_width = 0;
                }
                current_width += 1;
            }
            continue;
        }
        let ch_w = UnicodeWidthChar::width(ch).unwrap_or(0);
        if current_width + ch_w > max_width && current_width > 0 {
            rows += 1;
            current_width = 0;
        }
        current_width += ch_w;
    }
    rows
}

fn spans_width(spans: &[Span<'_>]) -> usize {
    spans
        .iter()
        .map(|s| UnicodeWidthStr::width(s.content.as_ref()))
        .sum()
}

/// Pad a span list with background-colored spaces up to `target_width` cells.
pub(crate) fn pad_spans_with_bg(spans: &mut Vec<Span<'static>>, target_width: usize, bg: Color) {
    let used = spans_width(spans);
    if used < target_width {
        spans.push(Span::styled(
            " ".repeat(target_width - used),
            Style::default().bg(bg),
        ));
    }
}

fn expand_span_tabs(spans: Vec<Span<'static>>) -> Vec<Span<'static>> {
    spans
        .into_iter()
        .map(|span| {
            if span.content.contains('\t') {
                Span::styled(span.content.replace('\t', "    "), span.style)
            } else {
                span
            }
        })
        .collect()
}

/// Render unified hunk rows (for File Review Overlay and File Changes Card)
/// with stateful VS Code syntax highlighting, theme row backgrounds, and
/// word-level diff highlights.
pub(crate) fn render_hunk_lines(
    rows: &[StructuredDiffRow],
    file_ext: Option<&str>,
    dual_gutter: bool,
    fill_width: Option<usize>,
) -> Vec<Line<'static>> {
    if rows.is_empty() {
        return Vec::new();
    }

    let max_line = rows
        .iter()
        .filter_map(|r| r.old_line.max(r.new_line))
        .max()
        .unwrap_or(1);
    let num_w = max_line.to_string().len().max(3);
    let blank_num = " ".repeat(num_w);

    let highlighted = highlight_structured_rows(rows, file_ext);
    let word_diffs = compute_word_diff_map(rows);
    let mut out = Vec::with_capacity(rows.len());

    for ((row, hl_spans), word_ranges) in rows.iter().zip(highlighted).zip(word_diffs) {
        match row.kind {
            StructuredDiffRowKind::HunkHeader => {
                out.push(Line::from(Span::styled(
                    row.content.clone(),
                    Style::default()
                        .fg(file_link_color())
                        .add_modifier(Modifier::BOLD),
                )));
            }
            StructuredDiffRowKind::Context => {
                let prefix = if dual_gutter {
                    let o = row
                        .old_line
                        .map(|n| format!("{n:>num_w$}"))
                        .unwrap_or_else(|| blank_num.clone());
                    let n = row
                        .new_line
                        .map(|n| format!("{n:>num_w$}"))
                        .unwrap_or_else(|| blank_num.clone());
                    format!("{o} {n} │  ")
                } else {
                    "  ".to_string()
                };
                let mut spans = vec![Span::styled(prefix, Style::default().fg(dim_color()))];
                spans.extend(expand_span_tabs(hl_spans));
                out.push(Line::from(spans));
            }
            StructuredDiffRowKind::Add | StructuredDiffRowKind::Del => {
                let (bg, word_bg, sign_color, prefix) = if row.kind == StructuredDiffRowKind::Add {
                    let p = if dual_gutter {
                        let n = row
                            .new_line
                            .map(|n| format!("{n:>num_w$}"))
                            .unwrap_or_else(|| blank_num.clone());
                        format!("{blank_num} {n} │+ ")
                    } else {
                        "+ ".to_string()
                    };
                    (diff_added_bg(), diff_added_word_bg(), success_color(), p)
                } else {
                    let p = if dual_gutter {
                        let o = row
                            .old_line
                            .map(|n| format!("{n:>num_w$}"))
                            .unwrap_or_else(|| blank_num.clone());
                        format!("{o} {blank_num} │- ")
                    } else {
                        "- ".to_string()
                    };
                    (diff_removed_bg(), diff_removed_word_bg(), error_color(), p)
                };
                let gutter_fg = ensure_contrast_on_bg(sign_color, bg, 4.5);
                let mut spans = vec![Span::styled(
                    prefix,
                    Style::default().fg(gutter_fg).bg(bg).bold(),
                )];
                spans.extend(expand_span_tabs(apply_diff_styling_to_spans(
                    hl_spans,
                    Some(bg),
                    Some(word_bg),
                    &word_ranges,
                )));
                if let Some(target_w) = fill_width {
                    pad_spans_with_bg(&mut spans, target_w, bg);
                }
                out.push(Line::from(spans));
            }
        }
    }

    out
}

/// Render a framed inline structured diff card for main chat and `Ctrl+O`.
///
/// Emits:
/// - `  ╭─ <clickable file path> · +A -D`
/// - Context + Del + Add lines with aligned line numbers, VS Code syntax
///   colors, full-width theme row backgrounds, word-level diff highlights, and
///   wrapped continuation rows (`  │    ↪ `) that stay strictly within
///   `row_width` display cells.
/// - Clickable `… +N more lines (click to expand · ctrl+o)` or `▾ collapse diff`
///   row when foldable and `tool_key` is provided.
/// - `  ╰─`
#[allow(clippy::too_many_arguments)]
pub(crate) fn render_inline_structured_diff(
    rows: &[StructuredDiffRow],
    default_file_path: Option<&str>,
    row_width: usize,
    indent: &str,
    fold_limit: Option<usize>,
    tool_key: Option<&str>,
    is_expanded: bool,
) -> RenderedInlineDiff {
    if rows.is_empty() || row_width < 12 {
        return RenderedInlineDiff::default();
    }

    let width = row_width;
    let border_st = Style::default().fg(border_color());
    let dim_st = Style::default().fg(dim_color());
    let add_fg = success_color();
    let del_fg = error_color();

    let default_ext =
        default_file_path.and_then(|p| Path::new(p).extension().and_then(|e| e.to_str()));

    let total_rows = rows.len();
    let (visible_count, hidden_count, hit_safety_cap) = if let Some(limit) = fold_limit {
        if total_rows > limit + 1 {
            (limit, total_rows - limit, false)
        } else {
            (total_rows, 0, false)
        }
    } else if is_expanded && total_rows > MAX_EXPANDED_INLINE_DIFF_LINES {
        (
            MAX_EXPANDED_INLINE_DIFF_LINES,
            total_rows - MAX_EXPANDED_INLINE_DIFF_LINES,
            true,
        )
    } else {
        (total_rows, 0, false)
    };

    let visible_rows = &rows[..visible_count];

    // Compute counts per file across ALL rows so header stats are always exact.
    let total_adds = rows
        .iter()
        .filter(|r| r.kind == StructuredDiffRowKind::Add)
        .count();
    let total_dels = rows
        .iter()
        .filter(|r| r.kind == StructuredDiffRowKind::Del)
        .count();

    let max_line_num = visible_rows
        .iter()
        .filter_map(|r| r.new_line.or(r.old_line))
        .max()
        .unwrap_or(1);
    let has_any_line_num = visible_rows
        .iter()
        .any(|r| r.new_line.is_some() || r.old_line.is_some());
    let num_w = if has_any_line_num {
        max_line_num.to_string().len().max(2)
    } else {
        0
    };

    let highlighted = highlight_structured_rows(visible_rows, default_ext);
    let word_diffs = compute_word_diff_map(visible_rows);

    let mut out = RenderedInlineDiff::default();

    // Helper to emit a `╭─ path · +A -D` (or `├─ path`) header with clickable path link.
    let emit_file_header = |out: &mut RenderedInlineDiff,
                            corner: &str,
                            path: &str,
                            counts: Option<(usize, usize)>,
                            target_line: Option<usize>| {
        let line_idx = out.lines.len();
        let prefix = format!("{indent}{corner}─ ");
        let prefix_w = UnicodeWidthStr::width(prefix.as_str());
        let suffix = counts.map_or_else(String::new, |(a, d)| format!(" · +{a} -{d}"));
        let suffix_w = UnicodeWidthStr::width(suffix.as_str());
        // Drop the `+A -D` stats suffix when the pane is too narrow to keep a
        // readable filename segment without exceeding `width`.
        let show_counts = counts.filter(|_| prefix_w + suffix_w + 6 <= width);
        let used_suffix_w = if show_counts.is_some() { suffix_w } else { 0 };
        let path_budget = width.saturating_sub(prefix_w + used_suffix_w).max(1);
        let display_path = left_truncate_path(path, path_budget);
        let path_w = UnicodeWidthStr::width(display_path.as_str());

        let mut spans = vec![
            Span::styled(prefix, border_st),
            Span::styled(
                display_path,
                Style::default()
                    .fg(file_link_color())
                    .add_modifier(Modifier::UNDERLINED),
            ),
        ];
        if let Some((a, d)) = show_counts {
            spans.push(Span::styled(" · ", dim_st));
            spans.push(Span::styled(format!("+{a}"), Style::default().fg(add_fg)));
            spans.push(Span::styled(" ", dim_st));
            spans.push(Span::styled(format!("-{d}"), Style::default().fg(del_fg)));
        }

        out.file_links.push(PreparedFileLink {
            abs_line: line_idx,
            col_start: prefix_w,
            col_width: path_w,
            path: path.to_string(),
            line_number: target_line,
        });
        out.lines.push(Line::from(spans).left_aligned());
    };

    // Determine initial header path and first changed line number.
    let first_path = visible_rows
        .iter()
        .find_map(|r| r.file_path.as_deref())
        .or(default_file_path);
    let first_changed_line = rows
        .iter()
        .find(|r| {
            matches!(
                r.kind,
                StructuredDiffRowKind::Add | StructuredDiffRowKind::Del
            )
        })
        .and_then(|r| r.new_line.or(r.old_line));

    let has_multiple_files = {
        let mut unique = None;
        let mut multi = false;
        for r in rows {
            if let Some(p) = r.file_path.as_deref() {
                match unique {
                    None => unique = Some(p),
                    Some(prev) if prev != p => {
                        multi = true;
                        break;
                    }
                    _ => {}
                }
            }
        }
        multi
    };

    if let Some(path) = first_path {
        let counts = if has_multiple_files {
            None
        } else {
            Some((total_adds, total_dels))
        };
        emit_file_header(&mut out, "╭", path, counts, first_changed_line);
    } else {
        out.lines.push(
            Line::from(vec![
                Span::styled(format!("{indent}╭─ "), border_st),
                Span::styled(format!("+{total_adds}"), Style::default().fg(add_fg)),
                Span::styled(" ", dim_st),
                Span::styled(format!("-{total_dels}"), Style::default().fg(del_fg)),
            ])
            .left_aligned(),
        );
    }

    let mut active_file = first_path.map(str::to_string);

    // Gutter geometry: `{indent}│ ` + optional `{num:>num_w} ` + `{sign} `
    let rail_prefix = format!("{indent}│ ");
    let rail_w = UnicodeWidthStr::width(rail_prefix.as_str());
    let inner_gutter_w = if num_w > 0 { num_w + 1 + 2 } else { 2 }; // `{num} + ` or `+ `
    let content_budget = width.saturating_sub(rail_w + inner_gutter_w).max(1);

    for ((row, hl_spans), word_ranges) in visible_rows.iter().zip(highlighted).zip(word_diffs) {
        // Emit mid-card file divider when a multi-file patch switches files.
        if let Some(row_path) = row.file_path.as_deref()
            && active_file.as_deref() != Some(row_path)
        {
            emit_file_header(&mut out, "├", row_path, None, row.new_line.or(row.old_line));
            active_file = Some(row_path.to_string());
        }

        match row.kind {
            StructuredDiffRowKind::HunkHeader => {
                let hdr = right_truncate_cells(&row.content, content_budget);
                let pad = if num_w > 0 {
                    format!("{:>num_w$}   ", "·")
                } else {
                    "  ".to_string()
                };
                out.lines.push(
                    Line::from(vec![
                        Span::styled(rail_prefix.clone(), border_st),
                        Span::styled(pad, dim_st),
                        Span::styled(hdr, dim_st),
                    ])
                    .left_aligned(),
                );
            }
            StructuredDiffRowKind::Context
            | StructuredDiffRowKind::Add
            | StructuredDiffRowKind::Del => {
                let (row_bg, word_bg, sign, sign_fg) = match row.kind {
                    StructuredDiffRowKind::Add => (
                        Some(diff_added_bg()),
                        Some(diff_added_word_bg()),
                        "+",
                        add_fg,
                    ),
                    StructuredDiffRowKind::Del => (
                        Some(diff_removed_bg()),
                        Some(diff_removed_word_bg()),
                        "-",
                        del_fg,
                    ),
                    StructuredDiffRowKind::Context => (None, None, " ", dim_color()),
                    StructuredDiffRowKind::HunkHeader => unreachable!(),
                };

                let styled_code =
                    apply_diff_styling_to_spans(hl_spans, row_bg, word_bg, &word_ranges);
                let wrapped = wrap_spans_to_cell_width(&styled_code, content_budget);
                let line_num = match row.kind {
                    StructuredDiffRowKind::Del => row.old_line.or(row.new_line),
                    _ => row.new_line.or(row.old_line),
                };

                for (wrap_idx, chunk) in wrapped.into_iter().enumerate() {
                    let mut spans = vec![Span::styled(rail_prefix.clone(), border_st)];
                    let (num_str, marker) = if wrap_idx == 0 {
                        let ns = if num_w > 0 {
                            line_num
                                .map(|n| format!("{n:>num_w$} "))
                                .unwrap_or_else(|| " ".repeat(num_w + 1))
                        } else {
                            String::new()
                        };
                        (ns, format!("{sign} "))
                    } else {
                        let ns = if num_w > 0 {
                            " ".repeat(num_w + 1)
                        } else {
                            String::new()
                        };
                        (ns, "↪ ".to_string())
                    };

                    if let Some(bg) = row_bg {
                        if !num_str.is_empty() {
                            let safe_num_fg = ensure_contrast_on_bg(dim_color(), bg, 3.2);
                            spans.push(Span::styled(
                                num_str,
                                Style::default().fg(safe_num_fg).bg(bg),
                            ));
                        }
                        let safe_sign_fg = ensure_contrast_on_bg(sign_fg, bg, 4.5);
                        let mut marker_style = Style::default().fg(safe_sign_fg).bg(bg);
                        if wrap_idx == 0 {
                            marker_style = marker_style.bold();
                        }
                        spans.push(Span::styled(marker, marker_style));
                        spans.extend(chunk);
                        pad_spans_with_bg(&mut spans, width, bg);
                    } else {
                        if !num_str.is_empty() {
                            spans.push(Span::styled(num_str, dim_st));
                        }
                        spans.push(Span::styled(marker, dim_st));
                        spans.extend(chunk);
                    }

                    out.lines.push(Line::from(spans).left_aligned());
                }
            }
        }
    }

    // Fold / expand / collapse footer control inside the card rail.
    let hint_budget = width.saturating_sub(rail_w).max(1);
    if hidden_count > 0 {
        let toggle_line = out.lines.len();
        if hit_safety_cap {
            let label = right_truncate_cells(
                &format!("… +{hidden_count} more lines (press ctrl+o for full transcript)"),
                hint_budget,
            );
            out.lines.push(
                Line::from(vec![
                    Span::styled(rail_prefix.clone(), border_st),
                    Span::styled(label, dim_st),
                ])
                .left_aligned(),
            );
        } else {
            let prefix_text = format!("… +{hidden_count} more lines ");
            let action_text = if tool_key.is_some() {
                "(click to expand · ctrl+o)"
            } else {
                "(ctrl+o to expand)"
            };
            let full_text =
                right_truncate_cells(&format!("{prefix_text}{action_text}"), hint_budget);
            let full_w = UnicodeWidthStr::width(full_text.as_str());

            let mut spans = vec![Span::styled(rail_prefix.clone(), border_st)];
            if full_text == format!("{prefix_text}{action_text}") {
                spans.push(Span::styled(prefix_text, dim_st));
                spans.push(Span::styled(
                    action_text,
                    Style::default().fg(theme::accent_color()),
                ));
            } else {
                spans.push(Span::styled(full_text, dim_st));
            }
            out.lines.push(Line::from(spans).left_aligned());

            if let Some(key) = tool_key {
                out.toggle = Some(PreparedToolToggle {
                    abs_line: toggle_line,
                    col_start: rail_w,
                    col_width: full_w,
                    tool_key: key.to_string(),
                });
            }
        }
    }

    if is_expanded
        && total_rows > MAX_INLINE_DIFF_LINES + 1
        && let Some(key) = tool_key
    {
        let toggle_line = out.lines.len();
        let label = right_truncate_cells("▾ collapse diff", hint_budget);
        let label_w = UnicodeWidthStr::width(label.as_str());
        out.lines.push(
            Line::from(vec![
                Span::styled(rail_prefix.clone(), border_st),
                Span::styled(label, Style::default().fg(theme::accent_color())),
            ])
            .left_aligned(),
        );
        out.toggle = Some(PreparedToolToggle {
            abs_line: toggle_line,
            col_start: rail_w,
            col_width: label_w,
            tool_key: key.to_string(),
        });
    }

    out.lines
        .push(Line::from(Span::styled(format!("{indent}╰─"), border_st)).left_aligned());

    out
}
