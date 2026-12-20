use ratatui::prelude::*;

pub(crate) const SIDE_PANEL_DISMISSED_HINT: &str = "Side panel hidden. Alt+M brings it back";

thread_local! {
    static RESTORE_AREA: std::cell::Cell<Option<Rect>> = const { std::cell::Cell::new(None) };
}

pub(crate) fn side_panel_restore_area() -> Option<Rect> {
    RESTORE_AREA.with(|area| area.get())
}

// Share the existing status-notice lifetime rather than leaving a permanent
// header control after dismissal. Record the rendered bounds so mouse handling
// cannot activate a clipped button on narrow terminals.
pub(crate) fn draw_side_panel_restore(frame: &mut ratatui::Frame, app: &dyn crate::tui::TuiState) {
    RESTORE_AREA.with(|area| area.set(None));
    let area = frame.area();
    let label = "[show side panel]";
    if app.status_notice().as_deref() != Some(SIDE_PANEL_DISMISSED_HINT)
        || area.width < label.len() as u16
        || area.height == 0
    {
        return;
    }
    let target = Rect::new(
        area.right() - label.len() as u16,
        area.y,
        label.len() as u16,
        1,
    );
    frame.render_widget(
        ratatui::widgets::Paragraph::new(label)
            .style(Style::default().fg(super::theme_support::accent_color())),
        target,
    );
    RESTORE_AREA.with(|area| area.set(Some(target)));
}

pub(crate) use rayucode_tui_render::chrome::{
    align_if_unset, centered_content_block_width, left_aligned_content_inset,
    left_pad_lines_to_block_width,
};
pub(super) use rayucode_tui_render::chrome::{clear_area, draw_right_rail_chrome};

pub(super) fn right_rail_border_style(focused: bool, focus_color: Color) -> Style {
    rayucode_tui_render::chrome::right_rail_border_style(
        focused,
        focus_color,
        super::theme_support::dim_color(),
    )
}

/// Keep the visible dismiss label and its mouse target identical in split and
/// fullscreen layouts. Match the minimum size of the side-panel renderer.
pub(crate) fn side_panel_dismiss_area(area: Rect) -> Option<Rect> {
    (area.width >= 10 && area.height >= 3)
        .then(|| Rect::new(area.right().saturating_sub(8), area.y, 8, 1))
}

/// Clickable ` [o] editor` control directly to the left of ` [close]` in the
/// side-panel header when viewing a local file and width allows it cleanly.
pub(crate) fn side_panel_open_editor_area(area: Rect) -> Option<Rect> {
    const LABEL_WIDTH: u16 = 11; // " [o] editor"
    const CLOSE_WIDTH: u16 = 8; // " [close]"
    (area.width >= 26 && area.height >= 3).then(|| {
        Rect::new(
            area.right().saturating_sub(CLOSE_WIDTH + LABEL_WIDTH),
            area.y,
            LABEL_WIDTH,
            1,
        )
    })
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_side_panel_markdown(
    frame: &mut ratatui::Frame,
    area: Rect,
    app: &dyn crate::tui::TuiState,
    snapshot: &crate::side_panel::SidePanelSnapshot,
    scroll: usize,
    focused: bool,
    centered: bool,
) {
    super::pinned_ui::draw_side_panel_markdown(
        frame, area, app, snapshot, scroll, focused, centered,
    );
    let can_open_in_editor = !crate::tui::is_ssh_remote()
        && snapshot
            .focused_page()
            .is_some_and(|page| !page.file_path.trim().is_empty());
    if can_open_in_editor && let Some(editor_area) = side_panel_open_editor_area(area) {
        frame.render_widget(
            ratatui::widgets::Paragraph::new(" [o] editor")
                .style(Style::default().fg(super::theme_support::file_link_color())),
            editor_area,
        );
    }
    if let Some(close_area) = side_panel_dismiss_area(area) {
        frame.render_widget(
            ratatui::widgets::Paragraph::new(" [close]")
                .style(Style::default().fg(super::theme_support::accent_color())),
            close_area,
        );
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub(super) struct ToolRowsKey {
    pub(super) expanded: bool,
    pub(super) expanded_tool_outputs_version: u64,
    pub(super) theme_preset_id: u8,
    pub(super) working_dir_hash: u64,
}

impl ToolRowsKey {
    pub(super) fn new(app: &dyn crate::tui::TuiState) -> Self {
        let working_dir_hash = app
            .working_dir()
            .as_deref()
            .map_or(0, super::hash_text_for_cache);
        Self {
            expanded: app.transcript_view().is_some(),
            expanded_tool_outputs_version: app
                .rich_display_ui()
                .map_or(0, |ui| ui.expanded_tool_outputs_version),
            theme_preset_id: rayucode_tui_style::active_theme_cache_key(),
            working_dir_hash,
        }
    }
}

/// Shared side-pane width formula used both when laying out the right rail
/// and when pre-computing wrapped `:line` scroll offsets before the first draw.
pub(crate) fn compute_side_pane_width(available_width: u16, pane_ratio: u8) -> Option<u16> {
    const MIN_DIFF_WIDTH: u16 = 30;
    const MIN_CHAT_WIDTH: u16 = 20;
    let effective_ratio = pane_ratio.clamp(25, 100) as u32;
    let max_diff = available_width.saturating_sub(MIN_CHAT_WIDTH);
    if max_diff < MIN_DIFF_WIDTH {
        return None;
    }
    Some(
        (((available_width as u32 * effective_ratio) / 100) as u16)
            .max(MIN_DIFF_WIDTH)
            .min(max_diff),
    )
}

/// Resolve an exact un-clamped chat cell `(abs_line, display_col)` inside the
/// visible chat content area, returning `None` for clicks in blank centering
/// margins or past the end of the line.
fn exact_chat_hit_cell(
    column: u16,
    row: u16,
) -> Option<(std::sync::Arc<super::PreparedChatFrame>, usize, usize)> {
    let snapshot = super::copy_snapshot_for_pane(crate::tui::CopySelectionPane::Chat)?;
    let area = snapshot.content_area;
    if row < area.y
        || row >= area.y.saturating_add(area.height)
        || column < area.x
        || column >= area.x.saturating_add(area.width)
    {
        return None;
    }
    let rel_row = row.saturating_sub(area.y) as usize;
    let abs_line = snapshot.scroll.saturating_add(rel_row);
    if abs_line >= snapshot.visible_end || abs_line >= snapshot.wrapped_plain_line_count() {
        return None;
    }
    let left_margin = snapshot.left_margins.get(rel_row).copied().unwrap_or(0);
    let content_x = area.x.saturating_add(left_margin);
    if column < content_x {
        return None;
    }
    let exact_col = usize::from(column - content_x);
    let super::CopyViewportData::ChatFrame { prepared } = snapshot.data else {
        return None;
    };
    Some((prepared, abs_line, exact_col))
}

/// Hit-test per-tool inline expand/collapse controls (Bash output and inline diffs).
pub(crate) fn tool_toggle_target_from_screen(column: u16, row: u16) -> Option<String> {
    let (prepared, abs_line, col) = exact_chat_hit_cell(column, row)?;
    prepared
        .tool_toggles
        .iter()
        .find(|toggle| {
            toggle.abs_line == abs_line
                && col >= toggle.col_start
                && col < toggle.col_start.saturating_add(toggle.col_width)
        })
        .map(|toggle| toggle.tool_key.clone())
}

/// Hit-test clickable file paths registered across assistant prose, inline code,
/// tool headers, and inline diff headers.
pub(crate) fn file_link_target_from_screen(
    column: u16,
    row: u16,
) -> Option<(String, Option<usize>)> {
    let (prepared, abs_line, col) = exact_chat_hit_cell(column, row)?;
    prepared
        .file_links
        .iter()
        .find(|link| {
            link.abs_line == abs_line
                && col >= link.col_start
                && col < link.col_start.saturating_add(link.col_width)
        })
        .map(|link| (link.path.clone(), link.line_number))
}
