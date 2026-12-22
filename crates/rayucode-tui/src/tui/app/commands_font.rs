//! `/config-font`: choose the letters that Khmer is drawn with.
//!
//! No terminal can tell whether its letters look right. So the picker shows the
//! same line with both kinds of letters, and the user takes the better one. Rayu
//! sets the terminal up for its own letters when the picker opens, or they could
//! not be compared, and undoes that unless the user takes them.
use std::time::{Duration, Instant};

use super::{App, DisplayMessage, KeyCode, KeyModifiers};
use crate::tui::khmer_font::{self, Letters, SetUp};
use crate::tui::khmer_text;

pub(in crate::tui) const CHOICES: [Letters; 2] = [Letters::Rayu, Letters::Terminal];

/// Terminals need a moment to find a new font, so everything is drawn again.
const DRAW_AGAIN_AFTER: [Duration; 3] = [
    Duration::from_millis(300),
    Duration::from_millis(1000),
    Duration::from_millis(2500),
];
const TIP: &str = "Khmer letters look wrong? Type /config-font";
/// Long enough to be read by someone who is typing.
const TIP_FOR: Duration = Duration::from_secs(8);

#[derive(Default)]
pub(super) struct KhmerFont {
    picker: Option<FontPicker>,
    /// When the font was set up, and how often everything was drawn again since.
    drawn_again: Option<(Instant, usize)>,
    /// Since when the tip is shown.
    tip: Option<Instant>,
}

impl KhmerFont {
    pub(super) fn picker_open(&self) -> bool {
        self.picker.is_some()
    }

    /// The selected choice, and what Rayu has set up.
    pub(super) fn picker(&self) -> Option<(usize, &str)> {
        let picker = self.picker.as_ref()?;
        let note = picker.set_up.as_ref().map_or("", |done| done.note.as_str());
        Some((picker.selected, note))
    }
}

struct FontPicker {
    selected: usize,
    /// Undone when the picker closes, unless it is taken out before.
    set_up: Option<SetUp>,
}

impl Drop for FontPicker {
    fn drop(&mut self) {
        if let Some(set_up) = self.set_up.take() {
            set_up.undo();
        }
    }
}

pub(super) fn handle_config_font_command(app: &mut App, trimmed: &str) -> bool {
    if trimmed.split_whitespace().next() != Some("/config-font") {
        return false;
    }
    if app.khmer_font.picker.is_none() {
        app.exit_copy_selection_mode();
        let selected = match khmer_font::chosen() {
            Some(letters) => CHOICES.iter().position(|&choice| choice == letters),
            None => None,
        };
        app.khmer_font.picker = Some(FontPicker {
            selected: selected.unwrap_or_default(),
            set_up: Some(khmer_font::set_up()),
        });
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
                picker.selected = (picker.selected + 1) % CHOICES.len();
            }
            (KeyCode::Enter, KeyModifiers::NONE) => {
                let letters = CHOICES[picker.selected];
                if let Err(error) = crate::config::Config::set_display_khmer_font(letters.id()) {
                    let message = format!("Could not save the letters: {error}");
                    self.set_status_notice(&message);
                    self.push_display_message(DisplayMessage::error(message));
                    return true;
                }
                let kept = match letters {
                    Letters::Rayu => picker.set_up.take().unwrap_or_default(),
                    Letters::Terminal => SetUp::default(),
                };
                self.khmer_font.picker = None;
                self.use_khmer_letters(letters, &kept);
            }
            _ => {}
        }
        true
    }

    /// Draw everything with the chosen letters and say so.
    fn use_khmer_letters(&mut self, letters: Letters, set_up: &SetUp) {
        let later = set_up.needs_restart();
        khmer_text::set_own_letters(letters == Letters::Rayu && !later);
        crate::tui::ui::invalidate_theme_render_caches();
        self.request_full_repaint();
        let notice = match letters {
            Letters::Rayu if later => {
                "Khmer will have Rayu's letters when you close your terminal and open it again."
            }
            Letters::Rayu => "Khmer now has Rayu's letters.",
            Letters::Terminal => "Khmer now has the letters of your terminal.",
        };
        self.set_status_notice(notice);
        self.push_display_message(DisplayMessage::system(notice.to_string()));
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

    /// Tell a user who types Khmer about `/config-font`, once in a session, until
    /// they have chosen.
    fn show_khmer_font_tip(&mut self) -> bool {
        if self.khmer_font.picker_open() {
            return false;
        }
        let since = match self.khmer_font.tip {
            Some(since) => since,
            None => {
                let wanted = khmer_text::has_khmer(&self.input)
                    && !khmer_text::own_letters()
                    && khmer_font::chosen() != Some(Letters::Terminal);
                if !wanted {
                    return false;
                }
                *self.khmer_font.tip.insert(Instant::now())
            }
        };
        let show = self.status_notice.is_none() && since.elapsed() < TIP_FOR;
        if show {
            self.set_status_notice(TIP);
        }
        show
    }
}
