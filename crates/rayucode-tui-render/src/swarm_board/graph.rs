//! Who started whom, and who waits for whom.
//!
//! Boxes with lines between them when they all fit. Otherwise, and always in a
//! narrow terminal, a tree with one row for each agent. Solid lines lead from an
//! agent to those it started. Dotted ones lead from an agent that waits to the
//! one it waits for.

use super::{
    AgentState, BoardCursor, Progress, SwarmBoardLayout, SwarmBoardView, first_visible, put_rule,
    put_sentence, quiet, select_row, strong, take_top,
};
use crate::activity_dashboard::{align_left_and_right, put_clamped_line};
use crate::agent_activity::truncate_cells_with_ellipsis;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::prelude::{Color, Line, Span, Style};
use rayucode_tui_style::theme::{
    accent_color, border_color, dim_color, info_color, pending_color, selection_bg_color,
};
use unicode_width::UnicodeWidthStr;

/// Below this width it is always a tree.
const BOXES_FROM: u16 = 100;
const BOX_WIDTH: std::ops::RangeInclusive<u16> = 24..=36;
const BOX_HEIGHT: u16 = 5;
/// Columns between boxes.
const GAP: u16 = 2;
/// Rows between an agent and those it started.
const GUTTER: u16 = 2;
/// Dotted lines beside or below each other before the drawing gets crowded.
const MOST_WAITS: usize = 4;

/// An agent, or a task of the plan without an agent.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GraphNode {
    pub name: String,
    pub animal: String,
    pub state: AgentState,
    pub activity: String,
    pub step_time: String,
    pub progress: Option<Progress>,
    pub total_time: String,
    /// Who started it. Comes earlier in the list.
    pub parent: Option<usize>,
    pub waits_for: Vec<usize>,
    /// The filter is about others.
    pub faded: bool,
}

/// The parents of all nodes, as a tree without loops.
struct Family {
    parent: Vec<Option<usize>>,
    children: Vec<Vec<usize>>,
    depth: Vec<usize>,
}

impl Family {
    fn new(nodes: &[GraphNode]) -> Self {
        let mut family = Self {
            parent: Vec::new(),
            children: vec![Vec::new(); nodes.len()],
            depth: Vec::new(),
        };
        for (index, node) in nodes.iter().enumerate() {
            let parent = node.parent.filter(|parent| *parent < index);
            family
                .depth
                .push(parent.map_or(0, |parent| family.depth[parent] + 1));
            if let Some(parent) = parent {
                family.children[parent].push(index);
            }
            family.parent.push(parent);
        }
        family
    }

    /// Waits that no solid line stands for already.
    fn waits(&self, nodes: &[GraphNode]) -> Vec<(usize, usize)> {
        let mut waits = Vec::new();
        for (index, node) in nodes.iter().enumerate() {
            for &other in &node.waits_for {
                let related = self.parent[index] == Some(other)
                    || self.parent.get(other).copied().flatten() == Some(index);
                if other != index && other < nodes.len() && !related {
                    waits.push((index, other));
                }
            }
        }
        waits.sort_by_key(|(from, to)| from.abs_diff(*to));
        waits.dedup();
        waits
    }
}

/// The first free lane for each span, so that no two lines lie on each other.
fn lanes(spans: &[(usize, usize)]) -> Vec<usize> {
    let mut taken: Vec<Vec<(usize, usize)>> = Vec::new();
    let mut out = Vec::new();
    for &(a, b) in spans {
        let (from, to) = (a.min(b), a.max(b));
        let free = taken
            .iter()
            .position(|lane| lane.iter().all(|(start, end)| to < *start || from > *end));
        let lane = free.unwrap_or(taken.len());
        if lane == taken.len() {
            taken.push(Vec::new());
        }
        taken[lane].push((from, to));
        out.push(lane);
    }
    out
}

pub(super) fn draw(
    buf: &mut Buffer,
    mut area: Rect,
    view: &SwarmBoardView<'_>,
    layout: &mut SwarmBoardLayout,
) {
    let title = take_top(&mut area, 1);
    let family = Family::new(view.nodes);
    let mut words = vec![strong("Graph")];
    let mut note = Vec::new();
    if view.nodes.len() > 1 {
        words.push(quiet("  who started whom"));
    }
    if !family.waits(view.nodes).is_empty() {
        note.push(Span::styled("┄┄ ", Style::default().fg(info_color())));
        note.push(quiet("waits for"));
    }
    put_rule(buf, title, words, note);
    layout.list = area;
    if view.nodes.is_empty() {
        let text = "No agents yet. Ask for a swarm in the chat, or choose Orchestrator there with Shift+Tab.";
        put_sentence(buf, area, text);
        return;
    }
    let chosen = match view.cursor {
        BoardCursor::Agent(index) => Some(index),
        _ => None,
    };
    match Boxes::new(view.nodes, &family, area) {
        Some(boxes) => boxes.draw(buf, view.nodes, &family, chosen, layout),
        None => draw_tree(buf, area, view, &family, chosen, layout),
    }
}

/// How many rows below its title the graph fills in `area`.
pub(super) fn rows(nodes: &[GraphNode], area: Rect) -> u16 {
    let area = Rect {
        y: area.y + 1,
        height: area.height.saturating_sub(1),
        ..area
    };
    match Boxes::new(nodes, &Family::new(nodes), area) {
        Some(boxes) => boxes.end - area.y,
        None => nodes.len().clamp(1, usize::from(u16::MAX) / 2) as u16,
    }
}

struct Boxes {
    areas: Vec<Rect>,
    /// Who waits, for whom, and in which row below the boxes the line runs.
    waits: Vec<(usize, usize, u16)>,
    /// The first free row below.
    end: u16,
}

impl Boxes {
    /// Where the boxes go, if all of them fit.
    fn new(nodes: &[GraphNode], family: &Family, area: Rect) -> Option<Self> {
        if area.width < BOXES_FROM {
            return None;
        }
        let mut leaves = vec![0u16; nodes.len()];
        for index in (0..nodes.len()).rev() {
            leaves[index] = leaves[index].max(1);
            if let Some(parent) = family.parent[index] {
                leaves[parent] = leaves[parent].checked_add(leaves[index])?;
            }
        }
        let roots = (0..nodes.len()).filter(|index| family.parent[*index].is_none());
        let across = roots.clone().map(|root| leaves[root]).sum::<u16>();
        let box_width = ((area.width + GAP) / across)
            .saturating_sub(GAP)
            .min(*BOX_WIDTH.end());
        if box_width < *BOX_WIDTH.start() {
            return None;
        }
        let deepest = family.depth.iter().copied().max().unwrap_or(0);

        let waits = family.waits(nodes);
        // Lines below the boxes only reach those in the last row.
        let last_row = |index: usize| family.depth[index] == deepest;
        if waits.iter().any(|(a, b)| !last_row(*a) || !last_row(*b)) {
            return None;
        }
        let tracks = lanes(&waits);
        let track_rows = tracks.iter().map(|track| track + 1).max().unwrap_or(0);
        let levels = deepest as u16 + 1;
        let height = levels * (BOX_HEIGHT + GUTTER) - GUTTER + track_rows as u16;
        if height > area.height || track_rows > MOST_WAITS {
            return None;
        }

        let cell = box_width + GAP;
        let left = area.x + (area.width - (across * cell - GAP)) / 2;
        let top = area.y + u16::from(area.height > height);
        let mut starts = vec![0u16; nodes.len()];
        let mut next_root = 0;
        for root in roots {
            starts[root] = next_root;
            next_root += leaves[root];
        }
        let mut areas = Vec::with_capacity(nodes.len());
        for index in 0..nodes.len() {
            let mut next = starts[index];
            for &child in &family.children[index] {
                starts[child] = next;
                next += leaves[child];
            }
            let span = leaves[index] * cell - GAP;
            areas.push(Rect {
                x: left + starts[index] * cell + (span - box_width) / 2,
                y: top + family.depth[index] as u16 * (BOX_HEIGHT + GUTTER),
                width: box_width,
                height: BOX_HEIGHT,
            });
        }
        let waits = waits
            .into_iter()
            .zip(tracks)
            .map(|((from, to), track)| (from, to, track as u16))
            .collect();
        Some(Self {
            areas,
            waits,
            end: top + height,
        })
    }

    fn draw(
        &self,
        buf: &mut Buffer,
        nodes: &[GraphNode],
        family: &Family,
        chosen: Option<usize>,
        layout: &mut SwarmBoardLayout,
    ) {
        for (index, (node, area)) in nodes.iter().zip(&self.areas).enumerate() {
            draw_box(buf, *area, node, chosen == Some(index));
            layout.nodes.push((*area, index));
        }
        for (index, children) in family.children.iter().enumerate() {
            self.connect(buf, index, children);
        }
        self.draw_waits(buf);
    }

    fn center(&self, index: usize) -> u16 {
        self.areas[index].x + self.areas[index].width / 2
    }

    /// Solid lines from an agent down to those it started.
    fn connect(&self, buf: &mut Buffer, parent: usize, children: &[usize]) {
        let (Some(first), Some(last)) = (children.first(), children.last()) else {
            return;
        };
        let color = border_color();
        let from = self.center(parent);
        let below = self.areas[parent].bottom();
        let bus = below + GUTTER - 1;
        put_symbol(buf, from, below - 1, "┬", color);
        for y in below..bus {
            put_symbol(buf, from, y, "│", color);
        }
        let (start, end) = (self.center(*first).min(from), self.center(*last).max(from));
        for x in start..=end {
            let to_child = children.iter().any(|child| self.center(*child) == x);
            let symbol = match (x == from, to_child) {
                (true, true) if start == end => "│",
                (true, true) => "┼",
                (true, false) => "┴",
                (false, true) if x == start => "╭",
                (false, true) if x == end => "╮",
                (false, true) => "┬",
                (false, false) => "─",
            };
            put_symbol(buf, x, bus, symbol, color);
        }
        for child in children {
            put_symbol(buf, self.center(*child), bus + 1, "┴", color);
        }
    }

    /// Dotted lines below the last row, with an arrow at the one waited for.
    fn draw_waits(&self, buf: &mut Buffer) {
        let color = info_color();
        // Several lines at one box stand beside each other.
        let mut used = vec![0u16; self.areas.len()];
        let mut foot = |index: usize| {
            let area = self.areas[index];
            let nth = used[index];
            used[index] += 1;
            let side = nth.div_ceil(2) * 4;
            let center = area.x + area.width / 2;
            let x = if nth % 2 == 1 {
                center + side
            } else {
                center - side
            };
            x.clamp(area.x + 2, area.right() - 3)
        };
        for &(from, to, track) in &self.waits {
            let (a, b) = (foot(from), foot(to));
            let bottom = self.areas[from].bottom();
            let row = bottom + track;
            put_symbol(buf, a, bottom - 1, "┬", color);
            put_symbol(buf, b, bottom - 1, "▲", color);
            for y in bottom..row {
                put_symbol(buf, a, y, "┊", color);
                put_symbol(buf, b, y, "┊", color);
            }
            let (left, right) = (a.min(b), a.max(b));
            for x in left + 1..right {
                put_symbol(buf, x, row, "┄", color);
            }
            put_symbol(buf, left, row, "╰", color);
            put_symbol(buf, right, row, "╯", color);
            let words = " waits for ";
            if right - left > words.len() as u16 + 6 {
                let x = left + (right - left - words.len() as u16) / 2;
                buf.set_string(x, row, words, Style::default().fg(pending_color()));
            }
        }
    }
}

fn put_symbol(buf: &mut Buffer, x: u16, y: u16, symbol: &str, color: Color) {
    if let Some(cell) = buf.cell_mut((x, y)) {
        cell.set_symbol(symbol).set_fg(color);
    }
}

fn draw_box(buf: &mut Buffer, area: Rect, node: &GraphNode, chosen: bool) {
    let inner = usize::from(area.width - 4);
    let edge = if chosen {
        accent_color()
    } else if node.faded {
        dim_color()
    } else {
        match node.state {
            AgentState::NeedsYou | AgentState::Stuck | AgentState::Failed => node.state.color(),
            _ => border_color(),
        }
    };
    let (across, down) = if node.state == AgentState::Planned {
        ("┄", "┊")
    } else {
        ("─", "│")
    };
    if chosen {
        buf.set_style(area, Style::default().bg(selection_bg_color()));
    }
    let edge = Style::default().fg(edge);
    let flat = across.repeat(usize::from(area.width - 2));
    let end = area.bottom() - 1;
    buf.set_string(area.x, area.y, format!("╭{flat}╮"), edge);
    buf.set_string(area.x, end, format!("╰{flat}╯"), edge);
    for (row, line) in (area.y + 1..end).zip(box_lines(node, inner)) {
        buf.set_string(area.x, row, down, edge);
        buf.set_string(area.right() - 1, row, down, edge);
        put_clamped_line(buf, area.x + 2, row, line, inner);
    }
}

fn paint(node: &GraphNode, color: Color) -> Style {
    Style::default().fg(if node.faded { dim_color() } else { color })
}

fn box_lines(node: &GraphNode, width: usize) -> [Line<'static>; 3] {
    let quiet = paint(node, pending_color());
    let name = Line::from(vec![
        Span::styled(
            format!("{} ", node.state.glyph()),
            paint(node, node.state.color()),
        ),
        Span::styled(node.name.clone(), name_style(node)),
    ]);
    let animal = if name.width() + 2 + node.animal.width() <= width {
        node.animal.clone()
    } else {
        String::new()
    };
    // What it does matters more than for how long.
    let fits = node.activity.width() + 1 + node.step_time.width() <= width;
    let time = if fits {
        node.step_time.clone()
    } else {
        String::new()
    };
    let activity = truncate_cells_with_ellipsis(&node.activity, width);
    let mut progress = Vec::new();
    if let Some(tasks) = node.progress {
        progress = tasks.spans(6);
        if node.faded {
            for span in &mut progress {
                span.style = quiet;
            }
        }
    }
    [
        align_left_and_right(name, Line::from(Span::styled(animal, quiet)), width),
        align_left_and_right(
            Line::from(Span::styled(activity, paint(node, node.state.text_color()))),
            Line::from(Span::styled(time, quiet)),
            width,
        ),
        align_left_and_right(
            Line::from(progress),
            Line::from(Span::styled(node.total_time.clone(), quiet)),
            width,
        ),
    ]
}

fn name_style(node: &GraphNode) -> Style {
    let style = strong("").style;
    if node.faded {
        paint(node, dim_color())
    } else if node.parent.is_none() {
        style.fg(accent_color())
    } else {
        style
    }
}

/// `│  ├─ ` in front of an agent.
fn branch(family: &Family, index: usize) -> String {
    let mut parts = Vec::new();
    let mut node = index;
    while let Some(parent) = family.parent[node] {
        let is_last = family.children[parent].last() == Some(&node);
        parts.push(match (node == index, is_last) {
            (true, false) => "├─ ",
            (true, true) => "└─ ",
            (false, false) => "│  ",
            (false, true) => "   ",
        });
        node = parent;
    }
    parts.into_iter().rev().collect()
}

fn draw_tree(
    buf: &mut Buffer,
    area: Rect,
    view: &SwarmBoardView<'_>,
    family: &Family,
    chosen: Option<usize>,
    layout: &mut SwarmBoardLayout,
) {
    let nodes = view.nodes;
    let rows = usize::from(area.height);
    let first = first_visible(view.first, chosen, rows, nodes.len());
    layout.first = first;

    let mut waits = family.waits(nodes);
    let mut lane_of = lanes(&waits);
    while lane_of.iter().any(|lane| *lane >= MOST_WAITS) {
        waits.pop();
        lane_of.pop();
    }
    let lane_count = lane_of.iter().map(|lane| lane + 1).max().unwrap_or(0) as u16;
    let lanes_width = if lane_count == 0 {
        0
    } else {
        lane_count * 2 + 2
    };
    let text_width = usize::from(area.width.saturating_sub(lanes_width));

    let heads: Vec<String> = (0..nodes.len())
        .map(|index| branch(family, index))
        .collect();
    let head = |index: usize| heads[index].width() + nodes[index].name.width();
    let name_width = (0..nodes.len())
        .map(head)
        .max()
        .unwrap_or(0)
        .min((text_width * 2 / 5).max(12));
    let bar = if text_width >= 90 { 8 } else { 4 };
    let progress_width = nodes
        .iter()
        .filter_map(|node| node.progress)
        .map(|progress| progress.width(bar))
        .max()
        .unwrap_or(0);

    // On a wide screen the columns stay together.
    let widest = nodes
        .iter()
        .map(|node| node.activity.width() + 2 + node.step_time.width())
        .max()
        .unwrap_or(0);
    let fixed = 5 + name_width + 2 + progress_width + 2;
    let room = text_width.saturating_sub(fixed).min(widest.max(24) + 4);
    let text_width = fixed + room;

    for (y, index) in (area.y..area.bottom()).zip(first..nodes.len()) {
        let node = &nodes[index];
        let is_chosen = chosen == Some(index);
        let row = Rect {
            y,
            height: 1,
            ..area
        };
        if is_chosen {
            select_row(buf, row);
        }
        layout.nodes.push((row, index));
        let quiet_style = paint(node, pending_color());
        let mut spans = vec![
            Span::styled(
                if is_chosen { " ▸ " } else { "   " },
                Style::default().fg(accent_color()),
            ),
            Span::styled(heads[index].clone(), Style::default().fg(border_color())),
            Span::styled(
                format!("{} ", node.state.glyph()),
                paint(node, node.state.color()),
            ),
        ];
        let name = truncate_cells_with_ellipsis(
            &node.name,
            name_width.saturating_sub(heads[index].width()),
        );
        let used = heads[index].width() + name.width();
        spans.push(Span::styled(name, name_style(node)));
        spans.push(Span::raw(" ".repeat(name_width.saturating_sub(used) + 2)));
        let time = if node.step_time.is_empty() {
            String::new()
        } else {
            format!("  {}", node.step_time)
        };
        let activity =
            truncate_cells_with_ellipsis(&node.activity, room.saturating_sub(time.width()));
        let used = activity.width() + time.width();
        spans.push(Span::styled(activity, paint(node, node.state.text_color())));
        spans.push(Span::styled(time, quiet_style));
        if let Some(progress) = node.progress {
            spans.push(Span::raw(" ".repeat(room.saturating_sub(used) + 1)));
            spans.extend(progress.spans(bar));
        }
        put_clamped_line(buf, area.x, y, Line::from(spans), text_width);
    }

    let x = area.x + text_width as u16;
    for (&(from, to), lane) in waits.iter().zip(lane_of) {
        let lane_x = x + 1 + lane as u16 * 2;
        let mut put = |row: usize, x: u16, symbol: &str| {
            if row >= first && row < first + rows {
                put_joined(buf, x, area.y + (row - first) as u16, symbol);
            }
        };
        let (top, bottom) = (from.min(to), from.max(to));
        for row in [from, to] {
            put(row, x, if row == to { "◀" } else { "┄" });
            for between in x + 1..lane_x {
                put(row, between, "┄");
            }
        }
        put(top, lane_x, "╮");
        put(bottom, lane_x, "╯");
        for row in top + 1..bottom {
            put(row, lane_x, "┊");
        }
    }
}

/// Put a piece of a dotted line where another one may already be.
fn put_joined(buf: &mut Buffer, x: u16, y: u16, symbol: &str) {
    let Some(cell) = buf.cell_mut((x, y)) else {
        return;
    };
    let symbol = match (cell.symbol(), symbol) {
        ("◀", _) => "◀",
        ("╮", "┄") | ("┄", "╮") => "┬",
        ("╯", "┄") | ("┄", "╯") => "┴",
        ("┊", "┄") | ("┄", "┊") => "┼",
        ("╮", "╯") | ("╯", "╮") => "┤",
        (_, new) => new,
    };
    let symbol = symbol.to_string();
    cell.set_symbol(&symbol).set_fg(info_color());
}
