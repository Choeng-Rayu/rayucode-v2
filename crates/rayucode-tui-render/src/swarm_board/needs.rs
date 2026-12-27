//! What waits for the user, answered right there with one key.

use super::{AgentState, key_spans, quiet, strong, wrap_words};
use crate::activity_dashboard::align_left_and_right;
use ratatui::prelude::{Line, Modifier, Span, Style};
use rayucode_tui_style::theme::{ai_text, error_color, warning_color};

/// Rows for the command or the error of the marked one.
const DETAIL_ROWS: usize = 3;

/// One thing that waits: a permission, a plan, or an agent in trouble.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Need {
    pub state: AgentState,
    pub who: String,
    /// "wants to run a command"
    pub what: String,
    /// The command, the error or the plan, one entry for each line.
    pub detail: Vec<String>,
    /// Why to look twice, such as "can delete files".
    pub warning: Option<String>,
    pub age: String,
    /// Keys and what they do.
    pub keys: Vec<(&'static str, &'static str)>,
}

/// The rows of all needs in at most `rows` rows: the marked one with its details
/// and keys, the others in one row each. With each row comes the index of the
/// need, and whether the cursor is on it.
pub(super) fn lines(
    needs: &[Need],
    marked: usize,
    on_cursor: bool,
    width: usize,
    rows: usize,
) -> Vec<(Line<'static>, usize, bool)> {
    let Some(last) = needs.len().checked_sub(1) else {
        return Vec::new();
    };
    let marked = marked.min(last);
    let detail_rows = rows.saturating_sub(3).clamp(1, DETAIL_ROWS);
    let open = open_lines(&needs[marked], width, detail_rows);
    // One row for each of the others, and one that says how many are missing.
    let closed = if last + open.len() <= rows {
        last
    } else {
        rows.saturating_sub(open.len() + 1)
    };
    // Those after the marked one come next. They get at least half of the room.
    let after = (last - marked).min(closed - closed / 2);
    let before = marked.min(closed - after);
    let after = (last - marked).min(closed - before);
    let (first, end) = (marked - before, marked + after + 1);

    let mut out = Vec::new();
    for (index, need) in needs.iter().enumerate().take(end).skip(first) {
        if index == marked {
            out.extend(open.iter().cloned().map(|line| (line, index, on_cursor)));
        } else {
            out.push((closed_line(need, width), index, false));
        }
    }
    let missing = needs.len() - (end - first);
    if missing > 0 {
        let line = Line::from(quiet(format!("   {missing} more")));
        if end < needs.len() {
            out.push((line, end, false));
        } else {
            out.insert(0, (line, first - 1, false));
        }
    }
    out.truncate(rows);
    out
}

fn title(need: &Need, marker: &'static str) -> Vec<Span<'static>> {
    let mut spans = vec![
        Span::styled(marker, Style::default().fg(warning_color())),
        Span::styled(
            format!("{} ", need.state.glyph()),
            Style::default().fg(need.state.color()),
        ),
        strong(need.who.clone()),
        Span::raw(" "),
        Span::styled(need.what.clone(), Style::default().fg(ai_text())),
    ];
    if let Some(warning) = &need.warning {
        spans.push(Span::styled(
            format!("  {warning}"),
            Style::default()
                .fg(error_color())
                .add_modifier(Modifier::BOLD),
        ));
    }
    spans
}

fn age(need: &Need) -> Line<'static> {
    Line::from(quiet(format!("{} ", need.age)))
}

fn closed_line(need: &Need, width: usize) -> Line<'static> {
    let mut spans = title(need, "   ");
    if let Some(detail) = need.detail.first() {
        spans.push(quiet(format!("  {detail}")));
    }
    align_left_and_right(Line::from(spans), age(need), width)
}

fn open_lines(need: &Need, width: usize, detail_rows: usize) -> Vec<Line<'static>> {
    let mut lines = vec![align_left_and_right(
        Line::from(title(need, " ▸ ")),
        age(need),
        width,
    )];
    let mut detail = need
        .detail
        .iter()
        .flat_map(|line| wrap_words(line, width.saturating_sub(7)))
        .peekable();
    for row in 1..=detail_rows {
        let Some(mut text) = detail.next() else {
            break;
        };
        if row == detail_rows && detail.peek().is_some() {
            text.push_str(" …");
        }
        lines.push(Line::from(vec![
            Span::raw("     "),
            Span::styled(text, Style::default().fg(ai_text())),
        ]));
    }
    let mut keys = vec![Span::raw("     ")];
    keys.extend(key_spans(&need.keys, "   ", width.saturating_sub(5)));
    lines.push(Line::from(keys));
    lines
}
