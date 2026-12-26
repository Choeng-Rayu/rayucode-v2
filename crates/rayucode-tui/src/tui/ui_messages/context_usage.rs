//! The card of `/context`: a map of the context, and a list of what is in it.

use super::*;
use crate::context_usage::{ContextPart, ContextUsage, PartId, short_tokens};
use crate::tui::app::helpers::model_names::pretty_model_display_name;
use serde::{Deserialize, Serialize};

const MAP_ROWS: usize = 10;
const GAP: usize = 4;
/// "■ Summary of earlier chat" and two numbers.
const LIST_WIDTH: usize = LABEL_WIDTH + 2 + 2 * NUMBER_WIDTH;
const LABEL_WIDTH: usize = 26;
const NUMBER_WIDTH: usize = 7;
/// A narrower window cuts the lines.
const MIN_WIDTH: usize = 10 + 2 * NUMBER_WIDTH;

const USED: &str = "■";
const FREE: &str = "□";
const AUTO_COMPACT: &str = "◆";

/// The content of a `context` message.
#[derive(Serialize, Deserialize)]
pub(crate) struct ContextCard {
    pub(crate) usage: ContextUsage,
    /// `/context all`: every file, tool and skill on its own line.
    #[serde(default)]
    pub(crate) all: bool,
}

pub(crate) fn render_context_message(
    msg: &DisplayMessage,
    width: u16,
    _diff_mode: crate::config::DiffDisplayMode,
) -> Vec<Line<'static>> {
    match serde_json::from_str::<ContextCard>(&msg.content) {
        Ok(card) => {
            let width = usize::from(width).max(1);
            card.lines(width.max(MIN_WIDTH))
                .iter()
                .map(|line| rayucode_tui_render::truncate_line_with_ellipsis_to_width(line, width))
                .collect()
        }
        Err(error) => {
            crate::logging::warn(&format!("Could not read a context card: {error}"));
            vec![Line::from(
                "The context could not be shown. Try /context again.",
            )]
        }
    }
}

fn color_of(part: PartId) -> Color {
    let (r, g, b) = match part {
        PartId::Summary => (132, 178, 245),
        PartId::Messages => (91, 157, 255),
        PartId::Files => (167, 139, 250),
        PartId::Memories => (150, 170, 190),
        PartId::BuiltInTools => (242, 139, 84),
        PartId::McpTools => (224, 169, 59),
        PartId::Skills => (52, 192, 139),
        PartId::SystemPrompt => (240, 111, 174),
        PartId::InstructionFiles => (92, 200, 215),
    };
    rgb(r, g, b)
}

fn dim() -> Style {
    Style::default().fg(dim_color())
}

fn auto_compact_style() -> Style {
    Style::default().fg(rgb(255, 209, 102))
}

impl ContextCard {
    fn lines(&self, width: usize) -> Vec<Line<'static>> {
        let usage = &self.usage;
        let mut lines = vec![
            Line::from(vec![
                Span::styled("Context", Style::default().bold()),
                Span::styled(
                    format!(" · {}", pretty_model_display_name(&usage.model)),
                    dim(),
                ),
            ]),
            Line::from(usage.headline()),
            Line::default(),
        ];
        lines.extend(self.map_and_list(width));
        let details = self.details(width);
        if !details.is_empty() {
            lines.push(Line::default());
            lines.extend(details);
        }
        lines.push(Line::default());
        if let Some(tip) = &usage.tip {
            lines.extend(wrapped("Tip  ", tip, width));
        }
        let commands = match self.all {
            true => "/compact · /compact <what to keep> · /autocompact 300k",
            false => "/context all · /compact · /compact <what to keep> · /autocompact 300k",
        };
        lines.push(Line::from(Span::styled(fit_text(commands, width), dim())));
        lines
    }

    /// The map on the left and the list next to it, or below it.
    fn map_and_list(&self, width: usize) -> Vec<Line<'static>> {
        let list = self.list(width);
        let columns = [20, 10]
            .into_iter()
            .find(|columns| 2 * columns - 1 + GAP + LIST_WIDTH <= width);
        let Some(columns) = columns else {
            let columns = width.min(40).max(1);
            let mut lines = vec![Line::from(self.map(columns, 1).remove(0))];
            lines.extend(list.into_iter().map(Line::from));
            return lines;
        };
        let map: Vec<_> = self
            .map(columns, MAP_ROWS)
            .into_iter()
            .map(|cells| {
                let mut spans = Vec::with_capacity(cells.len() * 2);
                for cell in cells {
                    spans.push(cell);
                    spans.push(Span::raw(" "));
                }
                spans
            })
            .collect();
        (0..map.len().max(list.len()))
            .map(|row| {
                let mut spans = map
                    .get(row)
                    .cloned()
                    .unwrap_or_else(|| vec![Span::raw(" ".repeat(2 * columns))]);
                if let Some(entry) = list.get(row) {
                    spans.push(Span::raw(" ".repeat(GAP - 1)));
                    spans.extend(entry.clone());
                }
                Line::from(spans)
            })
            .collect()
    }

    /// Rows of cells. Each stands for the same number of tokens.
    fn map(&self, columns: usize, rows: usize) -> Vec<Vec<Span<'static>>> {
        let usage = &self.usage;
        let cells = columns * rows;
        let mut map = vec![Span::styled(FREE, dim()); cells];
        let mut next = 0;
        for (part, count) in cells_of_parts(usage, cells) {
            let style = Style::default().fg(color_of(part));
            map[next..next + count].fill(Span::styled(USED, style));
            next += count;
        }
        if let Some(auto) = &usage.auto_compact
            && usage.window > 0
            && let Some(cell) = map.get_mut((auto.at * cells as u64 / usage.window) as usize)
        {
            *cell = Span::styled(AUTO_COMPACT, auto_compact_style());
        }
        map.chunks(columns).map(<[_]>::to_vec).collect()
    }

    fn list(&self, width: usize) -> Vec<Vec<Span<'static>>> {
        let usage = &self.usage;
        let room = LABEL_WIDTH.min(width.saturating_sub(2 + 2 * NUMBER_WIDTH));
        let entry = |mark: Span<'static>, label: &str, tokens: u64| {
            let label = fit_text(label, room);
            vec![
                mark,
                Span::raw(format!(" {label:<room$}")),
                Span::raw(format!("{:>NUMBER_WIDTH$}", short_tokens(tokens))),
                Span::styled(
                    format!(
                        "{:>NUMBER_WIDTH$}",
                        format!("{:.1}%", usage.percent(tokens))
                    ),
                    dim(),
                ),
            ]
        };
        let mut list: Vec<_> = usage
            .parts
            .iter()
            .map(|part| {
                let mark = Span::styled(USED, Style::default().fg(color_of(part.id)));
                entry(mark, &part.label, part.tokens)
            })
            .collect();
        list.push(entry(Span::styled(FREE, dim()), "Free space", usage.free()));
        if let Some(auto) = &usage.auto_compact {
            let label = match auto.chosen {
                true => "Auto-compact (your choice)",
                false => "Auto-compact at",
            };
            let mark = Span::styled(AUTO_COMPACT, auto_compact_style());
            list.push(entry(mark, label, auto.at));
        }
        list
    }

    /// What the parts consist of: the biggest in one line, or all of them.
    fn details(&self, width: usize) -> Vec<Line<'static>> {
        let shown = self.usage.parts.iter().filter(|part| {
            let one_name_says_it_all = part.items.len() < 2
                && !matches!(
                    part.id,
                    PartId::McpTools | PartId::InstructionFiles | PartId::Files
                );
            !one_name_says_it_all && (self.all || part.id != PartId::BuiltInTools)
        });
        let mut lines = Vec::new();
        for part in shown {
            let title = Span::styled(part.label.clone(), Style::default().bold());
            if self.all {
                if !lines.is_empty() {
                    lines.push(Line::default());
                }
                lines.push(Line::from(title));
                lines.extend(part.items.iter().map(|item| {
                    let tokens = short_tokens(item.tokens);
                    let room = width.saturating_sub(4 + NUMBER_WIDTH).max(1);
                    let name = fit_text(&item.name, room);
                    Line::from(Span::styled(
                        format!("  {tokens:>NUMBER_WIDTH$}  {name}"),
                        dim(),
                    ))
                }));
            } else {
                // In a narrow window there is no room for a second column.
                let column = match width >= 2 * LABEL_WIDTH {
                    true => LABEL_WIDTH + 1,
                    false => part.label.width() + 2,
                };
                let room = width.saturating_sub(column).max(1);
                lines.push(Line::from(vec![
                    title,
                    Span::raw(" ".repeat(column.saturating_sub(part.label.width()))),
                    Span::styled(biggest_items(part, room), dim()),
                ]));
            }
        }
        lines
    }
}

/// How many of `cells` belong to each part. Together they are as much as the
/// used share of the window, and at least one if anything is used.
fn cells_of_parts(usage: &ContextUsage, cells: usize) -> Vec<(PartId, usize)> {
    if usage.window == 0 || usage.used == 0 {
        return Vec::new();
    }
    let per_token = cells as f64 / usage.window as f64;
    let total = ((usage.used as f64 * per_token).round() as usize).clamp(1, cells);
    let share = |part: &ContextPart| part.tokens as f64 / usage.used as f64 * total as f64;
    let mut counts: Vec<_> = usage
        .parts
        .iter()
        .map(|part| (part.id, share(part) as usize, share(part).fract()))
        .collect();
    let mut left = total.saturating_sub(counts.iter().map(|(_, count, _)| count).sum());
    let mut by_rest: Vec<usize> = (0..counts.len()).collect();
    by_rest.sort_by(|a, b| counts[*b].2.total_cmp(&counts[*a].2));
    for index in by_rest {
        if left == 0 {
            break;
        }
        counts[index].1 += 1;
        left -= 1;
    }
    counts
        .into_iter()
        .map(|(part, count, _)| (part, count))
        .collect()
}

/// `src/app.rs 12k · README.md 3.1k · 4 more 1.6k`, as many as fit.
fn biggest_items(part: &ContextPart, width: usize) -> String {
    let entry = |name: &str, tokens: u64| format!("{name} {}", short_tokens(tokens));
    for shown in (1..=part.items.len().min(5)).rev() {
        let (first, rest) = part.items.split_at(shown);
        let mut entries: Vec<_> = first
            .iter()
            .map(|item| entry(&item.name, item.tokens))
            .collect();
        if !rest.is_empty() {
            let more = format!("{} more", rest.len());
            entries.push(entry(&more, rest.iter().map(|item| item.tokens).sum()));
        }
        let text = entries.join(" · ");
        if text.width() <= width {
            return text;
        }
    }
    part.items.first().map_or_else(String::new, |item| {
        fit_text(&entry(&item.name, item.tokens), width)
    })
}

/// The end of a path says more than its beginning, so the middle goes.
fn fit_text(text: &str, width: usize) -> String {
    if text.width() <= width {
        return text.to_string();
    }
    let keep = width.saturating_sub(1);
    let take = |chars: &mut dyn Iterator<Item = char>, room: usize| -> String {
        let mut used = 0;
        chars
            .take_while(|c| {
                used += unicode_width::UnicodeWidthChar::width(*c).unwrap_or(0);
                used <= room
            })
            .collect()
    };
    let start = take(&mut text.chars(), keep / 2);
    let end: String = take(&mut text.chars().rev(), keep - keep / 2)
        .chars()
        .rev()
        .collect();
    format!("{start}…{end}")
}

/// A title, and a text that is wrapped behind it. Commands stand out.
fn wrapped(title: &'static str, text: &str, width: usize) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    let mut row = vec![Span::styled(title, auto_compact_style())];
    let mut indent = title.width();
    // In a narrow window the text goes below its title.
    if width < 30 {
        lines.push(Line::from(std::mem::take(&mut row)));
        indent = 0;
    }
    let room = width - indent;
    let mut used = 0;
    for word in text.split(' ') {
        if used > 0 && used + 1 + word.width() > room {
            let next = vec![Span::raw(" ".repeat(indent))];
            lines.push(Line::from(std::mem::replace(&mut row, next)));
            used = 0;
        }
        if used > 0 {
            row.push(Span::raw(" "));
            used += 1;
        }
        let command = word.starts_with('/') && word.len() > 1;
        let style = match command {
            true => Style::default().fg(accent_color()),
            false => Style::default(),
        };
        row.push(Span::styled(word.to_string(), style));
        used += word.width();
    }
    lines.push(Line::from(row));
    lines
}

#[cfg(test)]
#[path = "context_usage_tests.rs"]
mod tests;
