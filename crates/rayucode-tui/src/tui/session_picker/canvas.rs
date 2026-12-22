//! Full conversation canvas with a bounded session card. The search is typed in
//! the message box line, where the eyes and hands already are.
use super::*;

pub(super) fn panel_area(area: Rect) -> Rect {
    if area.width == 0 || area.height == 0 {
        return Rect::new(area.x, area.y, 0, 0);
    }
    let width = ((area.width as u32 * 36 / 100) as u16)
        .clamp(30, 52)
        .min(area.width.saturating_sub(12).max(1));
    // Leave the model rule and both footer rows outside the selection card.
    let footer = (if area.height >= 10 { 5 } else { 4 }).min(area.height.saturating_sub(1));
    let min_top = 5.min(area.height.saturating_sub(footer + 4));
    let available = area.height - min_top - footer;
    let height = ((area.height as u32 * 4 / 5) as u16).max(6).min(available);
    let top = ((area.height - height) / 2).clamp(min_top, area.height - footer - height);
    Rect::new(
        area.right()
            .saturating_sub(width + area.width.saturating_sub(width).min(2)),
        area.y + top,
        width,
        height,
    )
}

impl SessionPicker {
    pub(super) fn render_resume_canvas(&mut self, frame: &mut Frame) {
        let area = frame.area();
        frame.render_widget(Clear, area);
        self.poll_preview_load();
        self.ensure_selected_preview_loading();
        let panel = panel_area(area);
        self.reserved_panel_area = Some(panel);
        self.last_preview_area = Some(area);
        self.search_row = None;
        self.render_preview(frame, area);
        self.render_search_row(frame, area);

        // Painting the card last leaves the underlying session's wrapping and
        // scroll unchanged.
        frame.render_widget(Clear, panel);
        let banner_rows = u16::from(self.crashed_sessions.is_some() && panel.height > 5);
        if banner_rows > 0 {
            self.render_crash_banner(frame, Rect { height: 1, ..panel });
        }
        let list = Rect {
            y: panel.y + banner_rows,
            height: panel.height.saturating_sub(banner_rows),
            ..panel
        };
        self.last_list_area = Some(list);
        self.render_session_list(frame, list);
        self.render_claude_takeover_confirmation(frame);
        crate::tui::khmer_text::keep_panel_whole(frame.buffer_mut(), panel);
    }

    fn render_search_row(&self, frame: &mut Frame, area: Rect) {
        // With no session selected there is no message box to take over.
        let row = self
            .search_row
            .unwrap_or_else(|| Rect::new(area.x, area.bottom().saturating_sub(4), area.width, 1))
            .intersection(area);
        if row.is_empty() {
            return;
        }
        let row = Rect { height: 1, ..row };
        let accent = Style::default().fg(rgb(186, 139, 255));
        let muted = Style::default().fg(rgb(130, 130, 145));
        frame.render_widget(Clear, row);
        if self.search_query.is_empty() {
            let line = if self.search_active {
                Line::from(vec![
                    Span::styled("🔍 ", accent),
                    Span::styled("▎", accent),
                    Span::styled(search_placeholder(row.width), muted),
                ])
            } else {
                Line::from(vec![
                    Span::styled("/ ", accent),
                    Span::styled("Search chats", muted),
                ])
            };
            let line = rayucode_tui_render::truncate_line_with_ellipsis_to_width(
                &line,
                row.width as usize,
            );
            frame.render_widget(Paragraph::new(line), row);
            return;
        }
        frame.render_widget(Paragraph::new(Span::styled("🔍 ", accent)), row);
        let start = row.x + 3.min(row.width);
        // One column stays free for the caret.
        let end = crate::tui::khmer_text::draw_typed_text(
            frame.buffer_mut(),
            (start, row.y),
            (row.right() - start).saturating_sub(1),
            &self.search_query,
            Style::default()
                .fg(rayucode_tui_style::theme::ai_text())
                .add_modifier(Modifier::BOLD),
        );
        if self.search_active && end < row.right() {
            crate::tui::khmer_text::hide_waiting_sign(frame.buffer_mut(), (end, row.y), start);
            frame.buffer_mut()[(end, row.y)]
                .set_symbol("▎")
                .set_style(accent);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resume_card_uses_eighty_percent_height_when_it_fits_above_the_composer() {
        for height in [40, 50, 80, 100, 160] {
            let area = Rect::new(3, 7, 120, height);
            let panel = panel_area(area);
            assert_eq!(panel.height, (height * 4 / 5).min(height - 10));
            assert_eq!(panel.y - area.y, ((height - panel.height) / 2).max(5));
            assert!(panel.x > area.x + area.width / 2);
        }
    }

    #[test]
    fn search_placeholder_never_shows_a_cut_wording() {
        assert_eq!(
            search_placeholder(60),
            "Search chats by name, folder or message"
        );
        assert_eq!(search_placeholder(42), "Search by name or message");
        assert_eq!(search_placeholder(20), "Search chats");
        assert_eq!(search_placeholder(8), "");
    }

    #[test]
    fn resume_card_stays_within_small_terminal_bounds() {
        for width in 0..65 {
            for height in 0..50 {
                let area = Rect::new(3, 7, width, height);
                let panel = panel_area(area);
                assert!(panel.x >= area.x && panel.right() <= area.right());
                assert!(panel.y >= area.y && panel.bottom() <= area.bottom());
                if width > 0 && height >= 8 {
                    assert!(panel.height >= 4);
                    assert!(panel.bottom() <= area.bottom() - 4);
                }
                if width > 0 && height >= 10 {
                    assert!(panel.bottom() <= area.bottom() - 5);
                }
                if width > 0 && height >= 14 {
                    assert!(panel.y >= area.y + 5);
                }
            }
        }
    }
}
