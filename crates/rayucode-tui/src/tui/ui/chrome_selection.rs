//! Copy-selection snapshot and highlight support for non-transcript TUI chrome:
//! pinned task/todo rows, Rayu working status & tip rows, notifications,
//! queued prompts, swarm strips, blockers, callouts, and footer status bars.

use super::display_width::{clamp_display_col, display_col_slice_copy};
use super::selection_highlight::{selection_bg_for, selection_fg_for};
use super::{TuiState, secondary_render_active};
use crate::tui::{CopySelectionPane, CopySelectionPoint, CopySelectionRange};
use ratatui::prelude::*;
#[cfg(test)]
use std::cell::RefCell;
use std::collections::BTreeMap;
#[cfg(not(test))]
use std::sync::{Mutex, OnceLock};
use unicode_width::UnicodeWidthStr;

#[derive(Clone, Debug)]
struct ChromeRow {
    y: u16,
    area_x: u16,
    area_right: u16,
    content_x: u16,
    text: String,
    width: usize,
}

#[derive(Clone, Debug, Default)]
struct ChromeSelectionState {
    pending_rects: Vec<Rect>,
    rows: Vec<ChromeRow>,
}

#[cfg(test)]
thread_local! {
    static TEST_CHROME_SELECTION: RefCell<ChromeSelectionState> =
        RefCell::new(ChromeSelectionState::default());
}

#[cfg(not(test))]
static CHROME_SELECTION: OnceLock<Mutex<ChromeSelectionState>> = OnceLock::new();

#[cfg(not(test))]
fn chrome_selection_state() -> &'static Mutex<ChromeSelectionState> {
    CHROME_SELECTION.get_or_init(|| Mutex::new(ChromeSelectionState::default()))
}

fn mutate_state(f: impl FnOnce(&mut ChromeSelectionState)) {
    #[cfg(test)]
    {
        TEST_CHROME_SELECTION.with(|state| f(&mut state.borrow_mut()));
    }
    #[cfg(not(test))]
    if let Ok(mut guard) = chrome_selection_state().lock() {
        f(&mut guard);
    }
}

fn with_state_mut<R>(f: impl FnOnce(&mut ChromeSelectionState) -> R) -> Option<R> {
    #[cfg(test)]
    {
        Some(TEST_CHROME_SELECTION.with(|state| f(&mut state.borrow_mut())))
    }
    #[cfg(not(test))]
    {
        let Ok(mut guard) = chrome_selection_state().lock() else {
            return None;
        };
        Some(f(&mut guard))
    }
}

fn with_state<R>(f: impl FnOnce(&ChromeSelectionState) -> R) -> Option<R> {
    #[cfg(test)]
    {
        Some(TEST_CHROME_SELECTION.with(|state| f(&state.borrow())))
    }
    #[cfg(not(test))]
    {
        let Ok(guard) = chrome_selection_state().lock() else {
            return None;
        };
        Some(f(&guard))
    }
}

/// Reset recorded chrome rects and rows at the start of each primary frame.
pub(crate) fn clear() {
    if secondary_render_active() {
        return;
    }
    mutate_state(|state| {
        state.pending_rects.clear();
        state.rows.clear();
    });
}

/// Mark a rendered chrome `Rect` (tasks, working status, tip, notice, footer…)
/// as selectable and copyable for the current frame.
pub(crate) fn record_rect(area: Rect) {
    if secondary_render_active() || area.is_empty() {
        return;
    }
    mutate_state(|state| {
        state.pending_rects.push(area);
    });
}

fn extract_row_from_buffer(
    buffer: &Buffer,
    y: u16,
    area_x: u16,
    area_right: u16,
) -> Option<ChromeRow> {
    let bounds = *buffer.area();
    if y < bounds.y || y >= bounds.bottom() {
        return None;
    }
    let x_start = area_x.max(bounds.x);
    let x_end = area_right.min(bounds.right());
    if x_start >= x_end {
        return None;
    }

    let mut cells: Vec<(u16, &str)> = Vec::with_capacity(usize::from(x_end - x_start));
    let mut x = x_start;
    while x < x_end {
        let Some(cell) = buffer.cell((x, y)) else {
            break;
        };
        let sym = cell.symbol();
        let w = UnicodeWidthStr::width(sym);
        cells.push((x, sym));
        x = x.saturating_add(w.max(1) as u16);
    }

    let is_blank = |sym: &str| sym.is_empty() || sym.chars().all(char::is_whitespace);
    let first = cells.iter().position(|(_, sym)| !is_blank(sym))?;
    let last = cells.iter().rposition(|(_, sym)| !is_blank(sym))?;

    let content_x = cells[first].0;
    let mut text = String::new();
    for (_, sym) in &cells[first..=last] {
        if sym.is_empty() {
            text.push(' ');
        } else {
            text.push_str(sym);
        }
    }
    let width = UnicodeWidthStr::width(text.as_str());
    if width == 0 {
        return None;
    }
    Some(ChromeRow {
        y,
        area_x: x_start,
        area_right: x_end,
        content_x,
        text,
        width,
    })
}

fn highlight_selection_in_buffer(
    buffer: &mut Buffer,
    rows: &[ChromeRow],
    range: CopySelectionRange,
) {
    if range.start.pane != CopySelectionPane::Status || range.end.pane != CopySelectionPane::Status
    {
        return;
    }
    let (start, end) =
        if (range.start.abs_line, range.start.column) <= (range.end.abs_line, range.end.column) {
            (range.start, range.end)
        } else {
            (range.end, range.start)
        };

    for (abs_line, row) in rows.iter().enumerate() {
        if abs_line < start.abs_line || abs_line > end.abs_line {
            continue;
        }
        let sel_start = if abs_line == start.abs_line {
            start.column.min(row.width)
        } else {
            0
        };
        let sel_end = if abs_line == end.abs_line {
            end.column.min(row.width)
        } else {
            row.width
        };
        if sel_end <= sel_start {
            continue;
        }

        let mut x = row.content_x;
        let mut col = 0usize;
        while col < row.width && x < row.area_right {
            let cell_w = buffer
                .cell((x, row.y))
                .map(|c| UnicodeWidthStr::width(c.symbol()).max(1))
                .unwrap_or(1);
            if col < sel_end && col.saturating_add(cell_w) > sel_start {
                for dx in 0..cell_w {
                    let cx = x.saturating_add(dx as u16);
                    if cx >= row.area_right {
                        break;
                    }
                    if let Some(cell) = buffer.cell_mut((cx, row.y)) {
                        let base_bg = (cell.bg != Color::Reset).then_some(cell.bg);
                        let base_fg = (cell.fg != Color::Reset).then_some(cell.fg);
                        cell.bg = selection_bg_for(base_bg);
                        if let Some(fg) = selection_fg_for(base_fg) {
                            cell.fg = fg;
                        }
                    }
                }
            }
            col = col.saturating_add(cell_w);
            x = x.saturating_add(cell_w as u16);
        }
    }
}

/// Snapshot every recorded chrome rect from the rendered buffer in visual
/// top-to-bottom order and paint any active `CopySelectionPane::Status`
/// highlight directly onto the frame buffer.
pub(crate) fn finalize_and_highlight(frame: &mut Frame, app: &dyn TuiState) {
    if secondary_render_active() {
        return;
    }
    let Some(rects) = with_state_mut(|state| std::mem::take(&mut state.pending_rects)) else {
        return;
    };
    if rects.is_empty() {
        return;
    }

    let mut row_spans: BTreeMap<u16, (u16, u16)> = BTreeMap::new();
    for rect in rects {
        if rect.is_empty() {
            continue;
        }
        for y in rect.y..rect.bottom() {
            row_spans
                .entry(y)
                .and_modify(|(min_x, max_right)| {
                    *min_x = (*min_x).min(rect.x);
                    *max_right = (*max_right).max(rect.right());
                })
                .or_insert((rect.x, rect.right()));
        }
    }

    let buffer = frame.buffer_mut();
    let mut rows = Vec::with_capacity(row_spans.len());
    for (y, (area_x, area_right)) in row_spans {
        if let Some(row) = extract_row_from_buffer(buffer, y, area_x, area_right) {
            rows.push(row);
        }
    }

    if let Some(range) = app.copy_selection_range().filter(|r| {
        r.start.pane == CopySelectionPane::Status && r.end.pane == CopySelectionPane::Status
    }) {
        highlight_selection_in_buffer(buffer, &rows, range);
    }

    mutate_state(|state| {
        state.rows = rows;
    });
}

fn point_on_row(abs_line: usize, row: &ChromeRow, column: u16) -> CopySelectionPoint {
    let rel_col = usize::from(column.saturating_sub(row.content_x));
    CopySelectionPoint {
        pane: CopySelectionPane::Status,
        abs_line,
        column: clamp_display_col(&row.text, rel_col),
    }
}

pub(crate) fn point_from_screen(column: u16, row: u16) -> Option<CopySelectionPoint> {
    with_state(|state| {
        state
            .rows
            .iter()
            .enumerate()
            .find(|(_, r)| r.y == row && column >= r.area_x && column < r.area_right)
            .map(|(abs_line, r)| point_on_row(abs_line, r, column))
    })
    .flatten()
}

/// Resolve a drag cursor targeting `CopySelectionPane::Status`, clamping
/// vertical/horizontal overshoot so single-row status bars and multi-band
/// drags select smoothly through line boundaries.
pub(crate) fn drag_point(column: u16, row: u16) -> Option<CopySelectionPoint> {
    with_state(|state| {
        if state.rows.is_empty() {
            return None;
        }
        if let Some((abs_line, r)) = state.rows.iter().enumerate().find(|(_, r)| r.y == row) {
            let col = if column < r.content_x {
                0
            } else if column >= r.area_right {
                r.width
            } else {
                clamp_display_col(&r.text, usize::from(column.saturating_sub(r.content_x)))
            };
            return Some(CopySelectionPoint {
                pane: CopySelectionPane::Status,
                abs_line,
                column: col,
            });
        }
        let first = state.rows.first()?;
        if row < first.y {
            return Some(CopySelectionPoint {
                pane: CopySelectionPane::Status,
                abs_line: 0,
                column: 0,
            });
        }
        let last_idx = state.rows.len().saturating_sub(1);
        let last = state.rows.last()?;
        if row > last.y {
            return Some(CopySelectionPoint {
                pane: CopySelectionPane::Status,
                abs_line: last_idx,
                column: last.width,
            });
        }
        // In a vertical gap between two chrome bands: snap to the end of the
        // nearest chrome row above the pointer.
        let above_idx = state.rows.iter().rposition(|r| r.y < row).unwrap_or(0);
        let above = state.rows.get(above_idx)?;
        Some(CopySelectionPoint {
            pane: CopySelectionPane::Status,
            abs_line: above_idx,
            column: above.width,
        })
    })
    .flatten()
}

pub(crate) fn first_visible_point() -> Option<CopySelectionPoint> {
    with_state(|state| {
        (!state.rows.is_empty()).then_some(CopySelectionPoint {
            pane: CopySelectionPane::Status,
            abs_line: 0,
            column: 0,
        })
    })
    .flatten()
}

pub(crate) fn line_text(abs_line: usize) -> Option<String> {
    with_state(|state| state.rows.get(abs_line).map(|r| r.text.clone())).flatten()
}

pub(crate) fn line_count() -> Option<usize> {
    with_state(|state| state.rows.len())
}

pub(crate) fn selection_text(range: CopySelectionRange) -> Option<String> {
    if range.start.pane != CopySelectionPane::Status || range.end.pane != CopySelectionPane::Status
    {
        return None;
    }
    let (start, end) =
        if (range.start.abs_line, range.start.column) <= (range.end.abs_line, range.end.column) {
            (range.start, range.end)
        } else {
            (range.end, range.start)
        };
    with_state(|state| {
        if start.abs_line >= state.rows.len() || end.abs_line >= state.rows.len() {
            return None;
        }
        let mut out = String::new();
        for abs_line in start.abs_line..=end.abs_line {
            if abs_line > start.abs_line {
                out.push('\n');
            }
            let row = state.rows.get(abs_line)?;
            let start_col = if abs_line == start.abs_line {
                clamp_display_col(&row.text, start.column)
            } else {
                0
            };
            let end_col = if abs_line == end.abs_line {
                clamp_display_col(&row.text, end.column)
            } else {
                row.width
            };
            if end_col < start_col {
                continue;
            }
            out.push_str(display_col_slice_copy(&row.text, start_col, end_col));
        }
        Some(out)
    })
    .flatten()
}

pub(crate) fn selection_metrics(range: CopySelectionRange) -> Option<(usize, usize)> {
    let text = selection_text(range)?;
    Some((text.chars().count(), text.split('\n').count().max(1)))
}
