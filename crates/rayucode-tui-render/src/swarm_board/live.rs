//! The chosen agent at work: its tasks, what it writes and which tools it runs.

use super::{
    AgentState, SwarmBoardLayout, put_rule, put_sentence, quiet, strong, take_top, wrap_words,
};
use crate::activity_dashboard::put_clamped_line;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::prelude::{Line, Modifier, Span, Style};
use rayucode_tui_style::theme::{accent_color, ai_text, pending_color, warning_color};

/// What is shown of one agent.
#[derive(Debug, Clone, Default)]
pub struct LiveView<'a> {
    pub name: String,
    pub animal: String,
    /// "reading README.md 11s · GPT-6.3 Astra · 58k of 1.0M tokens"
    pub facts: String,
    pub tasks: Vec<(AgentState, String)>,
    /// Its words and tools, one entry for each line.
    pub lines: &'a [String],
    pub follow: bool,
}

/// The tasks around the one that is worked on.
fn visible_tasks(tasks: &[(AgentState, String)], rows: usize) -> &[(AgentState, String)] {
    let open = |(state, _): &(AgentState, String)| *state != AgentState::Done;
    let current = tasks
        .iter()
        .position(|(state, _)| *state == AgentState::Working)
        .or_else(|| tasks.iter().position(open))
        .unwrap_or(tasks.len());
    let start = current
        .saturating_sub(1)
        .min(tasks.len().saturating_sub(rows));
    &tasks[start..tasks.len().min(start + rows)]
}

pub(super) fn draw(
    buf: &mut Buffer,
    mut area: Rect,
    live: &LiveView<'_>,
    scroll: usize,
    layout: &mut SwarmBoardLayout,
) {
    let title = take_top(&mut area, 1);
    let mut words = vec![quiet("Live · "), strong(live.name.clone())];
    if !live.animal.is_empty() {
        words.push(quiet(format!("  {}", live.animal)));
    }
    let (note, color) = if live.follow {
        ("following", accent_color())
    } else {
        ("paused", warning_color())
    };
    let note = Span::styled(note, Style::default().fg(color));
    put_rule(buf, title, words, vec![note]);

    let inset = if area.width > 20 { 2 } else { 0 };
    let mut area = Rect {
        x: area.x + inset,
        width: area.width.saturating_sub(inset * 2),
        ..area
    };
    let width = usize::from(area.width);
    if !live.facts.is_empty() && !area.is_empty() {
        let row = take_top(&mut area, 1);
        put_clamped_line(
            buf,
            row.x,
            row.y,
            Line::from(quiet(live.facts.clone())),
            width,
        );
    }
    let most = usize::from(area.height / 3);
    for (state, text) in visible_tasks(&live.tasks, most) {
        let row = take_top(&mut area, 1);
        let style = match state {
            AgentState::Working => Style::default().fg(ai_text()).add_modifier(Modifier::BOLD),
            AgentState::Done => Style::default().fg(pending_color()),
            _ => Style::default().fg(ai_text()),
        };
        let line = Line::from(vec![
            Span::styled(
                format!("{} ", state.glyph()),
                Style::default().fg(state.color()),
            ),
            Span::styled(text.clone(), style),
        ]);
        put_clamped_line(buf, row.x, row.y, line, width);
    }
    if !live.tasks.is_empty() && area.height > 3 {
        take_top(&mut area, 1);
    }

    layout.pane = area;
    layout.pane_rows = usize::from(area.height);
    if live.lines.is_empty() {
        put_sentence(buf, area, "Nothing yet. What it writes appears here.");
        return;
    }
    let lines = live.lines.iter().flat_map(|line| wrap_words(line, width));
    let lines: Vec<String> = lines.collect();
    layout.pane_lines = lines.len();
    let last = lines.len().saturating_sub(layout.pane_rows);
    let first = if live.follow { last } else { scroll.min(last) };
    for (y, line) in (area.y..area.bottom()).zip(lines.into_iter().skip(first)) {
        // Tools stand back behind the words of the agent.
        let color = if line.starts_with('⚙') {
            pending_color()
        } else {
            ai_text()
        };
        let line = Line::from(Span::styled(line, Style::default().fg(color)));
        put_clamped_line(buf, area.x, y, line, width);
    }
}
