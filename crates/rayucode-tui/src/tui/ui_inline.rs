use super::*;
use ratatui::widgets::{Block, BorderType, Borders, Paragraph};
use rayucode_tui_style::theme::{selection_bg_color, success_color};
use unicode_width::UnicodeWidthStr;

fn inline_view_display_width(text: &str) -> usize {
    UnicodeWidthStr::width(text)
}

/// A list of choices above the message box, which is not used meanwhile.
pub(super) enum SettingPicker<'a> {
    Theme(usize),
    KhmerFont(crate::tui::FontPickerView<'a>),
    Exit(crate::tui::ExitDialogView<'a>),
}

/// Joined letters, letters below and vowels in front: what terminals get wrong.
const KHMER_SAMPLE: &str = "ភាសាខ្មែរ ខ្ញុំ ស្រុក ប្រាសាទ ហើយ";
/// Columns of the names of the letters, before the sample.
const LETTERS_NAME_WIDTH: u16 = 23;
/// Room for a name and its sample on one row.
const SAMPLE_ON_ROW_WIDTH: u16 = LETTERS_NAME_WIDTH + 34;

impl<'a> SettingPicker<'a> {
    pub(super) fn open(app: &'a dyn TuiState) -> Option<Self> {
        if let Some(view) = app.exit_dialog() {
            return Some(Self::Exit(view));
        }
        if let Some(view) = app.font_picker() {
            return Some(Self::KhmerFont(view));
        }
        app.theme_picker_selected().map(Self::Theme)
    }

    pub(super) fn rows(&self, width: u16) -> u16 {
        match self {
            Self::Exit(view) => exit_dialog_lines(view).len() as u16,
            Self::Theme(_) => rayucode_tui_style::ALL_THEME_PRESETS.len() as u16 + 1,
            Self::KhmerFont(crate::tui::FontPickerView { note, .. }) => {
                khmer_font_rows(width, note_lines(note, width).len())
            }
        }
    }

    pub(super) fn draw(&self, frame: &mut Frame, area: Rect) {
        if area.is_empty() {
            return;
        }
        match self {
            Self::Exit(view) => draw_exit_dialog(frame, area, view),
            Self::Theme(selected) => draw_theme_picker(frame, area, *selected),
            Self::KhmerFont(view) => draw_khmer_font_picker(frame, area, *view),
        }
    }
}

/// The rows of the dialog. Choices have their number.
fn exit_dialog_lines(view: &crate::tui::ExitDialogView<'_>) -> Vec<(Option<usize>, Line<'static>)> {
    const MAX_TASKS: usize = 3;
    let dim = Style::default().fg(dim_color());
    let accent = Style::default().fg(accent_color()).bold();
    let mut lines = vec![
        (None, Line::default()),
        (None, Line::styled("Background work is running", accent)),
    ];
    for task in view.tasks.iter().take(MAX_TASKS) {
        let task =
            crate::tui::khmer_text::pack(&task.split_whitespace().collect::<Vec<_>>().join(" "));
        let line = vec![
            Span::styled("● ", Style::default().fg(success_color())),
            Span::raw(task),
        ];
        lines.push((None, Line::from(line)));
    }
    if view.tasks.len() > MAX_TASKS {
        let more = format!("  +{} more", view.tasks.len() - MAX_TASKS);
        lines.push((None, Line::styled(more, dim)));
    }
    lines.push((None, Line::default()));
    for (index, choice) in view.choices.iter().enumerate() {
        let (marker, style) = if index == view.selected {
            ("❯", accent.bg(selection_bg_color()))
        } else {
            (" ", Style::default())
        };
        let line = Line::styled(format!("{marker} {}. {choice}", index + 1), style);
        lines.push((Some(index), line));
    }
    lines.push((None, Line::default()));
    let keys = "↑↓ or click · Enter confirm · Esc stay";
    lines.push((None, Line::styled(format!("  {keys}"), dim)));
    lines
}

fn draw_exit_dialog(frame: &mut Frame, area: Rect, view: &crate::tui::ExitDialogView<'_>) {
    let mut lines = exit_dialog_lines(view);
    // Without room for all, free rows go first, then the names of the tasks.
    let height = usize::from(area.height);
    if lines.len() > height {
        lines.retain(|(_, line)| line.width() > 0);
    }
    if lines.len() > height {
        lines.retain(|(choice, _)| choice.is_some());
        let above = (view.selected + 1).saturating_sub(height);
        lines.drain(..above);
    }
    for (y, (choice, line)) in (area.y..area.bottom()).zip(lines) {
        let row = Rect::new(area.x, y, area.width, 1);
        if let Some(index) = choice {
            super::add_font_picker_row(row, index);
            if index == view.selected {
                let back = Style::default().bg(selection_bg_color());
                frame.buffer_mut().set_style(row, back);
            }
        }
        let line = truncate_line_with_ellipsis_to_width(&line, area.width.into());
        frame.render_widget(Paragraph::new(line), row);
    }
}

fn note_lines(note: &str, width: u16) -> Vec<Line<'static>> {
    if note.is_empty() {
        return Vec::new();
    }
    // Wrapping keeps the style of the text, not that of the line.
    let note = Span::styled(note.to_string(), Style::default().fg(dim_color()));
    crate::tui::markdown::wrap_line(Line::from(note), width.into())
}

fn draw_khmer_font_picker(frame: &mut Frame, area: Rect, view: crate::tui::FontPickerView<'_>) {
    let crate::tui::FontPickerView {
        selected,
        in_use,
        note,
        instead_of_samples,
    } = view;
    use crate::tui::khmer_font::Letters;
    use crate::tui::khmer_text::draw_sample;

    let accent = Style::default().fg(accent_color()).bold();
    let dim = Style::default().fg(dim_color());
    let put = |frame: &mut Frame, row: u16, line: Line<'static>| {
        let line = truncate_line_with_ellipsis_to_width(&line, area.width.into());
        let row = Rect::new(area.x, area.y + row, area.width, 1);
        frame.render_widget(Paragraph::new(line), row);
    };
    if area.height == 1 {
        let text = format!("Khmer › {}", Letters::ALL[selected].name());
        put(frame, 0, Line::styled(text, accent));
        return;
    }
    let keys = if area.width >= 62 {
        "↑↓ or click · Enter save · Esc cancel"
    } else {
        "↑↓ · Enter save · Esc"
    };
    let on_one_row = area.width >= SAMPLE_ON_ROW_WIDTH;
    let rows_each = if on_one_row { 1 } else { 2 };
    let (mark, mark_x) = ("✓ in use", SAMPLE_ON_ROW_WIDTH + 4);
    let mark_fits = area.width >= mark_x + mark.width() as u16;
    let notes = note_lines(note, area.width);
    let has_room = area.height >= khmer_font_rows(area.width, notes.len());
    let mut row = if has_room {
        let title = vec![
            Span::styled("Khmer letters", accent),
            Span::styled("  Which line looks best?", dim),
        ];
        put(frame, 1, Line::from(title));
        2
    } else {
        put(frame, 0, Line::styled(format!("Khmer · {keys}"), dim));
        1
    };

    let visible = usize::from((area.height - row) / rows_each).clamp(1, Letters::ALL.len());
    let start = selected.saturating_sub(visible - 1);
    super::record_font_picker_rows(Rect::new(area.x, area.y + row, area.width, 0), rows_each);
    let choices = Letters::ALL.iter().enumerate();
    for (index, letters) in choices.skip(start).take(visible) {
        let whole = Rect::new(area.x, area.y + row, area.width, rows_each).intersection(area);
        let (marker, name, sample) = if index == selected {
            let back = Style::default().bg(selection_bg_color());
            frame.buffer_mut().set_style(whole, back);
            ("❯", accent.patch(back), back)
        } else {
            (" ", Style::default(), Style::default())
        };
        let mut line = vec![Span::styled(format!("{marker} {}", letters.name()), name)];
        if in_use == Some(index) && !mark_fits {
            line.push(Span::styled(" ✓", name.fg(success_color())));
        }
        put(frame, row, Line::from(line));
        let (x, y) = if on_one_row {
            (area.x + 2 + LETTERS_NAME_WIDTH + 2, area.y + row)
        } else {
            (area.x + 2, area.y + row + 1)
        };
        if y < area.bottom() {
            let width = area.right().saturating_sub(x);
            let (text, style) = match instead_of_samples.filter(|_| letters.style().is_some()) {
                Some(text) => (text, sample.fg(dim_color())),
                None => (KHMER_SAMPLE, sample),
            };
            draw_sample(
                frame.buffer_mut(),
                (x, y),
                width,
                text,
                style,
                letters.style(),
            );
            if in_use == Some(index) && mark_fits {
                let style = sample.fg(success_color());
                frame
                    .buffer_mut()
                    .set_string(area.x + mark_x, y, mark, style);
            }
        }
        super::extend_font_picker_rows(rows_each, start);
        row += rows_each;
    }
    if has_room {
        put(frame, row + 1, Line::styled(format!("  {keys}"), dim));
        row += 2;
    }
    if row < area.height {
        let below = Rect::new(area.x, area.y + row, area.width, area.height - row);
        frame.render_widget(Paragraph::new(notes), below);
    }
}

/// Rows of the `/config-font` picker with free rows, so that it does not look like a
/// part of the chat.
fn khmer_font_rows(width: u16, notes: usize) -> u16 {
    let rows_each = 1 + u16::from(width < SAMPLE_ON_ROW_WIDTH);
    let choices = crate::tui::khmer_font::Letters::ALL.len() as u16;
    // A free row, the title, the choices, a free row, the keys, and the note.
    4 + choices * rows_each + notes as u16
}

#[cfg(test)]
mod setting_picker_tests {
    use super::*;

    #[test]
    fn a_long_note_is_shown_whole() {
        const NOTE: &str = "You are connected to another computer. If the first line shows \
                            boxes, run /config-font once in Rayu on your own computer.";
        for width in [30, 60, 100, 200] {
            let picker = SettingPicker::KhmerFont(crate::tui::FontPickerView {
                selected: 1,
                in_use: Some(1),
                note: NOTE,
                instead_of_samples: (width == 60).then_some("not in this terminal"),
            });
            let area = Rect::new(0, 0, width, picker.rows(width));
            let backend = ratatui::backend::TestBackend::new(area.width, area.height);
            let mut terminal = ratatui::Terminal::new(backend).unwrap();
            terminal.draw(|frame| picker.draw(frame, area)).unwrap();
            let buffer = terminal.backend().buffer();
            let rows = buffer.content.chunks(width.into());
            let text: Vec<String> = rows
                .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
                .collect();
            let text = text
                .join(" ")
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            assert!(text.ends_with(NOTE), "{width}: {text}");
            let pieces = text.contains(|ch| ('\u{f2000}'..'\u{fffff}').contains(&ch));
            assert_eq!(pieces, width != 60, "never boxes instead of letters");
            assert_eq!(buffer[(0, area.height - 1)].fg, dim_color());
            assert!(text.contains('✓'), "{width}: {text}");
            assert!(
                text.contains("❯ Your terminal's letters"),
                "{width}: {text}"
            );
        }
    }
}

fn draw_theme_picker(frame: &mut Frame, area: Rect, selected: usize) {
    let presets = rayucode_tui_style::ALL_THEME_PRESETS;
    let selected_style = Style::default().fg(accent_color()).bold();
    let mut lines = Vec::new();
    if area.height == 1 {
        lines.push(Line::styled(
            format!("Theme › {}", presets[selected].id()),
            selected_style,
        ));
    } else {
        let hint = if area.width >= 29 {
            "Theme · ↑↓ · Enter save · Esc"
        } else {
            "Theme ↑↓ · ↵ · Esc"
        };
        lines.push(Line::styled(hint, Style::default().fg(dim_color())));
        let visible = (area.height as usize - 1).min(presets.len());
        let start = selected.saturating_sub(visible - 1);
        for (index, preset) in presets.iter().enumerate().skip(start).take(visible) {
            let (marker, style) = if index == selected {
                ("❯", selected_style)
            } else {
                (" ", Style::default().fg(dim_color()))
            };
            let label = if area.width >= 42 {
                preset.label()
            } else {
                preset.id()
            };
            lines.push(Line::styled(format!("{marker} {label}"), style));
        }
    }
    for line in &mut lines {
        *line = truncate_line_with_ellipsis_to_width(line, area.width as usize);
    }
    frame.render_widget(Paragraph::new(lines), area);
}

pub(super) fn inline_ui_height(app: &dyn TuiState) -> u16 {
    match app.inline_ui_state() {
        Some(crate::tui::InlineUiStateRef::Interactive(picker)) => {
            // Model choices replace the command suggestions, without reflowing chat.
            if picker.kind == crate::tui::PickerKind::Model {
                return 0;
            }
            let visible_rows = picker.filtered.len() as u16;
            let rows_needed = visible_rows + 1 + 2; // header + rounded border
            rows_needed.min(20)
        }
        Some(crate::tui::InlineUiStateRef::View(view)) => {
            let visible_rows = view.lines.len().max(1) as u16;
            let rows_needed = visible_rows + 1 + 2; // header + rounded border
            rows_needed.min(10)
        }
        None => 0,
    }
}

pub(super) fn draw_inline_ui(frame: &mut Frame, app: &dyn TuiState, area: Rect) {
    match app.inline_ui_state() {
        Some(crate::tui::InlineUiStateRef::Interactive(picker))
            if picker.kind != crate::tui::PickerKind::Model =>
        {
            super::inline_interactive_ui::draw_inline_interactive(frame, app, area)
        }
        Some(crate::tui::InlineUiStateRef::View(view)) => draw_inline_view(frame, app, view, area),
        _ => {}
    }
}

fn draw_inline_view(
    frame: &mut Frame,
    app: &dyn TuiState,
    view: &crate::tui::InlineViewState,
    area: Rect,
) {
    let height = area.height as usize;
    let width = area.width as usize;
    if height <= 2 || width <= 2 {
        return;
    }

    let mut content_width = inline_view_display_width(view.title.as_str());
    if let Some(status) = view.status.as_ref() {
        content_width = content_width.max(inline_view_display_width(status.as_str()) + 2);
    }
    for line in &view.lines {
        content_width = content_width.max(inline_view_display_width(line.as_str()));
    }
    let content_width = content_width.min(width.saturating_sub(2)).max(1);
    let outer_width = content_width.saturating_add(2).min(width);
    let horizontal_offset = if app.centered_mode() {
        area.width.saturating_sub(outer_width as u16) / 2
    } else {
        0
    };
    let render_area = Rect {
        x: area.x + horizontal_offset,
        y: area.y,
        width: outer_width as u16,
        height: area.height,
    };

    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(rayucode_tui_style::theme::permission_color()))
        .style(Style::default().bg(rayucode_tui_style::theme::user_message_bg_color()));
    frame.render_widget(block.clone(), render_area);

    let inner = block.inner(render_area);
    if inner.height == 0 || inner.width == 0 {
        return;
    }

    let mut lines: Vec<Line> = Vec::new();
    let mut header_spans = vec![Span::styled(
        view.title.clone(),
        Style::default().fg(Color::White).bold(),
    )];
    if let Some(status) = view.status.as_ref() {
        header_spans.push(Span::styled(
            format!("  {}", status),
            Style::default().fg(dim_color()).italic(),
        ));
    }
    lines.push(Line::from(header_spans));

    for line in &view.lines {
        lines.push(Line::from(Span::styled(
            line.clone(),
            Style::default().fg(rgb(200, 200, 220)),
        )));
    }

    frame.render_widget(Paragraph::new(lines), inner);
}
