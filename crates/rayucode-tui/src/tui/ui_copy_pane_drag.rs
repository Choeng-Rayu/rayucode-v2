use super::*;

pub(crate) fn copy_pane_vertical_edge_point(
    pane: crate::tui::CopySelectionPane,
    column: u16,
    row: u16,
) -> Option<(crate::tui::CopySelectionPoint, bool)> {
    if pane == crate::tui::CopySelectionPane::Status {
        return None;
    }
    let snapshot = copy_snapshot_for_pane(pane)?;
    let area = snapshot.content_area;
    if area.width == 0 || area.height == 0 {
        return None;
    }

    // Browser-style edge auto-scroll: terminals clamp the mouse to the visible
    // viewport, so a drag that "leaves" the top/bottom of the pane is reported on
    // the boundary row itself. We additionally treat a small band near each edge
    // as a hot zone, so dragging *near* (not just exactly onto) the top/bottom
    // keeps pulling in more transcript, just like dragging a selection toward the
    // edge of a browser window. The horizontal position is clamped into the pane
    // so the selection extends no matter where along the edge the cursor sits.
    let last_row = area.y.saturating_add(area.height).saturating_sub(1);
    // A composer can be only a few rows tall. Keep its interior precise and
    // engage scrolling only on the actual boundary rows.
    let zone = if pane == crate::tui::CopySelectionPane::Input {
        0
    } else {
        edge_autoscroll_zone_rows(area.height)
    };
    let top_trigger = area.y.saturating_add(zone);
    let bottom_trigger = last_row.saturating_sub(zone);
    // Only engage the hot zone when there is actually more transcript to pull in
    // that direction. Otherwise dragging into the bottom band while the view is
    // already pinned to the end (the common case) would snap the selection to the
    // last visible line and fight precise highlighting of the bottom rows. When
    // there is nothing to scroll, fall through (`None`) so the caller extends the
    // selection to the exact cell under the cursor instead.
    let can_scroll_up = snapshot.scroll > 0;
    let can_scroll_down = snapshot.visible_end < snapshot.wrapped_plain_line_count();
    let (edge_row, upward) = if row <= top_trigger && can_scroll_up {
        (area.y, true)
    } else if row >= bottom_trigger && can_scroll_down {
        (last_row, false)
    } else {
        return None;
    };

    let clamped_col = column.clamp(area.x, area.x.saturating_add(area.width).saturating_sub(1));

    copy_point_from_snapshot(&snapshot, clamped_col, edge_row).map(|point| (point, upward))
}

/// Resolve the selection point for a drag at `(column, row)`, clamping vertical
/// overshoot to the nearest in-bounds line edge.
///
/// Terminals report a drag that "leaves" the pane on the boundary row, but a
/// drag *into the empty space below the last content line* (common with short
/// transcripts that leave blank rows underneath) lands on a row that maps to no
/// line at all, so `copy_point_from_screen` returns `None`. Native terminal and
/// browser selection treat that as "select through the end of the last line".
/// This mirrors that: dragging below the last visible line snaps to the end of
/// that line, and dragging above the first visible line snaps to its start, so
/// the boundary line is fully covered even when there is nothing more to scroll.
pub(crate) fn copy_pane_drag_point(
    pane: crate::tui::CopySelectionPane,
    column: u16,
    row: u16,
) -> Option<crate::tui::CopySelectionPoint> {
    if pane == crate::tui::CopySelectionPane::Status {
        return chrome_selection::drag_point(column, row);
    }
    let snapshot = copy_snapshot_for_pane(pane)?;
    let area = snapshot.content_area;
    if area.width == 0 || area.height == 0 {
        return None;
    }

    // A direct hit on a real line wins: precise per-cell selection.
    if let Some(point) = copy_point_from_snapshot(&snapshot, column, row) {
        return Some(point);
    }

    let line_count = snapshot.wrapped_plain_line_count();
    if line_count == 0 {
        return None;
    }
    let last_line = line_count.saturating_sub(1);
    let last_visible_line = snapshot.visible_end.saturating_sub(1).min(last_line);
    let first_visible_line = snapshot.scroll.min(last_line);

    let last_row = area.y.saturating_add(area.height).saturating_sub(1);
    let clamped_col = column.clamp(area.x, area.x.saturating_add(area.width).saturating_sub(1));

    // Below the visible content: snap to the end of the last visible line.
    if row >= last_row {
        let text = snapshot.wrapped_plain_line(last_visible_line).unwrap_or("");
        return Some(crate::tui::CopySelectionPoint {
            pane,
            abs_line: last_visible_line,
            column: line_display_width(text),
        });
    }

    // Above the visible content: snap to the start of the first visible line.
    if row <= area.y {
        return Some(crate::tui::CopySelectionPoint {
            pane,
            abs_line: first_visible_line,
            column: snapshot
                .wrapped_copy_offset(first_visible_line)
                .unwrap_or(0),
        });
    }

    // Interior row that maps to no line (e.g. a blank gap row between/after
    // content within the visible band): fall back to the boundary-clamped point.
    copy_point_from_snapshot(&snapshot, clamped_col, row.clamp(area.y, last_row)).or(Some(
        crate::tui::CopySelectionPoint {
            pane,
            abs_line: last_visible_line,
            column: line_display_width(
                snapshot.wrapped_plain_line(last_visible_line).unwrap_or(""),
            ),
        },
    ))
}

fn copy_pane_line_text(pane: crate::tui::CopySelectionPane, abs_line: usize) -> Option<String> {
    copy_snapshot_for_pane(pane)?
        .wrapped_plain_line(abs_line)
        .map(str::to_owned)
}

pub(crate) fn copy_viewport_line_text(abs_line: usize) -> Option<String> {
    copy_pane_line_text(crate::tui::CopySelectionPane::Chat, abs_line)
}

pub(crate) fn side_pane_line_text(abs_line: usize) -> Option<String> {
    copy_pane_line_text(crate::tui::CopySelectionPane::SidePane, abs_line)
}

pub(crate) fn input_pane_line_text(abs_line: usize) -> Option<String> {
    copy_pane_line_text(crate::tui::CopySelectionPane::Input, abs_line)
}

pub(crate) fn status_pane_line_text(abs_line: usize) -> Option<String> {
    chrome_selection::line_text(abs_line)
}

fn copy_pane_line_count(pane: crate::tui::CopySelectionPane) -> Option<usize> {
    Some(copy_snapshot_for_pane(pane)?.wrapped_plain_line_count())
}

pub(crate) fn copy_viewport_line_count() -> Option<usize> {
    copy_pane_line_count(crate::tui::CopySelectionPane::Chat)
}

pub(crate) fn side_pane_line_count() -> Option<usize> {
    copy_pane_line_count(crate::tui::CopySelectionPane::SidePane)
}

pub(crate) fn input_pane_line_count() -> Option<usize> {
    copy_pane_line_count(crate::tui::CopySelectionPane::Input)
}

pub(crate) fn status_pane_line_count() -> Option<usize> {
    chrome_selection::line_count()
}

pub(crate) fn copy_viewport_visible_range() -> Option<(usize, usize)> {
    let snapshot = copy_snapshot_for_pane(crate::tui::CopySelectionPane::Chat)?;
    Some((snapshot.scroll, snapshot.visible_end))
}

#[cfg(test)]
pub(crate) fn side_pane_visible_range() -> Option<(usize, usize)> {
    let snapshot = copy_snapshot_for_pane(crate::tui::CopySelectionPane::SidePane)?;
    Some((snapshot.scroll, snapshot.visible_end))
}

pub(crate) fn copy_pane_first_visible_point(
    pane: crate::tui::CopySelectionPane,
) -> Option<crate::tui::CopySelectionPoint> {
    if pane == crate::tui::CopySelectionPane::Status {
        return chrome_selection::first_visible_point();
    }
    let snapshot = copy_snapshot_for_pane(pane)?;
    if snapshot.scroll >= snapshot.visible_end
        || snapshot.scroll >= snapshot.wrapped_plain_line_count()
    {
        return None;
    }
    Some(crate::tui::CopySelectionPoint {
        pane,
        abs_line: snapshot.scroll,
        column: 0,
    })
}

pub(crate) fn copy_selection_text(range: crate::tui::CopySelectionRange) -> Option<String> {
    if range.start.pane != range.end.pane {
        return None;
    }
    if range.start.pane == crate::tui::CopySelectionPane::Status {
        return chrome_selection::selection_text(range);
    }
    let snapshot = copy_snapshot_for_pane(range.start.pane)?;
    let (start, end) =
        if (range.start.abs_line, range.start.column) <= (range.end.abs_line, range.end.column) {
            (range.start, range.end)
        } else {
            (range.end, range.start)
        };

    if start.abs_line >= snapshot.wrapped_plain_line_count()
        || end.abs_line >= snapshot.wrapped_plain_line_count()
    {
        return None;
    }

    let text = copy_selection::copy_selection_text_any(&snapshot, start, end)?;
    if start.pane == crate::tui::CopySelectionPane::Input {
        // The message box records packed Khmer text.
        return Some(crate::tui::khmer_text::unpack(&text));
    }
    Some(text)
}

/// Compute `(char_count, line_count)` for the current copy selection without
/// allocating the full joined selection string. Mirrors `copy_selection_text`
/// so the status line "N chars · M lines" matches what would be copied, but is
/// allocation-free so it can run cheaply on every render frame / drag move.
pub(crate) fn copy_selection_metrics(
    range: crate::tui::CopySelectionRange,
) -> Option<(usize, usize)> {
    if range.start.pane != range.end.pane {
        return None;
    }
    if range.start.pane == crate::tui::CopySelectionPane::Status {
        return chrome_selection::selection_metrics(range);
    }
    if range.start.pane == crate::tui::CopySelectionPane::Input {
        // Count the typed text, not the packed text it is recorded as.
        let text = copy_selection_text(range)?;
        return Some((text.chars().count(), text.split('\n').count().max(1)));
    }
    let snapshot = copy_snapshot_for_pane(range.start.pane)?;
    let (start, end) =
        if (range.start.abs_line, range.start.column) <= (range.end.abs_line, range.end.column) {
            (range.start, range.end)
        } else {
            (range.end, range.start)
        };

    if start.abs_line >= snapshot.wrapped_plain_line_count()
        || end.abs_line >= snapshot.wrapped_plain_line_count()
    {
        return None;
    }

    if let Some(metrics) =
        copy_selection::copy_selection_metrics_from_raw_lines(&snapshot, start, end)
    {
        return Some(metrics);
    }

    // Fallback for selections that start on unmapped chrome. Rare, so the
    // allocation is acceptable and keeps metrics identical to copied text.
    let text = copy_selection::copy_selection_text_from_wrapped_lines(&snapshot, start, end)?;
    Some((text.chars().count(), text.split('\n').count().max(1)))
}
