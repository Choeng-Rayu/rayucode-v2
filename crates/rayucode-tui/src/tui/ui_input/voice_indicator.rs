use super::*;

/// Header row above the composer while voice input is active:
/// `● 0:07 ▁▂▅▇▆▃▂▁▂▄… · Ctrl+Space send · Esc cancel`. The waveform fills the
/// width left after the label and hint, newest sample on the right, colored
/// by loudness. Never wraps: the hint is dropped first, then the waveform
/// shrinks.
pub(super) fn voice_waveform_line(
    preview: &crate::tui::VoiceComposerPreview,
    width: usize,
) -> Line<'static> {
    use unicode_width::UnicodeWidthStr;
    const BARS: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
    let mut spans: Vec<Span<'static>> = Vec::new();
    if !preview.recording {
        let dots = ["◌", "◍", "●", "◍"];
        let phase = (std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() / 250)
            .unwrap_or(0)
            % dots.len() as u128) as usize;
        let mut text = format!("  {} Transcribing…", dots[phase]);
        if !preview.hint.is_empty() {
            text.push_str(" · ");
            text.push_str(&preview.hint);
        }
        let text = truncate_cells(&text, width);
        spans.push(Span::styled(
            text,
            Style::default().fg(rgb(140, 200, 255)).bold(),
        ));
        return Line::from(spans);
    }
    let label = format!(
        "  ● {}:{:02} ",
        preview.elapsed_secs / 60,
        preview.elapsed_secs % 60
    );
    let hint = if preview.hint.is_empty() {
        String::new()
    } else {
        format!("  {}", preview.hint)
    };
    let label_w = label.width();
    let mut hint_w = hint.width();
    if label_w + hint_w + 8 > width {
        hint_w = 0;
    }
    let wave_w = width.saturating_sub(label_w + hint_w).min(48);
    spans.push(Span::styled(
        truncate_cells(&label, width),
        Style::default().fg(rgb(255, 110, 110)).bold(),
    ));
    if wave_w > 0 {
        let levels = &preview.levels;
        let start = levels.len().saturating_sub(wave_w);
        let pad = wave_w.saturating_sub(levels.len() - start);
        if pad > 0 {
            spans.push(Span::styled(
                "·".repeat(pad),
                Style::default().fg(rgb(70, 70, 80)),
            ));
        }
        for level in &levels[start..] {
            let h = voice_level_height(*level);
            let glyph = BARS[(h * 7.0).round() as usize];
            // Quiet bars recede, loud bars glow warm.
            let color = rgb(
                (110.0 + 145.0 * h) as u8,
                (150.0 - 40.0 * h) as u8,
                (190.0 - 80.0 * h) as u8,
            );
            spans.push(Span::styled(glyph.to_string(), Style::default().fg(color)));
        }
    }
    if hint_w > 0 {
        spans.push(Span::styled(hint, Style::default().fg(dim_color())));
    }
    Line::from(spans)
}

pub(super) fn send_mode_indicator(app: &dyn TuiState) -> (&'static str, Color) {
    let mode = composer_mode(app.input(), app.is_remote_mode());
    if mode.is_shell() {
        ("$", shell_mode_color())
    } else if app.next_prompt_new_session_armed() {
        ("↗", rgb(120, 200, 255))
    } else if app.queue_mode() {
        ("⏳", queued_color())
    } else if let Some(ref conn) = app.connection_type() {
        let lower = conn.to_lowercase();
        if lower.contains("websocket") {
            ("󰌘", rgb(100, 200, 180))
        } else if lower.contains("subprocess") || lower.contains("cli") {
            ("󰆍", rgb(180, 160, 220))
        } else {
            ("󰖟", rgb(140, 180, 255))
        }
    } else {
        ("", asap_color())
    }
}

pub(super) fn draw_send_mode_indicator(frame: &mut Frame, app: &dyn TuiState, area: Rect) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let indicator_area = Rect {
        x: area.x,
        y: area.y + area.height.saturating_sub(1),
        width: area.width,
        height: 1,
    };

    let (icon, color) = send_mode_indicator(app);
    if !icon.is_empty() {
        let line = Line::from(Span::styled(icon, Style::default().fg(color)));
        let paragraph = Paragraph::new(line).alignment(Alignment::Right);
        frame.render_widget(paragraph, indicator_area);
    }
}
