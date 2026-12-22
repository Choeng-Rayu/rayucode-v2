//! ratatui-rayucode: fast paths for the per-frame hot loops.
//!
//! Terminal transcripts are overwhelmingly printable ASCII. For such text every
//! byte is its own grapheme cluster with display width 1, so the full Unicode
//! segmentation and width tables can be skipped. Every helper falls back to the
//! exact upstream computation for anything outside printable ASCII.

use unicode_width::UnicodeWidthStr;

/// True when every byte is printable ASCII (0x20..=0x7E).
#[inline]
pub(crate) fn is_printable_ascii(s: &str) -> bool {
    s.bytes().all(|b| (0x20..0x7f).contains(&b))
}

/// Display width of `s`, identical to [`UnicodeWidthStr::width`].
#[inline]
pub fn str_width(s: &str) -> usize {
    if is_printable_ascii(s) {
        s.len()
    } else {
        s.width()
    }
}

/// Display width of a single cell symbol. Single printable ASCII bytes (the
/// common case) are width 1 without a table lookup.
#[inline]
pub(crate) fn symbol_width(s: &str) -> usize {
    match s.as_bytes() {
        [b] if (0x20..0x7f).contains(b) => 1,
        _ => s.width(),
    }
}

/// True when terminals disagree about how many columns `s` takes.
///
/// Scripts such as Khmer, Thai and Devanagari stack or join letters. We count
/// columns per grapheme, but a terminal may shape several graphemes into fewer
/// (or more) columns, so its cursor is not where we expect after printing them.
#[inline]
pub(crate) fn has_uncertain_width(s: &str) -> bool {
    // Everything below U+0590 encodes to a first byte under 0xD6.
    if s.as_bytes().first().is_none_or(|b| *b < 0xd6) {
        return false;
    }
    matches!(
        s.chars().next(),
        Some(
            '\u{0590}'..='\u{109f}'   // Hebrew, Arabic, Indic, Thai, Lao, Tibetan, Myanmar
            | '\u{1700}'..='\u{1aff}' // Philippine scripts, Khmer, Mongolian, Tai scripts
            | '\u{1b00}'..='\u{1c4f}' // Balinese, Sundanese, Batak, Lepcha
            | '\u{a800}'..='\u{a82f}'
            | '\u{a880}'..='\u{a95f}'
            | '\u{a980}'..='\u{aaff}'
            | '\u{abc0}'..='\u{abff}'
            | '\u{11000}'..='\u{11fff}'
        )
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uncertain_width_is_only_for_joining_scripts() {
        for s in ["ខ", "្", "ស្", "ไ", "न", "م"] {
            assert!(has_uncertain_width(s), "{s:?}");
        }
        for s in ["", "a", "é", "─", "│", "…", "日", "한", "👍", "🦊"] {
            assert!(!has_uncertain_width(s), "{s:?}");
        }
    }

    #[test]
    fn matches_unicode_width() {
        for s in [
            "",
            " ",
            "abc",
            "a\tb",
            "\u{1b}[0m",
            "héllo",
            "日本",
            "👍🏽",
            "\u{200b}",
            "~!@#",
            "\n",
            "a\r\nb",
        ] {
            assert_eq!(str_width(s), s.width(), "{s:?}");
            assert_eq!(symbol_width(s), s.width(), "{s:?}");
        }
    }
}

#[cfg(test)]
mod grapheme_parity {
    use alloc::vec::Vec;
    use unicode_segmentation::UnicodeSegmentation;

    use crate::style::Style;
    use crate::text::Span;

    #[test]
    fn ascii_fast_path_matches_upstream_segmentation() {
        for s in [
            "",
            "hello world",
            "a\tb",
            "x\ry",
            "fn main() {}",
            "héllo",
            "e\u{301}",
            "👍🏽 ok",
        ] {
            let span = Span::raw(s);
            let fast: Vec<&str> = span
                .styled_graphemes(Style::default())
                .map(|g| g.symbol)
                .collect();
            let upstream: Vec<&str> = s
                .graphemes(true)
                .filter(|g| !g.contains(char::is_control))
                .collect();
            assert_eq!(fast, upstream, "{s:?}");
        }
    }
}
