//! Room for Khmer letters on a line the user is typing.
//!
//! A terminal gives most Khmer letters one column, but many are drawn wider than
//! that, so the letters pile up. Here each syllable gets as many columns as it
//! needs, and stays in one cell so the terminal joins its parts.
use std::sync::{LazyLock, Mutex};

use ratatui::{buffer::Buffer, layout::Rect, style::Style};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

/// Puts the next letter below this one.
const COENG: char = '\u{17d2}';
/// Fills the columns a syllable needs beyond its own cell. Unlike a plain space
/// it is not drawn together with the text around it, so what follows starts in
/// its exact column.
const FILLER: &str = "\u{a0}";

fn is_consonant(ch: char) -> bool {
    ('\u{1780}'..='\u{17b3}').contains(&ch)
}

fn is_khmer(syllable: &str) -> bool {
    syllable.starts_with(|ch| ('\u{1780}'..='\u{17ff}').contains(&ch))
}

fn has_khmer(text: &str) -> bool {
    text.contains(|ch| ('\u{1780}'..='\u{17ff}').contains(&ch))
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
    if !is_khmer(syllable) {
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

/// Columns each char of `text` takes. A syllable's columns all belong to its
/// first char, so a line never wraps, and a caret never stands, inside one.
pub(crate) fn char_columns(text: &str) -> Vec<usize> {
    if !has_khmer(text) {
        return text.chars().map(|ch| ch.width().unwrap_or(0)).collect();
    }
    let mut out = Vec::with_capacity(text.len());
    for syllable in syllables(text) {
        if is_khmer(&syllable) {
            out.push(columns(&syllable));
            out.extend(syllable.chars().skip(1).map(|_| 0));
        } else {
            out.extend(syllable.chars().map(|ch| ch.width().unwrap_or(0)));
        }
    }
    out
}

/// Stand-ins from a private Unicode range, each exactly one column wide.
const FIRST_STAND_IN: u32 = 0x10_0000;
const MAX_STAND_INS: usize = 0xf000;
/// Stands for a column that belongs to the syllable before it.
const PADDING: char = '\u{10fff0}';
/// Stands for a typed space next to Khmer.
const SPACE: char = '\u{10fff1}';

/// Syllables that have a stand-in; the position is the stand-in's number.
static STAND_INS: LazyLock<Mutex<Vec<String>>> = LazyLock::new(Mutex::default);

fn stand_in(syllable: &str) -> Option<char> {
    let mut known = STAND_INS.lock().unwrap_or_else(|e| e.into_inner());
    let index = known.iter().position(|s| s == syllable).or_else(|| {
        (known.len() < MAX_STAND_INS).then(|| {
            known.push(syllable.to_string());
            known.len() - 1
        })
    })?;
    char::from_u32(FIRST_STAND_IN + index as u32)
}

fn syllable_for(ch: char) -> Option<String> {
    let index = (ch as u32).checked_sub(FIRST_STAND_IN)? as usize;
    let known = STAND_INS.lock().unwrap_or_else(|e| e.into_inner());
    known.get(index).cloned()
}

/// Replace each Khmer syllable with a stand-in plus padding, so that any code
/// measuring or slicing the text sees the columns of [`char_columns`].
/// [`unpack`] and [`unpack_cells`] bring the syllables back.
pub(crate) fn pack(text: &str) -> String {
    if !has_khmer(text) {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut after_khmer = false;
    for syllable in syllables(text) {
        let khmer = is_khmer(&syllable);
        match khmer.then(|| stand_in(&syllable)).flatten() {
            Some(ch) => {
                out.push(ch);
                out.extend(std::iter::repeat_n(PADDING, columns(&syllable) - 1));
            }
            // A plain space would join the words into one run; see FILLER.
            None if after_khmer && syllable == " " => out.push(SPACE),
            None => out.push_str(&syllable),
        }
        after_khmer = khmer;
    }
    out
}

/// The typed text behind a packed one.
pub(crate) fn unpack(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            PADDING => {}
            SPACE => out.push(' '),
            _ => match syllable_for(ch) {
                Some(syllable) => out.push_str(&syllable),
                None => out.push(ch),
            },
        }
    }
    out
}

/// Put the syllables back into cells drawn from packed text.
pub(crate) fn unpack_cells(buf: &mut Buffer, area: Rect) {
    for position in area.intersection(buf.area).positions() {
        let cell = &mut buf[position];
        let Some(ch) = cell
            .symbol()
            .chars()
            .next()
            .filter(|ch| *ch as u32 >= FIRST_STAND_IN)
        else {
            continue;
        };
        if ch == PADDING || ch == SPACE {
            cell.set_symbol(FILLER);
        } else if let Some(syllable) = syllable_for(ch) {
            cell.set_symbol(&syllable);
        }
    }
}

/// Hide the "next letter goes below" sign right before the caret at `caret`.
///
/// Until that next letter is typed, fonts draw the sign as a dotted circle,
/// half under the caret, which looks like a broken letter.
pub(crate) fn hide_waiting_sign(buf: &mut Buffer, caret: (u16, u16), left: u16) {
    let (x, y) = caret;
    for x in (left..x).rev() {
        let Some(cell) = buf.cell_mut((x, y)) else {
            return;
        };
        if cell.symbol() == FILLER {
            continue;
        }
        if let Some(letter) = cell.symbol().strip_suffix(COENG).filter(|s| !s.is_empty()) {
            let letter = letter.to_string();
            cell.set_symbol(&letter);
        }
        return;
    }
}

/// Selected columns of packed `text`, without half letters: the same letters
/// that copying takes.
pub(crate) fn whole_letters(text: &str, start: usize, end: usize) -> (usize, usize) {
    // Every packed letter is one column wide, but the text may hold others.
    let mut padding = Vec::new();
    for ch in text.chars() {
        padding.extend(std::iter::repeat_n(ch == PADDING, ch.width().unwrap_or(0)));
    }
    let skip = |mut col: usize| {
        while padding.get(col).copied().unwrap_or(false) {
            col += 1;
        }
        col
    };
    (skip(start), skip(end))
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
    fn a_waiting_sign_is_hidden_until_its_letter_comes() {
        for (typed, shown) in [("សួស", "ស"), ("សួស្", "ស"), ("សួស្ដ", "ស្ដ"), ("សួស្ដី", "ស្ដី")]
        {
            let mut buf = Buffer::empty(Rect::new(0, 0, 20, 1));
            let end = draw_typed_text(&mut buf, (0, 0), 20, typed, Style::default());
            hide_waiting_sign(&mut buf, (end, 0), 0);
            assert_eq!(end, 4, "the caret stays put: {typed}");
            assert_eq!(buf[(0, 0)].symbol(), "សួ");
            assert_eq!(buf[(2, 0)].symbol(), shown, "{typed}");
        }
        let mut buf = Buffer::empty(Rect::new(0, 0, 20, 1));
        let end = draw_typed_text(&mut buf, (0, 0), 20, "្", Style::default());
        hide_waiting_sign(&mut buf, (end, 0), 0);
        assert_eq!(
            buf[(0, 0)].symbol(),
            "្",
            "a sign with no letter stays visible"
        );
    }

    #[test]
    fn a_selection_covers_whole_letters() {
        let packed = pack("សa");
        assert_eq!(whole_letters(&packed, 0, 1), (0, 2));
        assert_eq!(whole_letters(&packed, 1, 3), (2, 3));
    }

    #[test]
    fn packed_text_measures_like_its_columns_and_comes_back_whole() {
        for text in [
            "ខ្មែរ ហើយ ដុណា",
            "fix ស្រុក in a.rs, ខ្ញុំ  ok",
            "ថ្ា ្ ា",
            "日本 ខ្មែរ é",
            "plain",
        ] {
            let packed = pack(text);
            assert_eq!(unpack(&packed), text);
            assert_eq!(
                packed.width(),
                char_columns(text).iter().sum::<usize>(),
                "{text}"
            );
            assert_eq!(char_columns(text).len(), text.chars().count());
        }
    }

    #[test]
    fn unfinished_typing_is_safe() {
        for text in ["្", "ខ្", "ថ្ា", "ា", "\u{200b}", ""] {
            draw(text, 10);
        }
    }
}
