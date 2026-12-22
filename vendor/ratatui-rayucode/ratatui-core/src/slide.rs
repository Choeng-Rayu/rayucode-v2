//! ratatui-rayucode: keep rows straight in terminals that slide joined text.
//!
//! Apple Terminal gives each Khmer letter a column of its own, but when a letter
//! joins the one before it (written below it, or fused with it) only one column
//! is drawn, and *everything* after it on the row slides left, wherever the
//! cursor was placed. The slide is predictable, so a row with such text is laid
//! out here with the lost columns added back right after the letters. The
//! terminal's own cursor does not slide.

use alloc::string::String;
use alloc::vec::Vec;

use unicode_width::UnicodeWidthChar;

use crate::buffer::Cell;

/// Puts the next letter below this one.
const COENG: char = '\u{17d2}';

fn is_khmer(ch: char) -> bool {
    ('\u{1780}'..='\u{17ff}').contains(&ch)
}

/// Columns the terminal counts for `text` but does not draw.
///
/// Checked against the macOS text engine for every consonant, letter below and
/// vowel combination.
pub(crate) fn lost_columns(text: &str) -> usize {
    let mut lost = 0;
    let mut below = false;
    for ch in text.chars() {
        // These letters keep a part beside the one above them, so they are drawn.
        let beside = matches!(ch, 'ឃ' | 'ឈ' | 'ឍ' | 'ប' | 'យ' | 'រ' | 'ឞ' | 'ស' | 'ឡ');
        if below && ('\u{1780}'..='\u{17b3}').contains(&ch) && !beside {
            lost += 1;
        }
        // The vowel aa fuses with its letter.
        if ch == '\u{17b6}' {
            lost += 1;
        }
        below = ch == COENG;
    }
    lost
}

/// One printed piece: its first column as the terminal counts, and its content.
pub(crate) type Piece = (u16, Cell);

struct Unit {
    cell: Cell,
    /// Columns the terminal counts.
    counted: usize,
    blank: bool,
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
/// last `n` columns of the row unreachable. Blanks after the text give way first
/// then, which keeps an edge on screen, only further left.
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
            blank: true,
        }
    };
    while i < row.len() {
        let mut text = String::from(row[i].symbol());
        let mut width = crate::fast::symbol_width(&text).max(1);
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
            let khmer = text.starts_with(is_khmer);
            let counted = if khmer {
                text.chars().map(|ch| ch.width().unwrap_or(0)).sum()
            } else {
                width
            };
            let lost = if khmer { lost_columns(&text) } else { 0 };
            let mut cell = row[i].clone();
            cell.set_symbol(&text);
            units.push(Unit {
                cell,
                counted,
                blank: false,
            });
            drawn += counted.saturating_sub(lost);
            if lost > 0 {
                after_text = units.len();
            }
        }
        i += width;
    }
    while drawn < row.len() {
        units.push(blank_like(&row[drawn]));
        drawn += 1;
    }

    let mut over = units
        .iter()
        .map(|unit| unit.counted)
        .sum::<usize>()
        .saturating_sub(row.len());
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
    let mut column = 0;
    for unit in units {
        if column + unit.counted > row.len() {
            break;
        }
        pieces.push((column as u16, unit.cell));
        column += unit.counted;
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
            let text = cell.symbol();
            let counted: usize = text.chars().map(|ch| ch.width().unwrap_or(0)).sum();
            out.push(text.to_string());
            for _ in 1..counted - lost_columns(text) {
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
    fn matches_the_columns_seen_in_apple_terminal() {
        for (text, lost) in [
            ("ម្ម", 1),
            ("ខ្ញុំ", 1),
            ("ស្ដី", 1),
            ("ខ្មែ", 1),
            ("ឲ្យ", 0),
            ("ស្រុ", 0),
            ("នេះ", 0),
            ("ហើ", 0),
            ("គ្រឿ", 0),
            ("ណា", 1),
            ("ន្ត្រា", 2),
            ("abc", 0),
        ] {
            assert_eq!(lost_columns(text), lost, "{text}");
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
    fn an_edge_at_the_end_stays_on_screen() {
        let buf = row("ខ្ញុំកស្ដីកម្មក", 39, 40);
        let pieces = arrange(buf.content());
        assert_eq!(pieces.last().unwrap().1.symbol(), "|");
        let shown = screen(&pieces, 40);
        assert_eq!(shown.iter().position(|s| s == "|"), Some(36));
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
