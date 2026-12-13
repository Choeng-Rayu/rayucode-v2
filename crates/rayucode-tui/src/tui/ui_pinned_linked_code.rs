//! Syntax-highlighted source-code renderer for `linked-code:` pages in the
//! Right Side Panel, with soft line wrapping and exact visual-row `:line`
//! scroll calculation.

use super::super::*;
use crate::tui::ui_structured_diff::{
    pad_spans_with_bg, wrap_spans_to_cell_width, wrapped_cell_row_count,
};
use rayucode_tui_style::theme::{ensure_contrast_on_bg, selection_bg_color};

/// Compute the 0-based visual row index of 1-based `target_line` inside a
/// `linked-code:` Side Panel viewer wrapped to `inner_width` cells.
pub(crate) fn linked_code_visual_row_for_line(
    content: &str,
    inner_width: usize,
    target_line: usize,
) -> usize {
    let target_zero = target_line.saturating_sub(1);
    if target_zero == 0 {
        return 0;
    }
    let total_lines = content.lines().count().max(1);
    let num_w = total_lines.to_string().len().max(3);
    let gutter_w = 2 + num_w + 3; // `"▶ {num:>num_w$} │ "`
    let content_budget = inner_width.saturating_sub(gutter_w).max(1);
    let mut visual_row = 0usize;
    for line in content.lines().take(target_zero) {
        visual_row += wrapped_cell_row_count(line, content_budget);
    }
    visual_row
}

/// Render a linked source-code file for the Right Side Panel with stateful
/// VS Code syntax highlighting, aligned line numbers, soft wrapping for narrow
/// side panes, and target `:line` selection highlight (`▶ 42 │ ...`).
pub(super) fn render_linked_code_page_lines(
    page: &crate::side_panel::SidePanelPage,
    inner_width: usize,
    highlight_line: Option<usize>,
) -> Vec<Line<'static>> {
    let file_ext = std::path::Path::new(&page.file_path)
        .extension()
        .and_then(|e| e.to_str());
    let highlighted = markdown::highlight_code_lines(&page.content, file_ext);
    if highlighted.is_empty() {
        return vec![Line::from(Span::styled(
            "  (empty file)",
            Style::default().fg(dim_color()),
        ))];
    }

    let num_w = highlighted.len().to_string().len().max(3);
    let gutter_w = 2 + num_w + 3; // `"▶ {num:>num_w$} │ "`
    let content_budget = inner_width.saturating_sub(gutter_w).max(1);
    let blank_num = " ".repeat(num_w);
    let dim_st = Style::default().fg(dim_color());
    let sel_bg = selection_bg_color();
    let default_fg = Color::Rgb(212, 212, 212);

    let mut out = Vec::with_capacity(highlighted.len());
    for (idx, spans) in highlighted.into_iter().enumerate() {
        let line_num = idx + 1;
        let is_target = highlight_line == Some(line_num);
        let styled_code: Vec<Span<'static>> = if is_target {
            spans
                .into_iter()
                .map(|span| {
                    let fg =
                        ensure_contrast_on_bg(span.style.fg.unwrap_or(default_fg), sel_bg, 4.5);
                    Span::styled(span.content, span.style.fg(fg).bg(sel_bg))
                })
                .collect()
        } else {
            spans
        };
        let wrapped = wrap_spans_to_cell_width(&styled_code, content_budget);
        for (wrap_idx, chunk) in wrapped.into_iter().enumerate() {
            if is_target {
                let gutter_fg = ensure_contrast_on_bg(accent_color(), sel_bg, 4.5);
                let (gutter_text, gutter_style) = if wrap_idx == 0 {
                    (
                        format!("▶ {line_num:>num_w$} │ "),
                        Style::default().fg(gutter_fg).bg(sel_bg).bold(),
                    )
                } else {
                    (
                        format!("  {blank_num} ↪ "),
                        Style::default().fg(gutter_fg).bg(sel_bg),
                    )
                };
                let mut row_spans = vec![Span::styled(gutter_text, gutter_style)];
                row_spans.extend(chunk);
                pad_spans_with_bg(&mut row_spans, inner_width, sel_bg);
                out.push(Line::from(row_spans).left_aligned());
            } else {
                let gutter_text = if wrap_idx == 0 {
                    format!("  {line_num:>num_w$} │ ")
                } else {
                    format!("  {blank_num} ↪ ")
                };
                let mut row_spans = vec![Span::styled(gutter_text, dim_st)];
                row_spans.extend(chunk);
                out.push(Line::from(row_spans).left_aligned());
            }
        }
    }
    out
}
