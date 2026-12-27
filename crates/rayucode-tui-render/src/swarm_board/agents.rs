//! One row for each agent: what it is for, what it does right now, how far it is.

use super::{
    AgentState, BoardCursor, Progress, SwarmBoardLayout, SwarmBoardView, first_visible, put_rule,
    put_sentence, quiet, select_row, strong, take_top,
};
use crate::activity_dashboard::put_clamped_line;
use crate::agent_activity::truncate_cells_with_ellipsis;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::prelude::{Line, Span, Style};
use rayucode_tui_style::theme::{accent_color, dim_color, info_color};
use unicode_width::UnicodeWidthStr;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AgentLine {
    /// 0 for the main agent, 1 for its agents, 2 for theirs.
    pub depth: usize,
    /// "Login page"
    pub name: String,
    /// "t-rex"
    pub animal: String,
    /// The chat behind the board is with this one.
    pub here: bool,
    pub state: AgentState,
    /// "reading README.md"
    pub activity: String,
    /// How long that takes: "11s"
    pub step_time: String,
    pub progress: Option<Progress>,
    /// How long it has worked: "2m 05s"
    pub total_time: String,
    /// Only set when agents use different ones.
    pub model: String,
}

struct Columns {
    name: usize,
    animal: usize,
    model: usize,
    bar: usize,
    progress: usize,
    time: usize,
}

impl Columns {
    fn new(width: usize, agents: &[AgentLine]) -> Self {
        let widest =
            |cells: &dyn Fn(&AgentLine) -> usize| agents.iter().map(cells).max().unwrap_or(0);
        let bar = if width >= 100 { 8 } else { 4 };
        let count = widest(&|a| a.progress.map_or(0, |p| p.width(0)));
        Self {
            name: widest(&|a| indent(a.depth).width() + a.name.width()).min((width / 4).max(12)),
            animal: if width >= 60 {
                widest(&|a| a.animal.width()).min(12)
            } else {
                0
            },
            model: if width >= 90 {
                widest(&|a| a.model.width()).min(22)
            } else {
                0
            },
            bar,
            progress: if count > 0 { bar + count } else { 0 },
            time: if width >= 72 {
                widest(&|a| a.total_time.width())
            } else {
                0
            },
        }
    }

    /// Columns that are left for what the agent does.
    fn activity(&self, width: usize) -> usize {
        let fixed = [self.name, self.animal, self.model, self.progress, self.time];
        let gaps = fixed.iter().filter(|cells| **cells > 0).count() * 2;
        width.saturating_sub(6 + fixed.iter().sum::<usize>() + gaps)
    }
}

fn indent(depth: usize) -> &'static str {
    match depth {
        0 | 1 => "",
        2 => "└ ",
        _ => "  └ ",
    }
}

fn padded(text: String, cells: usize, style: Style) -> [Span<'static>; 2] {
    let text = truncate_cells_with_ellipsis(&text, cells);
    let pad = " ".repeat(cells.saturating_sub(text.width()) + 2);
    [Span::styled(text, style), Span::raw(pad)]
}

pub(super) fn draw(
    buf: &mut Buffer,
    mut area: Rect,
    view: &SwarmBoardView<'_>,
    layout: &mut SwarmBoardLayout,
) {
    let title = take_top(&mut area, 1);
    let mut words = vec![strong("Agents")];
    if !view.agents.is_empty() {
        words.push(quiet(format!(" · {}", view.agents.len())));
    }
    let model = view.same_model.map(|model| {
        let text = if view.agents.len() > 1 {
            format!("all use {model}")
        } else {
            model.to_string()
        };
        quiet(text)
    });
    put_rule(buf, title, words, model.into_iter().collect());
    layout.list = area;
    if view.agents.is_empty() {
        let text = if view.filter.trim().is_empty() {
            "No agents yet. Ask for a swarm in the chat, or choose Orchestrator there with Shift+Tab."
        } else {
            "No agent matches. Esc clears the filter."
        };
        put_sentence(buf, area, text);
        return;
    }
    let width = usize::from(area.width);
    let rows = usize::from(area.height);
    let cursor = match view.cursor {
        BoardCursor::Agent(index) => Some(index),
        _ => None,
    };
    let first = first_visible(view.first, cursor, rows, view.agents.len());
    layout.first = first;
    let columns = Columns::new(width, view.agents);
    let visible = view.agents.iter().enumerate().skip(first).take(rows);
    for (y, (index, agent)) in (area.y..).zip(visible) {
        let chosen = cursor == Some(index);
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
        let line = agent_line(agent, chosen, &columns, width);
        put_clamped_line(buf, area.x, y, line, width);
    }
}

fn agent_line(agent: &AgentLine, chosen: bool, columns: &Columns, width: usize) -> Line<'static> {
    let calm = Style::default().fg(super::pending_color());
    let mut spans = vec![
        Span::styled(
            if chosen { " ▸ " } else { "   " },
            Style::default().fg(accent_color()),
        ),
        Span::styled(
            format!("{} ", agent.state.glyph()),
            Style::default().fg(agent.state.color()),
        ),
    ];
    let indent = indent(agent.depth);
    spans.push(Span::styled(indent, Style::default().fg(dim_color())));
    let name_style = if agent.depth == 0 {
        strong("").style.fg(accent_color())
    } else {
        strong("").style
    };
    spans.extend(padded(
        agent.name.clone(),
        columns.name.saturating_sub(indent.width()),
        name_style,
    ));
    if columns.animal > 0 {
        spans.extend(padded(agent.animal.clone(), columns.animal, calm));
    }
    if columns.model > 0 {
        spans.extend(padded(agent.model.clone(), columns.model, calm));
    }

    let room = columns.activity(width);
    let time = if agent.step_time.is_empty() {
        String::new()
    } else {
        format!("  {}", agent.step_time)
    };
    let here = if agent.here { "  this chat" } else { "" };
    let text = truncate_cells_with_ellipsis(
        &agent.activity,
        room.saturating_sub(time.width() + here.width()),
    );
    let used = text.width() + time.width() + here.width();
    spans.push(Span::styled(
        text,
        Style::default().fg(agent.state.text_color()),
    ));
    spans.push(quiet(time));
    spans.push(Span::styled(here, Style::default().fg(info_color())));
    spans.push(Span::raw(" ".repeat(room.saturating_sub(used) + 2)));

    if columns.progress > 0 {
        let used = agent.progress.map_or(0, |p| p.width(columns.bar));
        spans.extend(
            agent
                .progress
                .into_iter()
                .flat_map(|p| p.spans(columns.bar)),
        );
        spans.push(Span::raw(
            " ".repeat(columns.progress.saturating_sub(used) + 2),
        ));
    }
    if columns.time > 0 {
        spans.push(quiet(format!(
            "{:>width$}",
            agent.total_time,
            width = columns.time
        )));
    }
    Line::from(spans)
}
