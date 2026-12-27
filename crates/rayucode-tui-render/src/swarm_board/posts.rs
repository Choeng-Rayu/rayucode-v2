//! What agents wrote to each other, and the text of the chosen post.

use super::{
    AgentState, BoardCursor, Body, SwarmBoardLayout, SwarmBoardView, first_visible, put_rule,
    put_sentence, quiet, select_row, strong, take_top,
};
use crate::activity_dashboard::put_clamped_line;
use crate::agent_activity::{clamp_line_to_width, truncate_cells_with_ellipsis};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::prelude::{Line, Modifier, Span, Style};
use rayucode_tui_style::theme::{accent_color, ai_text, warning_color};
use unicode_width::UnicodeWidthStr;

/// One post in the list.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PostLine {
    pub number: u64,
    /// "19:47"
    pub time: String,
    pub from: String,
    /// Written by the user or the main agent.
    pub from_main: bool,
    /// "Cart, Tests", "everyone" or "#api"
    pub to: String,
    /// How the sender ended, for its last words.
    pub state: Option<AgentState>,
    /// The first line without Markdown.
    pub text: String,
}

/// The text of what the cursor is on.
pub struct Reading<'a> {
    /// "#12"
    pub number: String,
    /// "Login page → Main agent"
    pub title: String,
    /// "19:47:12 · 2 min ago"
    pub note: String,
    pub body: Body<'a>,
}

pub(super) fn draw(
    buf: &mut Buffer,
    mut area: Rect,
    view: &SwarmBoardView<'_>,
    layout: &mut SwarmBoardLayout,
) {
    let title = take_top(&mut area, 1);
    let shown = view.posts.len();
    let mut words = vec![strong("Posts")];
    if shown < view.posts_total {
        words.push(quiet(format!(" · {shown} of {}", view.posts_total)));
    } else if shown > 0 {
        words.push(quiet(format!(" · {shown}")));
    }
    let note = if shown == 0 {
        Vec::new()
    } else if view.follow {
        vec![Span::styled(
            "following",
            Style::default().fg(accent_color()),
        )]
    } else {
        vec![Span::styled("paused", Style::default().fg(warning_color()))]
    };
    put_rule(buf, title, words, note);
    layout.list = area;
    if view.posts.is_empty() {
        let text = if view.posts_total > 0 {
            "No post has this text. Esc clears the filter."
        } else if view.tally.is_none() {
            "No agents yet. Ask for a swarm in the chat, or choose Orchestrator there with Shift+Tab."
        } else {
            "Nothing yet. What agents write to each other appears here."
        };
        put_sentence(buf, area, text);
        return;
    }

    let rows = usize::from(area.height);
    let cursor = match view.cursor {
        BoardCursor::Post(index) => Some(index),
        // Reading what waits must not hide the newest post.
        _ if view.follow => shown.checked_sub(1),
        _ => None,
    };
    let first = first_visible(view.first, cursor, rows, shown);
    layout.first = first;
    let visible = view.posts.iter().enumerate().skip(first).take(rows);
    let columns = Columns::for_width(usize::from(area.width), visible.clone().map(|(_, p)| p));
    for (y, (index, post)) in (area.y..).zip(visible) {
        let chosen = view.cursor == BoardCursor::Post(index);
        if chosen {
            select_row(
                buf,
                Rect {
                    y,
                    height: 1,
                    ..area
                },
            );
        }
        let line = post_line(post, chosen, &columns);
        // The last column stays free, as in the other parts.
        put_clamped_line(buf, area.x, y, line, usize::from(area.width.max(1) - 1));
    }
}

struct Columns {
    number: usize,
    time: bool,
    route: usize,
}

impl Columns {
    fn for_width<'a>(width: usize, posts: impl Iterator<Item = &'a PostLine>) -> Self {
        let mut number = 2;
        let mut route = 0;
        for post in posts {
            number = number.max(post.number.to_string().len() + 1);
            route = route.max(post.from.width() + 3 + post.to.width());
        }
        Self {
            number,
            time: width >= 56,
            route: route.min((width * 2 / 5).max(12)),
        }
    }
}

fn post_line(post: &PostLine, chosen: bool, columns: &Columns) -> Line<'static> {
    let number = format!(
        "{:>width$}",
        format!("#{}", post.number),
        width = columns.number
    );
    let mut spans = vec![Span::styled(
        if chosen { " ▸ " } else { "   " },
        Style::default().fg(accent_color()),
    )];
    spans.push(if chosen {
        strong(number)
    } else {
        quiet(number)
    });
    if columns.time {
        spans.push(quiet(format!("  {}", post.time)));
    }
    spans.push(Span::raw("  "));
    let from = Style::default().fg(if post.from_main {
        accent_color()
    } else {
        ai_text()
    });
    // The receiver gives way first. Who speaks matters more.
    let from_text =
        truncate_cells_with_ellipsis(&post.from, columns.route.saturating_sub(6).max(4));
    let to_room = columns.route.saturating_sub(from_text.width() + 3);
    let to_text = truncate_cells_with_ellipsis(&post.to, to_room);
    let used = from_text.width() + 3 + to_text.width();
    spans.push(Span::styled(from_text, from.add_modifier(Modifier::BOLD)));
    spans.push(quiet(" → "));
    spans.push(Span::styled(to_text, Style::default().fg(ai_text())));
    spans.push(Span::raw(
        " ".repeat(columns.route.saturating_sub(used) + 2),
    ));
    if let Some(state) = post.state {
        spans.push(Span::styled(
            format!("{} ", state.glyph()),
            Style::default().fg(state.color()),
        ));
    }
    spans.push(Span::styled(
        post.text.clone(),
        Style::default().fg(ai_text()),
    ));
    Line::from(spans)
}

/// The chosen post, or the details of what waits.
pub(super) fn draw_reading(
    buf: &mut Buffer,
    mut area: Rect,
    view: &SwarmBoardView<'_>,
    layout: &mut SwarmBoardLayout,
) {
    let Some(reading) = &view.reading else {
        return;
    };
    let title = take_top(&mut area, 1);
    let inset = if area.width > 20 { 2 } else { 0 };
    let area = Rect {
        x: area.x + inset,
        width: area.width.saturating_sub(inset * 2),
        ..area
    };
    let lines = (reading.body)(area.width);
    let rows = usize::from(area.height);
    let first = view.scroll.min(lines.len().saturating_sub(rows));
    let note = if lines.len() > rows && rows > 0 {
        format!("{}–{} of {}", first + 1, first + rows, lines.len())
    } else {
        String::new()
    };
    let mut words = Vec::new();
    if !reading.number.is_empty() {
        words.push(quiet(format!("{} ", reading.number)));
    }
    words.push(strong(reading.title.clone()));
    if !reading.note.is_empty() {
        words.push(quiet(format!("  {}", reading.note)));
    }
    let note = if note.is_empty() {
        Vec::new()
    } else {
        vec![quiet(note)]
    };
    put_rule(buf, title, words, note);
    for (y, line) in (area.y..area.bottom()).zip(lines.iter().skip(first)) {
        let line = clamp_line_to_width(line.clone(), usize::from(area.width));
        put_clamped_line(buf, area.x, y, line, usize::from(area.width));
    }
    layout.pane = area;
    layout.pane_lines = lines.len();
    layout.pane_rows = rows;
}
