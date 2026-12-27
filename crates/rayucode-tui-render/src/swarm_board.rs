//! The swarm board: what the agents of a team need, say and do.
//!
//! Draws a [`SwarmBoardView`] and decides nothing: names, times and sentences
//! are ready to show, and Khmer is already packed into columns. Three parts
//! share one frame. `Board` has what waits for the user and what agents wrote to
//! each other, `Agents` one row for each agent, and `Graph` who started whom and
//! who waits for whom.

use std::sync::Arc;

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::prelude::{Color, Line, Modifier, Span, Style};
use ratatui::widgets::{Clear, Widget};
use rayucode_tui_style::theme::{
    accent_color, ai_text, border_color, error_color, info_color, pending_color,
    selection_bg_color, success_color, warning_color,
};
use unicode_width::UnicodeWidthStr;

use crate::activity_dashboard::{
    ActivityTab, DashboardInlinePrompt, align_left_and_right, put_clamped_line,
};
use crate::agent_activity::clamp_line_to_width;
use crate::dashboard_tabs::tab_row;
use crate::memory_tiles::split_by_display_width;
use crate::swarm_tally::SwarmTally;

mod agents;
mod graph;
mod live;
mod needs;
mod posts;
mod prompt;

pub(crate) use prompt::prompt_line;

pub use agents::AgentLine;
pub use graph::GraphNode;
pub use live::LiveView;
pub use needs::Need;
pub use posts::{PostLine, Reading};

/// From this width on, what is read stands beside the list and not below it.
const SIDE_BY_SIDE: u16 = 150;
/// Rows for the live view below the graph. With less there is none.
const LEAST_LIVE: u16 = 7;

/// What an agent is doing, as far as a person cares.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AgentState {
    Working,
    /// Asks for a permission or wants its plan accepted.
    NeedsYou,
    Stuck,
    Failed,
    /// Waits for another agent.
    Waiting,
    Done,
    Stopped,
    #[default]
    Idle,
    /// A task of the plan that no agent has started yet.
    Planned,
}

impl AgentState {
    pub fn glyph(self) -> &'static str {
        match self {
            Self::Working => "●",
            Self::NeedsYou => "◆",
            Self::Stuck => "▲",
            Self::Failed => "✗",
            Self::Waiting | Self::Idle => "○",
            Self::Done => "✓",
            Self::Stopped => "■",
            Self::Planned => "◌",
        }
    }

    pub fn color(self) -> Color {
        match self {
            Self::Working => accent_color(),
            Self::NeedsYou | Self::Stuck => warning_color(),
            Self::Failed => error_color(),
            Self::Done => success_color(),
            Self::Waiting | Self::Stopped | Self::Idle | Self::Planned => pending_color(),
        }
    }

    /// Color of the words next to the glyph. Only what needs a person stands out.
    fn text_color(self) -> Color {
        match self {
            Self::NeedsYou | Self::Stuck | Self::Failed => self.color(),
            Self::Working => ai_text(),
            _ => pending_color(),
        }
    }
}

/// Tasks of one agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Progress {
    pub done: u32,
    pub running: u32,
    pub total: u32,
}

impl Progress {
    /// `━━━───── 1/3`: thick for what is done or running. The rest is thin, so
    /// it can be told apart in every theme.
    fn spans(self, cells: usize) -> Vec<Span<'static>> {
        let (done, running) = self.parts(cells);
        let line = |symbol: &str, cells: usize, color: Color| {
            Span::styled(symbol.repeat(cells), Style::default().fg(color))
        };
        vec![
            line("━", done, success_color()),
            line("━", running, warning_color()),
            line("─", cells - done - running, border_color()),
            quiet(format!(" {}/{}", self.done, self.total)),
        ]
    }

    /// Cells for what is done and for what is running. Each has at least one, and
    /// only when everything is done nothing is left.
    fn parts(self, cells: usize) -> (usize, usize) {
        let total = self.total.max(1) as usize;
        let done = self.done.min(self.total) as usize;
        if done == total {
            return (cells, 0);
        }
        let done_cells = (done * cells / total).max(usize::from(done > 0));
        let done_cells = done_cells.min(cells.saturating_sub(1));
        if self.running == 0 {
            return (done_cells, 0);
        }
        let started = (done + self.running as usize).min(total);
        let end = (started * cells).div_ceil(total).max(done_cells + 1);
        (done_cells, end.min(cells) - done_cells)
    }

    fn width(self, cells: usize) -> usize {
        cells + format!(" {}/{}", self.done, self.total).width()
    }
}

/// What the cursor is on, as an index into the list of that kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BoardCursor {
    Need(usize),
    Post(usize),
    Agent(usize),
    Nothing,
}

/// Everything there is to draw.
pub struct SwarmBoardView<'a> {
    /// The project, and in brackets its branch.
    pub title: &'a str,
    /// Absent as long as there are no agents.
    pub tally: Option<SwarmTally>,
    pub tab: ActivityTab,
    pub tab_counts: [usize; 5],
    pub filter: &'a str,
    pub needs: &'a [Need],
    /// The one that the answer keys act on.
    pub marked_need: usize,
    pub cursor: BoardCursor,
    pub posts: &'a [PostLine],
    /// How many there are without the filter.
    pub posts_total: usize,
    pub follow: bool,
    pub reading: Option<Reading<'a>>,
    /// The text that is read, or the live view, fills the board.
    pub enlarged: bool,
    pub agents: &'a [AgentLine],
    /// Set when all agents use the same.
    pub same_model: Option<&'a str>,
    /// The nodes in the order of `agents`, followed by tasks without an agent.
    pub nodes: &'a [GraphNode],
    /// The first row of the list on the last frame.
    pub first: usize,
    /// The chosen agent at work.
    pub live: Option<LiveView<'a>>,
    /// First line of the text that is read or of the live view.
    pub scroll: usize,
    pub prompt: Option<&'a DashboardInlinePrompt>,
    /// What just happened, such as "Sent to Login page".
    pub notice: Option<&'a str>,
    pub keys: &'a [(&'a str, &'a str)],
}

/// Where things were drawn: for the mouse, and for keys that scroll by pages.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SwarmBoardLayout {
    pub tabs: Vec<(Rect, ActivityTab)>,
    pub needs: Vec<(Rect, usize)>,
    /// The list of posts or agents, one row each.
    pub list: Rect,
    /// What the first row of the list shows.
    pub first: usize,
    pub nodes: Vec<(Rect, usize)>,
    /// The text that is read, or the live view.
    pub pane: Rect,
    pub pane_lines: usize,
    pub pane_rows: usize,
}

fn quiet(text: impl Into<std::borrow::Cow<'static, str>>) -> Span<'static> {
    Span::styled(text, Style::default().fg(pending_color()))
}

fn strong(text: impl Into<std::borrow::Cow<'static, str>>) -> Span<'static> {
    Span::styled(
        text,
        Style::default().fg(ai_text()).add_modifier(Modifier::BOLD),
    )
}

/// `y allow once   n deny`
fn key_spans(keys: &[(&str, &str)], gap: &'static str, width: usize) -> Vec<Span<'static>> {
    let mut spans = Vec::new();
    let mut used = 0;
    for (index, (key, what)) in keys.iter().enumerate() {
        let gap = if index == 0 { "" } else { gap };
        let cells = gap.width() + key.width() + 1 + what.width();
        if used + cells > width {
            break;
        }
        used += cells;
        spans.push(Span::raw(gap));
        spans.push(Span::styled(
            key.to_string(),
            Style::default()
                .fg(info_color())
                .add_modifier(Modifier::BOLD),
        ));
        spans.push(quiet(format!(" {what}")));
    }
    spans
}

/// `── Posts · 12 ──────────────── following ──`
fn rule(title: Vec<Span<'static>>, note: Vec<Span<'static>>, width: usize) -> Line<'static> {
    let line = |cells: usize| {
        Span::styled(
            "─".repeat(cells),
            Style::default()
                .fg(border_color())
                .add_modifier(Modifier::DIM),
        )
    };
    let cells = |spans: &[Span<'_>]| -> usize { spans.iter().map(|s| s.content.width()).sum() };
    if title.is_empty() || width < 8 {
        return Line::from(line(width));
    }
    let title = clamp_line_to_width(Line::from(title), width - 6).spans;
    let title_width = cells(&title);
    let mut spans = vec![line(1), Span::raw(" ")];
    spans.extend(title);
    spans.push(Span::raw(" "));
    let rest = width - title_width - 3;
    let note_width = cells(&note);
    if note_width > 0 && note_width + 6 <= rest {
        spans.push(line(rest - note_width - 3));
        spans.push(Span::raw(" "));
        spans.extend(note);
        spans.push(Span::raw(" "));
        spans.push(line(1));
    } else {
        spans.push(line(rest));
    }
    Line::from(spans)
}

fn take_top(area: &mut Rect, rows: u16) -> Rect {
    let rows = rows.min(area.height);
    let top = Rect {
        height: rows,
        ..*area
    };
    area.y += rows;
    area.height -= rows;
    top
}

fn put_rule(buf: &mut Buffer, area: Rect, title: Vec<Span<'static>>, note: Vec<Span<'static>>) {
    let width = usize::from(area.width);
    if !area.is_empty() {
        put_clamped_line(buf, area.x, area.y, rule(title, note, width), width);
    }
}

/// Break `text` between its words. Only a word longer than a line is cut.
fn wrap_words(text: &str, width: usize) -> Vec<String> {
    let mut lines = Vec::new();
    let mut line = String::new();
    for word in text.split_inclusive(' ') {
        if line.width() + word.trim_end().width() > width && !line.trim().is_empty() {
            lines.push(std::mem::take(&mut line).trim_end().to_string());
        }
        line.push_str(word);
        if line.trim_end().width() > width {
            let mut parts = split_by_display_width(&line, width.max(1));
            line.clear();
            line.extend(parts.pop());
            lines.append(&mut parts);
        }
    }
    lines.push(line.trim_end().to_string());
    lines
}

/// A sentence where a list would be.
fn put_sentence(buf: &mut Buffer, area: Rect, text: &str) {
    let width = usize::from(area.width);
    let lines = wrap_words(text, width.saturating_sub(2));
    for (row, line) in (area.y..area.bottom()).zip(lines) {
        let line = Line::from(quiet(format!(" {line}")));
        put_clamped_line(buf, area.x, row, line, width);
    }
}

fn select_row(buf: &mut Buffer, area: Rect) {
    buf.set_style(area, Style::default().bg(selection_bg_color()));
}

/// The first row to show so that `cursor` is visible and the list moves as
/// little as possible.
fn first_visible(first: usize, cursor: Option<usize>, rows: usize, count: usize) -> usize {
    let first = first.min(count.saturating_sub(rows));
    match cursor {
        Some(cursor) if cursor < first => cursor,
        Some(cursor) if rows > 0 && cursor >= first + rows => cursor + 1 - rows,
        _ => first,
    }
}

/// Draw the board into `area` and report where everything is.
pub fn render_swarm_board(
    buf: &mut Buffer,
    area: Rect,
    view: &SwarmBoardView<'_>,
) -> SwarmBoardLayout {
    let mut layout = SwarmBoardLayout::default();
    let mut body = area.intersection(buf.area);
    if body.is_empty() {
        return layout;
    }
    Clear.render(body, buf);
    let width = usize::from(body.width);

    let head = take_top(&mut body, 1);
    put_clamped_line(buf, head.x, head.y, header(view, width), width);
    let tabs = take_top(&mut body, 1);
    if !tabs.is_empty() {
        let row = tab_row(view.tab, &view.tab_counts, view.filter, width);
        layout.tabs = row.areas(tabs.x, tabs.y, tabs.width);
        put_clamped_line(buf, tabs.x, tabs.y, row.line, width);
    }
    if body.height > 2 {
        body.height -= 2;
        let foot = Rect {
            y: body.bottom(),
            height: 1,
            ..body
        };
        let notice = view.notice.filter(|notice| !notice.trim().is_empty());
        let notice = notice.map(|text| {
            Span::styled(
                crate::agent_activity::sanitize_single_line(text),
                Style::default().fg(info_color()),
            )
        });
        put_rule(buf, foot, notice.into_iter().collect(), Vec::new());
        put_clamped_line(buf, foot.x, foot.y + 1, footer(view, width), width);
    }

    let has_pane = match view.tab {
        ActivityTab::Board => view.reading.is_some(),
        _ => view.live.is_some(),
    };
    if view.enlarged && has_pane {
        draw_pane(buf, body, view, &mut layout);
        return layout;
    }
    let mut list = body;
    let mut pane = Rect::default();
    // The graph needs the whole width.
    if has_pane && body.width >= SIDE_BY_SIDE && view.tab != ActivityTab::Graph {
        list.width = body.width * 9 / 20;
        pane = Rect {
            x: list.right() + 1,
            width: body.width - list.width - 1,
            ..body
        };
        for y in body.y..body.bottom() {
            if let Some(cell) = buf.cell_mut((list.right(), y)) {
                cell.set_symbol("│").set_style(
                    Style::default()
                        .fg(border_color())
                        .add_modifier(Modifier::DIM),
                );
            }
        }
    }
    draw_needs(buf, &mut list, view, &mut layout);
    if has_pane && pane.is_empty() {
        // Not one row more or less while the cursor moves, or the board jumps.
        let most = usize::from(list.height.saturating_sub(2)) * 9 / 20;
        let rows = |count: usize| count.clamp(1, most.max(3)) as u16;
        let rows = 1 + match view.tab {
            ActivityTab::Agents => rows(view.agents.len()),
            ActivityTab::Graph => match graph::rows(view.nodes, list) {
                rows if list.height > rows + LEAST_LIVE => rows,
                // It gets all there is.
                _ => list.height,
            },
            _ => rows(view.posts.len()),
        };
        let top = take_top(&mut list, rows);
        pane = list;
        list = top;
    }
    match view.tab {
        ActivityTab::Agents => agents::draw(buf, list, view, &mut layout),
        ActivityTab::Graph => graph::draw(buf, list, view, &mut layout),
        _ => posts::draw(buf, list, view, &mut layout),
    }
    if !pane.is_empty() {
        draw_pane(buf, pane, view, &mut layout);
    }
    layout
}

fn draw_pane(
    buf: &mut Buffer,
    area: Rect,
    view: &SwarmBoardView<'_>,
    layout: &mut SwarmBoardLayout,
) {
    match (view.tab, &view.live) {
        (ActivityTab::Board, _) => posts::draw_reading(buf, area, view, layout),
        (_, Some(live)) => live::draw(buf, area, live, view.scroll, layout),
        _ => {}
    }
}

fn draw_needs(
    buf: &mut Buffer,
    body: &mut Rect,
    view: &SwarmBoardView<'_>,
    layout: &mut SwarmBoardLayout,
) {
    if view.needs.is_empty() || body.height < 3 {
        return;
    }
    let most = match view.tab {
        ActivityTab::Board => body.height * 9 / 20,
        // The others are about something else. The one to answer is enough.
        _ => (body.height / 3).min(5),
    };
    let on_cursor = matches!(view.cursor, BoardCursor::Need(_));
    let lines = needs::lines(
        view.needs,
        view.marked_need,
        on_cursor,
        usize::from(body.width),
        usize::from(most.max(2)),
    );
    let title = vec![
        Span::styled(
            "Needs you",
            Style::default()
                .fg(warning_color())
                .add_modifier(Modifier::BOLD),
        ),
        quiet(format!(" · {}", view.needs.len())),
    ];
    let top = take_top(body, 1);
    put_rule(buf, top, title, Vec::new());
    for (line, need, selected) in lines {
        let row = take_top(body, 1);
        if row.is_empty() {
            break;
        }
        if selected {
            select_row(buf, row);
        }
        put_clamped_line(buf, row.x, row.y, line, usize::from(row.width));
        layout.needs.push((row, need));
    }
}

fn header(view: &SwarmBoardView<'_>, width: usize) -> Line<'static> {
    let mut left = vec![
        Span::styled(
            " Swarm board",
            Style::default()
                .fg(accent_color())
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw("  "),
    ];
    left.push(quiet(crate::agent_activity::sanitize_single_line(
        view.title,
    )));
    let mut right = view.tally.map_or(Vec::new(), |tally| tally.sentence());
    right.push(Span::raw(" "));
    align_left_and_right(Line::from(left), Line::from(right), width)
}

fn footer(view: &SwarmBoardView<'_>, width: usize) -> Line<'static> {
    if let Some(prompt) = view.prompt {
        return prompt_line(prompt, width);
    }
    // The way out is always there. The ones before it make room.
    let mut keys = view.keys.to_vec();
    let cells = |keys: &[(&str, &str)]| -> usize {
        keys.iter()
            .map(|(key, what)| key.width() + what.width() + 3)
            .sum()
    };
    while keys.len() > 1 && cells(&keys) > width {
        keys.remove(keys.len() - 2);
    }
    let mut spans = vec![Span::raw(" ")];
    spans.extend(key_spans(&keys, "  ", width.saturating_sub(1)));
    Line::from(spans)
}

/// Lines of the text that is read, for a width in columns.
pub type Body<'a> = &'a dyn Fn(u16) -> Arc<Vec<Line<'static>>>;

#[cfg(test)]
mod tests;
