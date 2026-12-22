//! Room for Khmer letters on a line the user is typing.
//!
//! A terminal gives most Khmer letters one column, but many are drawn wider than
//! that, so the letters pile up. Here each syllable gets as many columns as it
//! needs, and stays in one cell so the terminal joins its parts.
use ratatui::{buffer::Buffer, style::Style};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

/// Puts the next letter below this one.
const COENG: char = '\u{17d2}';
/// Fills the columns a syllable needs beyond its own cell. Unlike a plain space
/// it is not drawn together with the text around it, so what follows starts in
/// its exact column.
const FILLER: &str = "\u{a0}";

fn is_consonant(ch: char) -> bool {
    ('\u{1780}'..='\u{17b3}').contains(&ch)
}

/// Split into syllables, keeping a letter with the one written below it.
fn syllables(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for part in text.graphemes(true) {
        match out.last_mut() {
            Some(last) if last.ends_with(COENG) && part.starts_with(is_consonant) => {
                last.push_str(part);
            }
            _ => out.push(part.to_string()),
        }
    }
    out
}

/// Columns a syllable needs. The widths are hundredths of a column, measured
/// with the Khmer font macOS uses in terminals; other Khmer fonts have about the
/// same proportions.
fn columns(syllable: &str) -> usize {
    let counted = syllable.width();
    if !syllable.starts_with(|ch| ('\u{1780}'..='\u{17ff}').contains(&ch)) {
        return counted;
    }
    let mut total = 0;
    let mut below = false;
    for ch in syllable.chars() {
        total += match ch {
            'ឃ' | 'ឈ' | 'ឍ' | 'ប' | 'យ' | 'រ' | 'ឞ' | 'ស' | 'ឡ' if below => 70,
            _ if below && is_consonant(ch) => 0,
            'ឈ' | 'ណ' => 216,
            'ឃ' | 'ញ' | 'ឍ' | 'យ' | 'ល' | 'ស' | 'ហ' | 'ឡ' | 'ឤ' | 'ឦ' => 158,
            'រ' | 'វ' => 58,
            '\u{17b6}' => 58,                                         // aa
            '\u{17be}' | '\u{17c1}'..='\u{17c3}' => 68,               // oe, e, ae, ai
            '\u{17bf}' | '\u{17c0}' | '\u{17c4}' | '\u{17c5}' => 125, // ya, ie, oo, au
            '\u{17c7}' | '\u{17c8}' => 62,
            '\u{17b4}'..='\u{17d3}' => 0,
            '៣' => 146,
            '៚' => 195,
            '៘' => 303,
            _ => 100,
        };
        below = ch == COENG;
    }
    // Up to a fifth of a column may lean into the next one.
    let needed: usize = (total + 79) / 100;
    needed.max(counted).max(1)
}

/// Draw `text` from `x`, using at most `width` columns, and return the column
/// after it. When it does not fit, the start is cut, so the end being typed
/// stays in view.
pub(crate) fn draw_typed_text(
    buf: &mut Buffer,
    (x, y): (u16, u16),
    width: u16,
    text: &str,
    style: Style,
) -> u16 {
    let width = usize::from(width);
    let parts: Vec<(String, usize)> = syllables(text)
        .into_iter()
        .filter(|part| !part.contains(char::is_control))
        .map(|part| {
            let columns = columns(&part);
            (part, columns)
        })
        .filter(|(_, columns)| *columns > 0)
        .collect();
    let mut used: usize = parts.iter().map(|(_, columns)| columns).sum();
    let mut first = 0;
    let cut = used > width;
    if cut {
        while first < parts.len() && used + 1 > width {
            used -= parts[first].1;
            first += 1;
        }
    }
    let mut at = x;
    let mut put = |symbol: &str, columns: usize| {
        for i in 0..columns {
            let Some(cell) = buf.cell_mut((at + i as u16, y)) else {
                break;
            };
            cell.set_symbol(if i == 0 { symbol } else { FILLER })
                .set_style(style);
        }
        at += columns as u16;
    };
    if cut && width > 0 {
        put("…", 1);
    }
    for (part, columns) in &parts[first..] {
        // A plain space would join the words into one run; see FILLER.
        put(if part == " " { FILLER } else { part }, *columns);
    }
    at
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::layout::Rect;

    fn draw(text: &str, width: u16) -> (Vec<String>, u16) {
        let mut buf = Buffer::empty(Rect::new(0, 0, width + 4, 1));
        let end = draw_typed_text(&mut buf, (0, 0), width, text, Style::default());
        let row = (0..end).map(|x| buf[(x, 0)].symbol().replace(FILLER, " "));
        (row.collect(), end)
    }

    #[test]
    fn wide_letters_get_the_columns_they_need() {
        for (text, expected) in [
            ("ដ", 1),
            ("រ", 1),
            ("ស", 2),
            ("យ", 2),
            ("ណ", 2),
            ("ណា", 3),
            ("ហើ", 3),
            ("ខ្មែ", 2),
            ("ស្រុ", 3),
            ("ខ្ញុំ", 1),
            ("ឃ្លៀ", 3),
        ] {
            assert_eq!(draw(text, 20).1, expected, "{text}");
        }
    }

    #[test]
    fn a_letter_and_the_one_below_it_share_a_cell() {
        assert_eq!(draw("ស្រុក", 20).0, ["ស្រុ", " ", " ", "ក"]);
        assert_eq!(draw("ខ្មែរ", 20).0, ["ខ្មែ", " ", "រ"]);
    }

    #[test]
    fn other_text_is_unchanged() {
        assert_eq!(draw("fix a bug", 20).0.concat(), "fix a bug");
        assert_eq!(draw("日本 é", 20).1, 6);
    }

    #[test]
    fn long_text_keeps_the_end_in_view() {
        assert_eq!(draw("abcdefgh", 8).0.concat(), "abcdefgh");
        assert_eq!(draw("abcdefgh", 5).0.concat(), "…efgh");
        for width in 0..12 {
            assert!(draw("ខ្មែរ ហើយ ដុណា", width).1 <= width, "{width}");
        }
    }

    #[test]
    fn unfinished_typing_is_safe() {
        for text in ["្", "ខ្", "ថ្ា", "ា", "\u{200b}", ""] {
            draw(text, 10);
        }
    }
}
