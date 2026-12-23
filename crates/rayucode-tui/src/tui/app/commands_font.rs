//! `/config-font`: choose the letters that Khmer is drawn with.
//!
//! No terminal can tell whether its letters look right. So the picker shows the same
//! line with every kind of letters, and the whole screen with the selected ones. Rayu
//! sets the terminal up for its own letters when the picker opens, or they could not
//! be shown, and undoes that unless the user takes them.
use std::time::{Duration, Instant};

use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};

use super::{App, DisplayMessage, KeyCode, KeyModifiers};
use crate::tui::FontPickerView;
use crate::tui::khmer_font::{self, Letters, SetUp, Showing};
use crate::tui::khmer_text;

/// Terminals need a moment to find a new font, so everything is drawn again.
const DRAW_AGAIN_AFTER: [Duration; 3] = [
    Duration::from_millis(300),
    Duration::from_millis(1000),
    Duration::from_millis(2500),
];
/// Long enough to be read by someone who is typing.
const TIP_FOR: Duration = Duration::from_secs(8);

#[derive(Default)]
pub(super) struct KhmerFont {
    picker: Option<FontPicker>,
    /// When the font was set up, and how often everything was drawn again since.
    drawn_again: Option<(Instant, usize)>,
    /// Since when the tip is shown, and what it says.
    tip: Option<(Instant, &'static str)>,
}

impl KhmerFont {
    pub(super) fn picker_open(&self) -> bool {
        self.picker.is_some()
    }

    pub(super) fn picker(&self) -> Option<FontPickerView<'_>> {
        let picker = self.picker.as_ref()?;
        let set_up = picker.before.as_ref().map(|(_, set_up)| set_up);
        Some(FontPickerView {
            selected: picker.selected,
            in_use: khmer_font::chosen()
                .and_then(|letters| Letters::ALL.iter().position(|other| *other == letters)),
            note: set_up.map_or("", |set_up| &set_up.note),
            instead_of_samples: match set_up.map(|set_up| set_up.showing) {
                Some(Showing::AfterRestart) => Some("after you open your terminal again"),
                Some(Showing::Never) => Some("not in this terminal"),
                Some(Showing::NotSetUp) => Some("not set up yet"),
                Some(Showing::Now) | None => None,
            },
        })
    }
}

struct FontPicker {
    /// Position in [`Letters::ALL`].
    selected: usize,
    /// The style in use before, and what was set up. Both are undone when the picker
    /// closes, unless they are taken out before.
    before: Option<(Option<usize>, SetUp)>,
}

impl FontPicker {
    /// Show everything with the selected letters.
    fn preview(&self) {
        if let Some((_, set_up)) = &self.before {
            // Never draw boxes.
            let style = Letters::ALL[self.selected].style();
            draw_with_style(style.filter(|_| set_up.showing == Showing::Now));
        }
    }
}

impl Drop for FontPicker {
    fn drop(&mut self) {
        if let Some((style, set_up)) = self.before.take() {
            draw_with_style(style);
            set_up.undo();
        }
    }
}

fn draw_with_style(style: Option<usize>) {
    if style != khmer_text::own_style() {
        khmer_text::set_own_style(style);
        crate::tui::ui::invalidate_theme_render_caches();
    }
}

pub(super) fn handle_config_font_command(app: &mut App, trimmed: &str) -> bool {
    if trimmed.split_whitespace().next() != Some("/config-font") {
        return false;
    }
    if app.khmer_font.picker.is_none() {
        app.exit_copy_selection_mode();
        let current = khmer_font::chosen().unwrap_or(Letters::ALL[0]);
        let selected = Letters::ALL.iter().position(|&letters| letters == current);
        let picker = FontPicker {
            selected: selected.unwrap_or_default(),
            before: Some((khmer_text::own_style(), khmer_font::set_up())),
        };
        picker.preview();
        app.khmer_font.picker = Some(picker);
        app.khmer_font.drawn_again = Some((Instant::now(), 0));
    }
    true
}

impl App {
    pub(super) fn handle_font_picker_key(
        &mut self,
        code: KeyCode,
        modifiers: KeyModifiers,
    ) -> bool {
        if self.presentation_modal_blocked() || self.transcript_view.is_some() {
            return false;
        }
        let Some(picker) = self.khmer_font.picker.as_mut() else {
            return false;
        };
        match (code, modifiers) {
            (KeyCode::Esc, _) => {
                self.khmer_font.picker = None;
                self.request_full_repaint();
            }
            (KeyCode::Up | KeyCode::Down, KeyModifiers::NONE) => {
                let count = Letters::ALL.len();
                let step = if code == KeyCode::Up { count - 1 } else { 1 };
                picker.selected = (picker.selected + step) % count;
                picker.preview();
                self.request_full_repaint();
            }
            (KeyCode::Enter, KeyModifiers::NONE) => {
                let letters = Letters::ALL[picker.selected];
                if let Err(error) = crate::config::Config::set_display_khmer_font(letters.id()) {
                    let message = format!("Could not save the letters: {error}");
                    self.set_status_notice(&message);
                    self.push_display_message(DisplayMessage::error(message));
                    return true;
                }
                // Rayu's letters need what was set up, those of the terminal do not.
                let showing = match (letters.style(), picker.before.take()) {
                    (Some(_), Some((_, set_up))) => set_up.showing,
                    (None, Some((_, set_up))) => {
                        set_up.undo();
                        Showing::Now
                    }
                    (_, None) => Showing::Now,
                };
                self.khmer_font.picker = None;
                self.use_khmer_letters(letters, showing);
            }
            _ => {}
        }
        true
    }

    /// A click selects a choice, and a second one saves it, so that the user sees the
    /// chat with it first. The wheel moves like the arrow keys.
    pub(super) fn handle_font_picker_mouse(&mut self, mouse: MouseEvent) {
        let Some(picker) = &self.khmer_font.picker else {
            return;
        };
        let key = match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                match crate::tui::ui::font_picker_index_at(mouse.column, mouse.row) {
                    Some(index) if index == picker.selected => KeyCode::Enter,
                    Some(index) if index < picker.selected => KeyCode::Up,
                    Some(_) => KeyCode::Down,
                    None => return,
                }
            }
            MouseEventKind::ScrollUp if picker.selected > 0 => KeyCode::Up,
            MouseEventKind::ScrollDown if picker.selected + 1 < Letters::ALL.len() => KeyCode::Down,
            _ => return,
        };
        self.handle_font_picker_key(key, KeyModifiers::NONE);
    }

    /// Draw everything with the chosen letters if the terminal can, and say so.
    fn use_khmer_letters(&mut self, letters: Letters, showing: Showing) {
        draw_with_style(letters.style().filter(|_| showing == Showing::Now));
        self.request_full_repaint();
        let what = match letters {
            Letters::Terminal => "the letters of your terminal",
            Letters::KhmerOs => "letters like Khmer OS",
        };
        let notice = match showing {
            Showing::Now => format!("Khmer now has {what}."),
            Showing::AfterRestart => format!(
                "Khmer gets {what} when you close all windows of your terminal and open it again."
            ),
            Showing::NotSetUp | Showing::Never => {
                format!("Saved. Khmer gets {what} in terminals that can show them.")
            }
        };
        self.set_status_notice(&notice);
        self.push_display_message(DisplayMessage::system(notice));
    }

    /// On every tick: whether something has to be drawn.
    pub(super) fn poll_khmer_font(&mut self) -> bool {
        let tip = self.show_khmer_font_tip();
        let Some((since, times)) = &mut self.khmer_font.drawn_again else {
            return tip;
        };
        let Some(after) = DRAW_AGAIN_AFTER.get(*times) else {
            self.khmer_font.drawn_again = None;
            return tip;
        };
        if since.elapsed() < *after {
            return tip;
        }
        *times += 1;
        self.request_full_repaint();
        true
    }

    /// Tell a user who types Khmer how to get joined letters, once in a session.
    fn show_khmer_font_tip(&mut self) -> bool {
        if self.khmer_font.picker_open() {
            return false;
        }
        let (since, tip) = match self.khmer_font.tip {
            Some(tip) => tip,
            None => {
                if !khmer_text::has_khmer(&self.input) || khmer_text::own_style().is_some() {
                    return false;
                }
                let Some(tip) = khmer_font::tip() else {
                    return false;
                };
                *self.khmer_font.tip.insert((Instant::now(), tip))
            }
        };
        let show = self.status_notice.is_none() && since.elapsed() < TIP_FOR;
        if show {
            self.set_status_notice(tip);
        }
        show
    }
}
