//! Room for Khmer letters on a line the user is typing.
//!
//! A terminal gives most Khmer letters one column, but many are drawn wider than
//! that, so the letters pile up. Here each syllable gets as many columns as it
//! needs, and stays in one cell so the terminal joins its parts.
use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};

use ratatui::{buffer::Buffer, layout::Rect, style::Style, text::Line};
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

pub(crate) fn has_khmer(text: &str) -> bool {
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
    if terminal_slides() {
        return ratatui::buffer::sliding_columns(syllable).max(1);
    }
    columns_elsewhere(syllable, letters_stand_alone())
}

/// Whether the terminal draws every letter alone in its own column. VS Code does,
/// so letters need no more room than it counts.
fn letters_stand_alone() -> bool {
    static ALONE: LazyLock<bool> =
        LazyLock::new(|| std::env::var("TERM_PROGRAM").is_ok_and(|name| name == "vscode"));
    *ALONE
}

/// Columns of a Khmer syllable in terminals other than Apple's. Never fewer than
/// the terminal may count, or the next syllable would erase its last letters.
fn columns_elsewhere(syllable: &str, letters_stand_alone: bool) -> usize {
    let counted: usize = syllable.chars().map(|ch| ch.width().unwrap_or(0)).sum();
    let counted = counted.max(1);
    if letters_stand_alone {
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
    // Terminals round the column width down, so letters are a little wider than
    // measured. Up to a fifth of a column may still lean into the next one.
    let needed: usize = (total * 106 / 100 + 79) / 100;
    needed.max(counted)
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

/// Columns at the end of the row that each char of `text` makes unreachable, in
/// a terminal that slides joined letters. Aligned with [`char_columns`].
pub(crate) fn char_lost_columns(text: &str) -> Vec<usize> {
    if !has_khmer(text) || !terminal_slides() {
        return vec![0; text.chars().count()];
    }
    let mut out = Vec::with_capacity(text.len());
    for syllable in syllables(text) {
        out.push(ratatui::buffer::lost_columns(&syllable));
        out.extend(syllable.chars().skip(1).map(|_| 0));
    }
    out
}

fn terminal_slides() -> bool {
    static SLIDES: LazyLock<bool> = LazyLock::new(rayucode_tui_style::terminal_slides_joined_text);
    cfg!(test) || *SLIDES
}

/// Stand-ins from a private Unicode range, each exactly one column wide. Which
/// quarter of the range a stand-in is in says how many columns its syllable
/// loses; see [`rayucode_tui_markdown::lost_columns`].
const FIRST_STAND_IN: u32 = rayucode_tui_markdown::FIRST_STAND_IN;
const QUARTER: u32 = rayucode_tui_markdown::STAND_IN_QUARTER;
const MAX_STAND_INS: usize = 0x3f00;
/// Stands for a column that belongs to the syllable before it.
const PADDING: char = rayucode_tui_markdown::SYLLABLE_PADDING;

/// Syllables that have a stand-in; the position is the stand-in's number.
static STAND_INS: LazyLock<Mutex<StandIns>> = LazyLock::new(Mutex::default);

#[derive(Default)]
struct StandIns {
    syllables: Vec<String>,
    chars: HashMap<String, char>,
}

fn stand_in(syllable: &str) -> Option<char> {
    let mut known = STAND_INS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(ch) = known.chars.get(syllable) {
        return Some(*ch);
    }
    let index = known.syllables.len();
    if index >= MAX_STAND_INS {
        return None;
    }
    let lost = if terminal_slides() {
        ratatui::buffer::lost_columns(syllable).min(3) as u32
    } else {
        0
    };
    let ch = char::from_u32(FIRST_STAND_IN + lost * QUARTER + index as u32)?;
    known.syllables.push(syllable.to_string());
    known.chars.insert(syllable.to_string(), ch);
    Some(ch)
}

fn syllable_for(ch: char) -> Option<String> {
    let index = (ch as u32).checked_sub(FIRST_STAND_IN)? % QUARTER;
    let known = STAND_INS.lock().unwrap_or_else(|e| e.into_inner());
    known.syllables.get(index as usize).cloned()
}

/// Replace each Khmer syllable with a stand-in plus padding, so that any code
/// measuring or slicing the text sees the columns of [`char_columns`].
/// [`unpack`] and [`unpack_cells`] bring the syllables back.
pub(crate) fn pack(text: &str) -> String {
    if !has_khmer(text) {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    for syllable in syllables(text) {
        match is_khmer(&syllable).then(|| stand_in(&syllable)).flatten() {
            Some(ch) => {
                out.push(ch);
                out.extend(std::iter::repeat_n(PADDING, columns(&syllable) - 1));
            }
            None => out.push_str(&syllable),
        }
    }
    out
}

/// Like [`pack`], for every part of a line.
pub(crate) fn pack_line(mut line: Line<'static>) -> Line<'static> {
    for span in &mut line.spans {
        if has_khmer(&span.content) {
            span.content = pack(&span.content).into();
        }
    }
    line
}

/// The typed text behind a packed one.
pub(crate) fn unpack(text: &str) -> String {
    if !text.contains(|ch| ch as u32 >= FIRST_STAND_IN) {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            PADDING => {}
            _ => match syllable_for(ch) {
                Some(syllable) => out.push_str(&syllable),
                None => out.push(ch),
            },
        }
    }
    out
}

/// What goes into the cells of `syllable`, one text per column.
///
/// Apple Terminal gets it whole; the drawing code lays it out. Other terminals
/// count a column for each letter, so each gets its own cell. A filler there
/// would erase it.
fn cell_texts(syllable: &str, slides: bool) -> Vec<String> {
    if slides || !is_khmer(syllable) {
        return vec![syllable.to_string()];
    }
    let mut out: Vec<String> = Vec::new();
    for ch in syllable.chars() {
        match out.last_mut() {
            Some(last) if ch.width().unwrap_or(0) == 0 => last.push(ch),
            _ => out.push(ch.to_string()),
        }
    }
    out
}

/// Put the syllables back into cells drawn from packed text.
pub(crate) fn unpack_cells(buf: &mut Buffer, area: Rect) {
    let area = area.intersection(buf.area);
    for y in area.rows().map(|row| row.y) {
        let mut after_khmer = false;
        let mut filled = area.left(); // cells before it are done
        for x in area.left()..area.right() {
            if x < filled {
                continue;
            }
            let cell = &mut buf[(x, y)];
            let symbol = cell.symbol();
            // A plain space would join the words into one run; see FILLER.
            if symbol == " " && after_khmer {
                cell.set_symbol(FILLER);
                after_khmer = false;
                continue;
            }
            // Stand-ins are the only text here that starts with this byte.
            if symbol.as_bytes().first() != Some(&0xf4) {
                after_khmer = false;
                continue;
            }
            let ch = symbol.chars().next().unwrap_or(' ');
            if ch == PADDING {
                cell.set_symbol(FILLER);
            } else if let Some(syllable) = syllable_for(ch) {
                for text in cell_texts(&syllable, terminal_slides()) {
                    // Only into its own columns: text drawn over it may be next.
                    let own = filled <= x
                        || filled >= area.right()
                        || buf[(filled, y)].symbol().starts_with(PADDING);
                    if filled >= area.right() || !own {
                        break;
                    }
                    filled = filled.max(x);
                    buf[(filled, y)].set_symbol(&text);
                    filled += 1;
                }
                after_khmer = true;
            }
        }
    }
}

/// Shorten the text left of `panel` where its Khmer would push the panel's own
/// text out of the row.
///
/// In a terminal that slides joined letters, each lost column needs a gap of
/// three on the row to be won back.
pub(crate) fn keep_panel_whole(buf: &mut Buffer, panel: Rect) {
    if !terminal_slides() {
        return;
    }
    let panel = panel.intersection(buf.area);
    for y in panel.top()..panel.bottom() {
        let mut from = panel.left();
        while from > buf.area.left() && !fits(buf, y) {
            from -= 1;
            buf[(from, y)].set_symbol(" ");
        }
    }
}

/// Whether the gaps of row `y` make up for the columns its Khmer loses.
fn fits(buf: &Buffer, y: u16) -> bool {
    let (mut lost, mut won, mut gap) = (0, 0, 0usize);
    for x in buf.area.left()..=buf.area.right() {
        let symbol = buf.cell((x, y)).map_or("|", |cell| cell.symbol());
        if symbol == " " || symbol == FILLER || symbol.starts_with(PADDING) {
            gap += 1;
            continue;
        }
        won += gap.saturating_sub(1) / 3;
        gap = 0;
        // The text may or may not be unpacked yet.
        lost += rayucode_tui_markdown::lost_columns(symbol);
        if is_khmer(symbol) {
            lost += ratatui::buffer::lost_columns(symbol);
        }
    }
    lost <= won
}

/// `message` with its text packed, or `None` when it has no Khmer.
///
/// Tool results stay as they are: their cards compare the text with the call.
pub(crate) fn pack_message(
    message: &crate::tui::DisplayMessage,
) -> Option<crate::tui::DisplayMessage> {
    use crate::tui::core::DisplayMessageRoleExt;
    let tool = matches!(
        message.effective_role(),
        "tool" | crate::tui::core::PENDING_TOOL_ROLE
    );
    if tool || !has_khmer(&message.content) {
        return None;
    }
    let mut packed = message.clone();
    packed.content = pack(&message.content);
    Some(packed)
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
        let texts = cell_texts(symbol, terminal_slides());
        for i in 0..columns {
            let Some(cell) = buf.cell_mut((at + i as u16, y)) else {
                break;
            };
            cell.set_symbol(texts.get(i).map_or(FILLER, String::as_str))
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
            ("ណ", 3),
            ("ណា", 3),
            ("ហើ", 3),
            ("ខ្មែ", 2),
            ("ស្រុ", 3),
            ("ខ្ញុំ", 1),
            ("ប្រា", 3),
            ("ល្បី", 3),
            ("ទ្យា", 3),
            ("លោក", 5),
            ("ឃ្លៀ", 3),
        ] {
            assert_eq!(draw(text, 20).1, expected, "{text}");
        }
    }

    #[test]
    fn no_letter_is_erased_where_each_has_its_own_column() {
        // One column for every letter and every sign that is not above or below.
        for (text, letters) in [
            ("ត្ត", 2),
            ("ប្រា", 3),
            ("ខ្ញុំ", 2),
            ("ស្ត្រី", 3),
            ("នេះ", 3),
            ("ក", 1),
            ("្", 1),
        ] {
            assert_eq!(columns_elsewhere(text, true), letters, "{text}");
            assert!(columns_elsewhere(text, false) >= letters, "{text}");
        }
    }

    #[test]
    fn elsewhere_every_letter_gets_its_own_cell() {
        for (text, cells) in [
            ("ត្ត", vec!["ត្", "ត"]),
            ("ប្រា", vec!["ប្", "រ", "ា"]),
            ("ខ្ញុំ", vec!["ខ្", "ញុំ"]),
            ("កី", vec!["កី"]),
            ("a", vec!["a"]),
        ] {
            assert_eq!(cell_texts(text, false), cells);
            assert!(cells.len() <= columns_elsewhere(text, true).max(1));
            assert_eq!(cell_texts(text, true), [text]);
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

    #[test]
    fn a_panel_over_khmer_text_keeps_its_own_text() {
        let area = Rect::new(0, 0, 60, 2);
        let panel = Rect::new(30, 0, 28, 2);
        let mut buf = Buffer::empty(area);
        let khmer = pack("ក្រុមប្រឹក្សាស្រុកប្រជុំគ្នាដើម្បីសម្រេចកិច្ចការក្នុងស្រុក");
        buf.set_stringn(0, 0, &khmer, 30, Style::default());
        buf.set_stringn(0, 1, "plain text that stays as it is", 30, Style::default());
        for y in 0..2 {
            buf.set_string(30, y, "│/demo/website     6h ago  │", Style::default());
        }
        assert!(!fits(&buf, 0));
        keep_panel_whole(&mut buf, panel);
        assert!(fits(&buf, 0));
        let row = |y| (0..60).map(|x| buf[(x, y)].symbol()).collect::<String>();
        assert!(
            row(0).ends_with("│/demo/website     6h ago  │  "),
            "{}",
            row(0)
        );
        assert!(unpack(&row(0)).starts_with("ក្រុម"), "only the end is cut");
        assert!(row(1).starts_with("plain text that stays as it is│"));
    }

    #[test]
    fn chat_text_wraps_between_syllables_and_comes_back_whole() {
        let text = "ប្រាសាទអង្គរវត្តមានភាពល្បីល្បាញដោយសារជាបូជនីយស្ថានសាសនាដ៏ធំបំផុតក្នុងពិភពលោក";
        let messages = [
            crate::tui::DisplayMessage::user(text),
            crate::tui::DisplayMessage::assistant(format!("**{text}** ខ្មែរ\n\n- `a.rs` ស្រុក\n")),
        ];
        for width in [30, 47, 80] {
            let prepared = crate::tui::ui::prepare::prepare_history_preview(
                &messages,
                0,
                width,
                crate::config::DiffDisplayMode::Off,
            );
            let mut shown = String::new();
            for line in prepared.wrapped_plain_lines.iter() {
                assert!(!has_khmer(line), "every letter gets its room: {line}");
                assert!(!line.trim_start().starts_with(PADDING), "{width}");
                let lost = rayucode_tui_markdown::lost_columns(line);
                assert!(
                    line.width() + lost <= usize::from(width),
                    "end cut off: {line}"
                );
                shown.push_str(unpack(line).trim());
            }
            assert_eq!(shown.matches(text).count(), 2, "{width}: {shown}");
        }
    }
}
