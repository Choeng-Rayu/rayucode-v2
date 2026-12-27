//! The tabs of the dashboard: the three parts of the swarm board first, then
//! the lists of everything else in the project.

use ratatui::layout::Rect;
use ratatui::prelude::{Line, Modifier, Span, Style};
use rayucode_tui_style::theme::{
    accent_color, border_color, info_color, pending_color, selection_bg_color,
};
use unicode_width::UnicodeWidthStr;

use crate::agent_activity::{
    clamp_line_to_width, sanitize_single_line, truncate_cells_with_ellipsis,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ActivityTab {
    Board,
    Agents,
    Graph,
    #[default]
    All,
    MySwarm,
    Peers,
    BgTasks,
    Runners,
}

impl ActivityTab {
    /// All tabs in display order.
    pub const ALL: [ActivityTab; 8] = [
        Self::Board,
        Self::Agents,
        Self::Graph,
        Self::All,
        Self::MySwarm,
        Self::Peers,
        Self::BgTasks,
        Self::Runners,
    ];
    /// The first tabs are parts of the board.
    const PARTS: usize = 3;

    fn position(self) -> usize {
        Self::ALL.iter().position(|tab| *tab == self).unwrap_or(0)
    }

    /// Whether the tab shows a part of the swarm board and not a list.
    pub fn is_board_part(self) -> bool {
        self.position() < Self::PARTS
    }

    /// Place of a list in `tab_counts`.
    fn list_index(self) -> Option<usize> {
        self.position().checked_sub(Self::PARTS)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Board => "Board",
            Self::Agents => "Agents",
            Self::Graph => "Graph",
            Self::All => "All",
            Self::MySwarm => "My swarm",
            Self::Peers => "Peers",
            Self::BgTasks => "Tasks",
            Self::Runners => "Runners",
        }
    }

    /// The key that opens the tab.
    pub fn digit(self) -> char {
        char::from(b'1' + self.position() as u8)
    }

    pub fn from_digit(ch: char) -> Option<Self> {
        Self::ALL.into_iter().find(|tab| tab.digit() == ch)
    }

    pub fn next(self) -> Self {
        Self::ALL[(self.position() + 1) % Self::ALL.len()]
    }

    pub fn prev(self) -> Self {
        Self::ALL[(self.position() + Self::ALL.len() - 1) % Self::ALL.len()]
    }
}

/// How much of the names and counts is shown.
#[derive(Clone, Copy, PartialEq)]
enum Detail {
    Counts,
    Names,
    /// Only the name of the open tab.
    OpenName,
}

/// The row with all tabs, and which columns belong to which tab.
pub(crate) struct TabRow {
    pub line: Line<'static>,
    pub tabs: Vec<(std::ops::Range<usize>, ActivityTab)>,
}

impl TabRow {
    /// Where the tabs are on the screen, for clicks.
    pub fn areas(&self, x: u16, y: u16, width: u16) -> Vec<(Rect, ActivityTab)> {
        let areas = self.tabs.iter().map(|(columns, tab)| {
            let area = Rect::new(
                x.saturating_add(columns.start as u16),
                y,
                columns.len() as u16,
                1,
            );
            (area.intersection(Rect::new(x, y, width, 1)), *tab)
        });
        areas.filter(|(area, _)| !area.is_empty()).collect()
    }
}

/// `1 Board  2 Agents  3 Graph │ 4 All 6 …`, and the filter on the right.
pub(crate) fn tab_row(
    active: ActivityTab,
    counts: &[usize; 5],
    filter: &str,
    width: usize,
) -> TabRow {
    let filter = sanitize_single_line(filter);
    let note = if filter.is_empty() {
        Vec::new()
    } else {
        let text = truncate_cells_with_ellipsis(&filter, (width / 4).max(6));
        vec![
            Span::styled("filter ", Style::default().fg(pending_color())),
            Span::styled(
                text,
                Style::default()
                    .fg(info_color())
                    .add_modifier(Modifier::BOLD),
            ),
            Span::raw(" "),
        ]
    };
    let note_width: usize = note.iter().map(|span| span.content.width()).sum();
    let room = width.saturating_sub(if note_width > 0 { note_width + 1 } else { 0 });
    let mut row = tabs(active, counts, Detail::Counts);
    for detail in [Detail::Names, Detail::OpenName] {
        if row.line.width() > room {
            row = tabs(active, counts, detail);
        }
    }
    let used = row.line.width();
    if note_width > 0 && used + 1 + note_width <= width {
        row.line
            .spans
            .push(Span::raw(" ".repeat(width - used - note_width)));
        row.line.spans.extend(note);
    }
    row.line = clamp_line_to_width(row.line, width);
    row
}

fn tabs(active: ActivityTab, counts: &[usize; 5], detail: Detail) -> TabRow {
    let mut spans = Vec::new();
    let mut areas = Vec::new();
    let mut column = 0;
    for (position, tab) in ActivityTab::ALL.into_iter().enumerate() {
        if position == ActivityTab::PARTS {
            spans.push(Span::styled("│", Style::default().fg(border_color())));
            column += 1;
        }
        let open = tab == active;
        let count = tab.list_index().map_or(0, |index| counts[index]);
        let mut text = format!(" {}", tab.digit());
        if open || detail != Detail::OpenName {
            text.push(' ');
            text.push_str(tab.label());
        }
        let count = match detail {
            Detail::Counts if count > 0 => format!(" {count} "),
            _ => " ".to_string(),
        };
        let style = if open {
            Style::default()
                .fg(accent_color())
                .bg(selection_bg_color())
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(pending_color())
        };
        let cells = text.width() + count.width();
        areas.push((column..column + cells, tab));
        column += cells;
        spans.push(Span::styled(text, style));
        spans.push(Span::styled(count, style.remove_modifier(Modifier::BOLD)));
    }
    TabRow {
        line: Line::from(spans),
        tabs: areas,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(row: &TabRow) -> String {
        row.line.spans.iter().map(|s| s.content.as_ref()).collect()
    }

    #[test]
    fn keys_and_order() {
        let mut tab = ActivityTab::Board;
        for (index, expected) in ActivityTab::ALL.into_iter().enumerate() {
            assert_eq!(tab, expected);
            assert_eq!(tab.is_board_part(), index < 3);
            assert_eq!(ActivityTab::from_digit(tab.digit()), Some(tab));
            assert_eq!(tab.next().prev(), tab);
            tab = tab.next();
        }
        assert_eq!(tab, ActivityTab::Board, "the last one leads to the first");
        assert_eq!(ActivityTab::BgTasks.digit(), '7');
        assert_eq!(ActivityTab::from_digit('9'), None);
        assert_eq!(ActivityTab::from_digit('0'), None);
    }

    #[test]
    fn fits_every_width_and_knows_its_columns() {
        let counts = [36, 33, 1, 2, 0];
        let wide = tab_row(ActivityTab::Board, &counts, "", 120);
        assert_eq!(
            text(&wide),
            " 1 Board  2 Agents  3 Graph │ 4 All 36  5 My swarm 33  6 Peers 1  7 Tasks 2  8 Runners "
        );
        let normal = tab_row(ActivityTab::Agents, &counts, "", 80);
        assert_eq!(
            text(&normal),
            " 1 Board  2 Agents  3 Graph │ 4 All  5 My swarm  6 Peers  7 Tasks  8 Runners "
        );
        let narrow = tab_row(ActivityTab::Peers, &counts, "", 40);
        assert_eq!(text(&narrow), " 1  2  3 │ 4  5  6 Peers  7  8 ");
        for width in [10, 30, 40, 60, 80, 100, 120, 200] {
            for tab in ActivityTab::ALL {
                let row = tab_row(tab, &counts, "login page", width);
                assert!(row.line.width() <= width, "{width} {}", text(&row));
                let areas = row.areas(3, 1, width as u16);
                assert!(
                    areas
                        .iter()
                        .all(|(area, _)| area.right() <= 3 + width as u16)
                );
                if width < 40 {
                    continue;
                }
                let plain = text(&row);
                for (columns, tab) in &row.tabs {
                    let cells: String = plain
                        .chars()
                        .skip(columns.start)
                        .take(columns.len())
                        .collect();
                    assert!(cells.trim().starts_with(tab.digit()), "{cells:?}");
                }
            }
        }
        assert!(text(&tab_row(ActivityTab::All, &counts, "login", 120)).ends_with("filter login "));
    }
}
