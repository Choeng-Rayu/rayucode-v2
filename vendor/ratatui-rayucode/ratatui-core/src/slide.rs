//! ratatui-rayucode: draw Khmer in terminals that slide joined text.
//!
//! Apple Terminal counts a column for each Khmer letter. It draws each letter at
//! the start of its column, but one written below another letter has no column of
//! its own, so
//! - that column disappears and *everything* after it on the row slides left,
//!   wherever the cursor was placed, and
//! - the letter ro, which stands in front of the letter it is written below, is
//!   drawn under that letter instead.
//!
//! Both are predictable. A row with such text is laid out here with the lost
//! columns added back right after the letters, and ro is given a blank to stand
//! on. The terminal's cursor does not slide.
//!
//! Backgrounds slide too, and further: about one column more for each sign before
//! them that has no column. So every piece gets the background that belongs where
//! its own ends up. Measured on real text, that is right to one or two columns.

use alloc::string::String;
use alloc::vec::Vec;

use unicode_width::UnicodeWidthChar;

use crate::buffer::Cell;

/// Puts the next letter below this one.
const COENG: char = '\u{17d2}';

fn is_khmer(ch: char) -> bool {
    ('\u{1780}'..='\u{17ff}').contains(&ch)
}

/// Takes the place of the letter above ro. The Khmer font has a narrow blank for
/// it, so ro stays close to the next letter.
const BLANK_BASE: char = ' ';

fn is_letter(ch: char) -> bool {
    ('\u{1780}'..='\u{17b3}').contains(&ch)
}

/// Letters that, written below another one, reach up on its right side.
fn stands_right(ch: char) -> bool {
    matches!(ch, 'ឃ' | 'ឈ' | 'ឍ' | 'ប' | 'យ' | 'ឞ' | 'ស' | 'ឡ')
}

/// How a syllable is printed, and the columns that takes.
struct Print {
    text: String,
    /// Columns the terminal counts.
    counted: usize,
    /// Columns it draws.
    drawn: usize,
    /// Columns the letters need so that they do not touch the next ones.
    needed: usize,
}

/// Hundredths of a column.
struct Widths {
    letter: usize,
    /// The letter fused with the vowel aa, or the part of oo and au behind it.
    with_aa: usize,
}

fn widths(letter: char) -> Widths {
    let letter = match letter {
        'ឈ' | 'ណ' => 216,
        'ឃ' | 'ញ' | 'ឍ' | 'យ' | 'ល' | 'ស' | 'ហ' | 'ឡ' | 'ឤ' | 'ឦ' => 158,
        'រ' | 'វ' => 58,
        _ => 100,
    };
    Widths {
        letter,
        with_aa: letter + 58,
    }
}

/// Counted, drawn and needed columns of letters printed as they are.
///
/// The first two are checked against the macOS text engine for every consonant,
/// letter below and vowel combination, and against real screenshots. The widths
/// are hundredths of a column, measured with the Khmer font of macOS.
fn measure(text: &str) -> (usize, usize, usize) {
    let (mut counted, mut drawn) = (0, 0);
    // Start of the column of the current letter, and the furthest right edge.
    let (mut start, mut edge) = (0, 0);
    let mut width = 0; // of the letter itself
    let mut with_aa = 0;
    let mut below = false;
    for ch in text.chars() {
        counted += ch.width().unwrap_or(0);
        match ch {
            _ if is_letter(ch) && below => {
                if stands_right(ch) {
                    // This one takes the aa instead.
                    with_aa = width + 128;
                    width += 70;
                    edge = edge.max(start + width);
                }
            }
            _ if is_letter(ch) => {
                start = drawn * 100;
                drawn += 1;
                Widths {
                    letter: width,
                    with_aa,
                } = widths(ch);
                edge = edge.max(start + width);
            }
            // aa fuses with the letter.
            '\u{17b6}' => edge = edge.max(start + with_aa),
            // These have a part in front, which pushes the letter one column on.
            '\u{17be}'..='\u{17c5}' => {
                drawn += 1;
                start += 100;
                edge = edge.max(start + width);
                match ch {
                    '\u{17c4}' | '\u{17c5}' => edge = edge.max(start + with_aa),
                    // And these a part behind, in a column of its own.
                    '\u{17bf}' | '\u{17c0}' => {
                        edge = edge.max(start + 157);
                        drawn += 1;
                    }
                    '\u{17be}' => drawn += 1,
                    _ => {}
                }
            }
            '\u{17c7}' | '\u{17c8}' => {
                edge = edge.max(drawn * 100 + 62);
                drawn += 1;
            }
            '\u{17b4}'..='\u{17d3}' | '\u{17dd}' => {}
            // Also the blanks before a moved reahmuk.
            BLANK_BASE => {
                start = drawn * 100;
                width = 0;
                drawn += 1;
            }
            _ => {
                let width = match ch {
                    '៣' => 146,
                    '៚' => 195,
                    '៘' => 303,
                    _ => 100,
                };
                edge = edge.max(drawn * 100 + width);
                drawn += ch.width().unwrap_or(0);
            }
        }
        below = ch == COENG;
    }
    // Columns are rounded down to whole pixels, so letters are a little wider
    // than measured. Up to a fifth of a column may lean into the next one.
    let needed = (edge * 106 / 100 + 79) / 100;
    (counted, drawn, needed.max(drawn))
}

/// Move a final reahmuk behind letters that reach over its column.
///
/// The terminal draws it one column after its letter, on top of a wide one. It
/// cannot stand alone, so a sign with the same two circles takes its place on
/// screen.
fn clear_reahmuk(text: String) -> String {
    let Some(letters) = text.strip_suffix('\u{17c7}') else {
        return text;
    };
    let (_, drawn, needed) = measure(letters);
    if needed <= drawn {
        return text;
    }
    let mut out = String::from(letters);
    out.extend(core::iter::repeat_n(' ', needed - drawn));
    out.push('\u{17d6}');
    out
}

fn print(syllable: &str) -> Print {
    let mut text = clear_reahmuk(separate(syllable));
    // The mark on top of oe would take a column of its own, but not when the
    // vowel is written as its two parts.
    if text.contains('\u{17be}') {
        text = text.replace('\u{17be}', "\u{17c1}\u{17b8}");
    }
    let (counted, drawn, needed) = measure(&text);
    Print {
        // More columns than needed only when the terminal counts them anyway.
        needed,
        text,
        counted,
        drawn,
    }
}

/// Give the letter ro below another one a column of its own, in front.
///
/// Not possible with a vowel that must be drawn around both: without a letter,
/// fonts put a dotted circle in it.
fn separate(syllable: &str) -> String {
    const RO_BELOW: &str = "\u{17d2}រ";
    let around = |ch| matches!(ch, '\u{17be}'..='\u{17c5}');
    if !syllable.starts_with(is_letter) || syllable.contains(around) {
        return String::from(syllable);
    }
    let Some(at) = syllable.find(RO_BELOW) else {
        return String::from(syllable);
    };
    let mut out = String::from(BLANK_BASE);
    out.push_str(RO_BELOW);
    out.push_str(&syllable[..at]);
    out.push_str(&syllable[at + RO_BELOW.len()..]);
    out
}

/// Columns `syllable` needs on screen in a terminal that slides joined text.
pub fn sliding_columns(syllable: &str) -> usize {
    print(syllable).needed
}

/// Columns the terminal counts for `syllable` but does not draw. That many
/// columns at the end of the row cannot be reached.
pub fn lost_columns(syllable: &str) -> usize {
    let print = print(syllable);
    print.counted.saturating_sub(print.drawn)
}

/// One printed piece: its first column as the terminal counts, and its content.
pub(crate) type Piece = (u16, Cell);

struct Unit {
    cell: Cell,
    /// Columns the terminal counts.
    counted: usize,
    /// Columns it draws.
    drawn: usize,
    blank: bool,
}

impl Unit {
    /// Part of a box or a scrollbar.
    fn is_line(&self) -> bool {
        self.cell
            .symbol()
            .starts_with(|ch| matches!(ch, '\u{2500}'..='\u{259f}'))
    }

    /// Khmer signs without a column of their own.
    fn signs(&self) -> usize {
        let symbol = self.cell.symbol();
        let khmer = |ch: &char| is_khmer(*ch) && ch.width() == Some(0);
        symbol.chars().filter(khmer).count()
    }
}

/// An invisible syllable: the terminal counts two columns for it and draws
/// three, because its vowel has a part before and a part after the letter.
const FILLER_SYLLABLE: &str = "\u{1b}[8m\u{179a}\u{17be}\u{1b}[28m";
const FILLER_COUNTED: usize = 2;
const FILLER_DRAWN: usize = 3;

/// Fill gaps with invisible syllables until up to `over` lost columns are won
/// back, without moving anything on screen. Returns what is left of `over`.
fn win_back_columns(units: &mut Vec<Unit>, mut over: usize) -> usize {
    let mut end = units.len();
    while over > 0 && end > 0 {
        let start = end
            - units[..end]
                .iter()
                .rev()
                .take_while(|unit| unit.blank)
                .count();
        // A blank on both sides keeps the filler from joining other letters.
        let mut at = end.saturating_sub(1);
        while over > 0 && at >= start + 1 + FILLER_DRAWN {
            at -= FILLER_DRAWN;
            let mut cell = units[at].cell.clone();
            cell.set_symbol(FILLER_SYLLABLE);
            units.splice(
                at..at + FILLER_DRAWN,
                [Unit {
                    cell,
                    counted: FILLER_COUNTED,
                    drawn: FILLER_DRAWN,
                    blank: false,
                }],
            );
            over -= FILLER_DRAWN - FILLER_COUNTED;
        }
        end = start.saturating_sub(1);
    }
    over
}

/// Whether drawing `row` as it is would make it slide.
pub(crate) fn slides(row: &[Cell]) -> bool {
    // A letter below may sit in the cell after its sign, so any Khmer counts.
    row.iter()
        .any(|cell| cell.symbol().chars().next().is_some_and(is_khmer))
}

/// Lay out `row` so that, after the terminal's slide, every symbol is drawn in
/// the column it has in `row`. Fills the whole width of the row.
///
/// The terminal cannot draw past its last column, so `n` lost columns leave the
/// last `n` columns of the row unreachable. Gaps in the row win them back.
pub(crate) fn arrange(row: &[Cell]) -> Vec<Piece> {
    let mut units: Vec<Unit> = Vec::with_capacity(row.len());
    let mut drawn = 0; // columns on screen so far
    let mut after_text = 0; // first unit after the last sliding one
    let mut i = 0;
    let blank_like = |cell: &Cell| {
        let mut blank = cell.clone();
        blank.set_symbol(" ");
        Unit {
            cell: blank,
            counted: 1,
            drawn: 1,
            blank: true,
        }
    };
    while i < row.len() {
        let mut text = String::from(row[i].symbol());
        // A syllable may be drawn in fewer columns than its symbol is measured
        // to be wide, so the next cell counts even if the symbol would cover it.
        let khmer = text.starts_with(is_khmer);
        let mut width = if khmer {
            1
        } else {
            crate::fast::symbol_width(&text).max(1)
        };
        while text.ends_with(COENG) {
            let Some(next) = row.get(i + width).map(Cell::symbol) else {
                break;
            };
            if !next.starts_with(|ch| ('\u{1780}'..='\u{17b3}').contains(&ch)) {
                break;
            }
            text.push_str(next);
            width += crate::fast::symbol_width(next).max(1);
        }
        let blank = matches!(text.as_str(), " " | "\u{a0}" | "");
        if blank && drawn > i {
            // Already covered by the letters before it.
            i += 1;
            continue;
        }
        while drawn < i {
            units.push(blank_like(&row[drawn]));
            drawn += 1;
        }
        if blank {
            units.push(blank_like(&row[i]));
            drawn += 1;
        } else {
            let (counted, columns) = if khmer {
                let print = print(&text);
                text = print.text;
                (print.counted, print.drawn)
            } else {
                (width, width)
            };
            let mut cell = row[i].clone();
            cell.set_symbol(&text);
            units.push(Unit {
                cell,
                counted,
                drawn: columns,
                blank: false,
            });
            drawn += columns;
            if counted > columns {
                after_text = units.len();
            }
        }
        i += width;
    }
    while drawn < row.len() {
        units.push(blank_like(&row[drawn]));
        drawn += 1;
    }

    let over = units
        .iter()
        .map(|unit| unit.counted)
        .sum::<usize>()
        .saturating_sub(row.len());
    let mut over = win_back_columns(&mut units, over);
    // What still does not fit goes: only an edge or a scrollbar is left out, as
    // a gap in it is better than a piece in the wrong place. Text moves left.
    let only_lines = units
        .iter()
        .rev()
        .take_while(|unit| unit.blank || unit.is_line());
    if only_lines.map(|unit| unit.counted).sum::<usize>() >= over {
        over = 0;
    }
    let mut at = units.len();
    while over > 0 && at > after_text {
        at -= 1;
        // Keep one blank of each gap, except at the end of the row.
        let gap_goes_on = at + 1 == units.len() || (at > after_text && units[at - 1].blank);
        if units[at].blank && gap_goes_on {
            units.remove(at);
            over -= 1;
        }
    }

    let mut pieces = Vec::with_capacity(units.len());
    let (mut column, mut drawn, mut signs) = (0, 0, 0);
    for mut unit in units {
        if column + unit.counted > row.len() {
            break;
        }
        signs += unit.signs();
        column += unit.counted;
        drawn += unit.drawn;
        if let Some(cell) = row.get((drawn - unit.drawn).saturating_sub(signs - unit.signs())) {
            unit.cell.bg = cell.bg;
        }
        pieces.push(((column - unit.counted) as u16, unit.cell));
    }
    // Letters drawn in more columns than counted leave cells to clear.
    while column < row.len() {
        pieces.push((column as u16, blank_like(&row[row.len() - 1]).cell));
        column += 1;
    }
    pieces
}

#[cfg(test)]
mod tests {
    use alloc::string::ToString;
    use alloc::vec;

    use super::*;
    use crate::buffer::Buffer;
    use crate::layout::Rect;
    use crate::style::Style;

    /// What Apple Terminal draws for `pieces`, one string per screen column.
    fn screen(pieces: &[Piece], width: usize) -> Vec<String> {
        let mut out = vec![];
        for (_, cell) in pieces {
            if cell.symbol() == FILLER_SYLLABLE {
                out.resize(out.len() + FILLER_DRAWN, String::from(" "));
                continue;
            }
            let text = cell.symbol();
            let drawn = if text.contains(is_khmer) {
                measure(text).1
            } else {
                crate::fast::symbol_width(text)
            };
            out.push(text.to_string());
            for _ in 1..drawn {
                out.push(String::new());
            }
        }
        out.resize(width.max(out.len()), String::new());
        out
    }

    fn row(text: &str, edge: u16, width: u16) -> Buffer {
        let mut buf = Buffer::empty(Rect::new(0, 0, width, 1));
        buf.set_string(0, 0, text, Style::default());
        buf.set_string(edge, 0, "|", Style::default());
        buf
    }

    #[test]
    fn a_background_stays_with_its_text() {
        use crate::style::Color;

        let mut buf = row("ប្រែជាអង់គ្លេស app.rs end", 38, 40);
        let from = (0..40).find(|&x| buf[(x, 0)].symbol() == "a").unwrap();
        for x in from..from + 6 {
            buf[(x, 0)].bg = Color::Blue;
        }
        let pieces = arrange(&buf.content);
        // Where the terminal draws each piece, and its background.
        let (mut column, mut signs) = (0, 0);
        let (mut text, mut blue) = (vec![], vec![]);
        for (_, cell) in &pieces {
            let symbol = cell.symbol();
            let columns = match symbol {
                FILLER_SYLLABLE => FILLER_DRAWN,
                _ if symbol.contains(is_khmer) => measure(symbol).1,
                _ => 1,
            };
            if "app.rs".contains(symbol) {
                text.push(column);
            }
            if cell.bg == Color::Blue {
                blue.push(column - signs);
            }
            column += columns;
            let zero = |ch: &char| is_khmer(*ch) && ch.width() == Some(0);
            signs += symbol.chars().filter(zero).count();
        }
        assert_eq!(
            text,
            (usize::from(from)..usize::from(from) + 6).collect::<Vec<_>>()
        );
        assert_eq!(blue, text);
    }

    #[test]
    fn matches_the_columns_seen_in_apple_terminal() {
        for (text, counted, drawn) in [
            ("ម្ម", 2, 1),
            ("ខ្ញុំ", 2, 1),
            ("ស្ដី", 2, 1),
            ("ខ្មែ", 3, 2),
            ("ឲ្យ", 2, 1),
            ("ប្រា", 3, 1),
            ("ល្បី", 2, 1),
            ("ល្បា", 3, 1),
            ("ដោ", 2, 2),
            ("នេះ", 3, 3),
            ("ហើ", 2, 3),
            ("លៀ", 2, 3),
            ("គ្រឿ", 3, 3),
            ("ន្ត្រា", 4, 1),
        ] {
            let (c, d, _) = measure(text);
            assert_eq!((c, d), (counted, drawn), "{text}");
        }
    }

    #[test]
    fn ro_gets_its_own_column_in_front() {
        for (text, printed) in [
            ("ប្រា", " ្របា"),
            ("ព្រះ", " ្រពះ"),
            ("ស្ត្រី", " ្រស្តី"),
            // Left alone: beside on the right, or the vowel goes around both.
            ("ល្បី", "ល្បី"),
            ("ប្រើ", "ប្រើ"),
            ("ទ្យា", "ទ្យា"),
            ("ខ្មែ", "ខ្មែ"),
            ("ក", "ក"),
            ("្រ", "្រ"),
        ] {
            assert_eq!(separate(text), printed, "{text}");
        }
    }

    #[test]
    fn a_final_reahmuk_is_not_hidden_by_a_wide_letter() {
        for (text, printed) in [
            ("នោះ", "នោ ៖"),
            ("ឈ្មោះ", "ឈ្មោ  ៖"),
            ("ព្រះ", " ្រពះ"),
            ("នេះ", "នេះ"),
            ("ហើ", "ហេី"),
        ] {
            assert_eq!(print(text).text, printed, "{text}");
        }
    }

    /// Every consonant with every letter below and every vowel.
    #[test]
    fn every_syllable_has_room_and_keeps_the_row_straight() {
        let letters = || ('\u{1780}'..='\u{17a2}').chain('\u{17a5}'..='\u{17b3}');
        let vowels = || core::iter::once(None).chain(('\u{17b6}'..='\u{17c8}').map(Some));
        for base in letters() {
            for low in core::iter::once(None).chain(letters().map(Some)) {
                for vowel in vowels() {
                    let mut text = String::from(base);
                    if let Some(low) = low {
                        text.push(COENG);
                        text.push(low);
                    }
                    text.extend(vowel);
                    let print = print(&text);
                    assert!(print.needed >= print.drawn, "{text}");
                    assert!(lost_columns(&text) <= 3, "{text}");
                    let mut row = vec![Cell::EMPTY; 16];
                    row[0].set_symbol(&text);
                    let next = sliding_columns(&text);
                    row[next].set_symbol("|");
                    let shown = screen(&arrange(&row), 16);
                    assert_eq!(shown[next], "|", "{text}: {shown:?}");
                }
            }
        }
    }

    #[test]
    fn what_follows_joined_letters_stays_in_its_column() {
        for text in ["ខ្ញុំកស្ដីកម្មកខ្ញុំក", "សួស្ដី ខ្មែរ ok", "កម្ពុជា", "plain"]
        {
            let buf = row(text, 30, 60);
            let shown = screen(&arrange(buf.content()), 60);
            assert_eq!(shown[30], "|", "{text}: {shown:?}");
        }
    }

    #[test]
    fn an_edge_at_the_end_stays_in_its_column() {
        for text in ["ខ្ញុំកស្ដីកម្មក", "ក្រុមប្រឹក្សាស្រុក", "សួស្ដី"]
        {
            for width in [40, 60, 90] {
                let buf = row(text, width - 1, width);
                let pieces = arrange(buf.content());
                let counted: usize = pieces.last().map_or(0, |(x, _)| usize::from(*x));
                assert!(counted < usize::from(width), "{text}");
                let shown = screen(&pieces, width.into());
                assert_eq!(
                    shown[usize::from(width) - 1],
                    "|",
                    "{text} {width}: {shown:?}"
                );
            }
        }
    }

    #[test]
    fn an_edge_that_does_not_fit_is_left_out() {
        let mut buf = row("ខ្ញុំកស្ដីកម្មក", 18, 20);
        for x in [16, 18] {
            buf[(x, 0)].set_symbol("│");
        }
        let shown = screen(&arrange(buf.content()), 20);
        for (x, symbol) in shown.iter().enumerate() {
            assert!(symbol != "│" || x == 16 || x == 18, "{x}: {shown:?}");
        }
    }

    #[test]
    fn plain_rows_are_unchanged() {
        let buf = row("a 日本 b", 20, 30);
        assert!(!slides(buf.content()));
        for (column, cell) in arrange(buf.content()) {
            assert_eq!(cell.symbol(), buf[(column, 0)].symbol());
        }
    }
}
