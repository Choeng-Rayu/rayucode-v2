//! Khmer letters that Rayu joins itself.
//!
//! A terminal draws text in columns, and joined letters do not fit in that: every
//! terminal places, cuts or overlaps them in its own way. The font Rayu Khmer has
//! each letter group ready-made instead, cut into pieces of one column. Pieces are
//! private characters, like the icons in other fonts, so a terminal only has to
//! print them one after the other.
use std::collections::HashMap;
use std::sync::LazyLock;

/// Puts the next letter below this one.
const COENG: char = '\u{17d2}';
/// Stands for the letter that a vowel or sign misses.
const RING: &str = "◌";
/// Letter ro, which stands in front of the letter it is written below.
const RO: &str = "រ";
/// The first piece of each style of the font. Icon fonts use the private characters
/// before them, and the emoji font of most Linux systems some of the last ones.
const FIRST: [u32; 3] = [0xf9400, 0xfb700, 0xf2000];

/// The letters and signs that the font has pieces for, by name.
static LISTS: LazyLock<HashMap<&str, Vec<&str>>> = LazyLock::new(|| {
    include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../assets/fonts/rayu-khmer/pieces.txt"
    ))
    .lines()
    .filter(|line| !line.starts_with('#'))
    .filter_map(|line| line.split_once('='))
    .map(|(name, value)| {
        let value = value.trim();
        let items = if value.contains(' ') || value == "-" {
            let word = |word| if word == "-" { "" } else { word };
            value.split_whitespace().map(word).collect()
        } else {
            let letter = |(at, ch): (usize, char)| &value[at..at + ch.len_utf8()];
            value.char_indices().map(letter).collect()
        };
        (name.trim(), items)
    })
    .collect()
});

fn list(name: &str) -> &'static [&'static str] {
    LISTS.get(name).map_or(&[], Vec::as_slice)
}

/// Every part is one letter or a few signs, or empty.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Piece<'a> {
    /// A main letter, the letter below it or the start of the one beside it, and
    /// its signs.
    Base(&'a str, &'a str, &'a str),
    /// A letter that is written below and stands up beside the main one.
    Beside(&'a str, &'a str),
    /// A letter that is written below, in a column of its own.
    Under(&'a str),
    /// Ro with the vowel before it, longer around another letter below.
    Ro(&'a str, bool),
    /// The end of ឿ and ៀ behind the letter, longer in the same way.
    Tail(&'a str, bool),
    /// The part of a vowel that stands before the letter.
    Front(&'a str),
    Alone(&'a str),
}

impl Piece<'_> {
    fn columns(self) -> u32 {
        match self {
            Self::Base(base, _, _) if list("wide").contains(&base) => 2,
            Self::Base(base, _, signs)
                if signs.contains(['ា', 'ៅ']) && list("wide_aa").contains(&base) =>
            {
                2
            }
            Self::Alone("៘") => 4,
            Self::Alone("៚") => 2,
            _ => 1,
        }
    }
}

/// The number of each piece, in the order of the font. All styles have the same.
///
/// These are the loops of `add_all` in `assets/fonts/rayu-khmer/build/make_font.py`.
static NUMBERS: LazyLock<HashMap<Piece<'static>, u32>> = LazyLock::new(|| {
    let mut numbers = HashMap::new();
    let mut next = 0;
    let mut add = |piece: Piece<'static>| {
        numbers.insert(piece, next);
        next += piece.columns();
    };
    for base in list("bases") {
        for signs in list("signs") {
            add(Piece::Base(base, "", signs));
        }
    }
    for base in list("vowels") {
        for signs in list("vowel_signs") {
            add(Piece::Base(base, "", signs));
        }
    }
    for base in list("bases") {
        for low in list("below") {
            for signs in list(&format!("{base}{low}")) {
                add(Piece::Base(base, low, signs));
            }
        }
    }
    for base in list("bases").iter().chain(list("vowels")) {
        for beside in list("beside") {
            add(Piece::Base(base, beside, ""));
        }
    }
    for beside in list("beside") {
        for signs in list("signs") {
            add(Piece::Beside(beside, signs));
        }
    }
    for low in list("below") {
        add(Piece::Under(low));
    }
    for longer in [false, true] {
        for front in ["", "េ", "ែ", "ៃ"] {
            add(Piece::Ro(front, longer));
        }
        for vowel in ["ឿ", "ៀ"] {
            add(Piece::Tail(vowel, longer));
        }
    }
    for front in ["េ", "ែ", "ៃ"] {
        add(Piece::Front(front));
    }
    for ch in list("alone") {
        add(Piece::Alone(ch));
    }
    for signs in list("signs") {
        add(Piece::Base(RING, "", signs));
    }
    numbers
});

/// The characters printed so far, in one style of the font.
struct Printed {
    style: usize,
    text: String,
}

impl Printed {
    /// Add the characters of `piece`. `None` if the font does not have it.
    fn push(&mut self, piece: Piece<'_>) -> Option<()> {
        let first = FIRST.get(self.style)? + NUMBERS.get(&piece)?;
        let chars = (first..first + piece.columns()).filter_map(char::from_u32);
        self.text.extend(chars);
        Some(())
    }
}

/// The letters of a syllable, sorted by where they are drawn.
#[derive(Default)]
struct Group {
    base: String,
    /// Written below the base, without ro.
    below: Vec<String>,
    ro: bool,
    front: &'static str,
    signs: Vec<char>,
    tail: &'static str,
    last: Vec<char>,
}

impl Group {
    /// `None` for letters in an order that no font draws well, such as a vowel
    /// without a letter.
    fn read(text: &str) -> Option<Self> {
        let mut chars = text.chars();
        let mut group = Self::default();
        match chars.next()? {
            // Two old letters that look like others.
            'ឣ' => group.base.push('អ'),
            'ឤ' => {
                group.base.push('អ');
                group.signs.push('ា');
            }
            ch => group.base.push(ch),
        }
        while let Some(ch) = chars.next() {
            match ch {
                COENG => {
                    // At the end the next letter is not typed yet.
                    let Some(letter) = chars.next().map(String::from) else {
                        break;
                    };
                    if letter != RO {
                        group.below.push(letter);
                    } else if std::mem::replace(&mut group.ro, true) {
                        return None;
                    }
                }
                'ើ' => group.vowel("េ", Some('ី'), "")?,
                'ោ' => group.vowel("េ", Some('ា'), "")?,
                'ៅ' => group.vowel("េ", Some('ៅ'), "")?,
                'ឿ' => group.vowel("េ", Some('ឿ'), "ឿ")?,
                'ៀ' => group.vowel("េ", Some('ៀ'), "ៀ")?,
                'េ' => group.vowel("េ", None, "")?,
                'ែ' => group.vowel("ែ", None, "")?,
                'ៃ' => group.vowel("ៃ", None, "")?,
                'ះ' | 'ៈ' => group.last.push(ch),
                // Not visible.
                '\u{17b4}' | '\u{17b5}' | '\u{200b}'..='\u{200d}' => {}
                '\u{17b6}'..='\u{17dd}' => group.sign(ch),
                _ => return None,
            }
        }
        group.signs.sort_by_key(|sign| match sign {
            '៉' | '៊' => 0,
            '៌' => 1,
            'ុ' | 'ូ' | 'ួ' => 2,
            'ិ' | 'ី' | 'ឹ' | 'ឺ' => 3,
            'ា' | 'ៅ' | 'ឿ' | 'ៀ' => 4,
            _ => 5,
        });
        Some(group)
    }

    fn vowel(&mut self, front: &'static str, sign: Option<char>, tail: &'static str) -> Option<()> {
        if !self.front.is_empty() && self.front != front {
            return None;
        }
        self.front = front;
        if !tail.is_empty() {
            self.tail = tail;
        }
        if let Some(sign) = sign {
            self.sign(sign);
        }
        Some(())
    }

    /// A sign typed twice is drawn in the same place, so once is enough.
    fn sign(&mut self, sign: char) {
        if !self.signs.contains(&sign) {
            self.signs.push(sign);
        }
    }

    /// Add the pieces to `out`. `full_letter_next` is for a letter that belongs
    /// below this one but has no small form.
    fn print(&self, out: &mut Printed, full_letter_next: bool) -> Option<()> {
        let base = self.base.as_str();
        if self.ro {
            out.push(Piece::Ro(self.front, !self.below.is_empty()))?;
        } else if !self.front.is_empty() {
            out.push(Piece::Front(self.front))?;
        }
        let signs: String = self.signs.iter().collect();
        let (low, beside): (Vec<&str>, Vec<&str>) = self
            .below
            .iter()
            .map(String::as_str)
            .partition(|letter| list("below").contains(letter));
        let mut under = low.as_slice();
        if let [first, .., last] | [first @ last] = beside.as_slice() {
            out.push(Piece::Base(base, first, ""))?;
            for letter in &beside[..beside.len() - 1] {
                out.push(Piece::Beside(letter, ""))?;
            }
            out.push(Piece::Beside(last, &signs))?;
        } else if let Some((first, others)) = low.split_first()
            && out.push(Piece::Base(base, first, &signs)).is_some()
        {
            under = others;
        } else if !full_letter_next
            || out
                .push(Piece::Base(base, "", &format!("{signs}{COENG}")))
                .is_none()
        {
            out.push(Piece::Base(base, "", &signs))?;
        }
        for letter in under {
            out.push(Piece::Under(letter))?;
        }
        if !self.tail.is_empty() {
            out.push(Piece::Tail(self.tail, self.ro || !self.below.is_empty()))?;
        }
        for ch in &self.last {
            out.push(Piece::Alone(ch.encode_utf8(&mut [0; 4])))?;
        }
        Some(())
    }
}

/// Where `text` has a letter that belongs below but has no small form.
fn full_letter_below(text: &str) -> Option<usize> {
    text.match_indices(COENG).map(|(at, _)| at).find(|at| {
        let next = &text[at + COENG.len_utf8()..];
        let letter = next.chars().next().map_or(0, char::len_utf8);
        let letter = &next[..letter];
        !letter.is_empty()
            && letter != RO
            && !list("below").contains(&letter)
            && !list("beside").contains(&letter)
    })
}

/// `syllable` as pieces of the font in one of its styles, one character for each
/// column. `None` if it has something else than Khmer, or the old sign ៓.
///
/// What no font can join, such as two different vowels on one letter, is drawn part by
/// part. So the columns of any Khmer text are known, however it was typed.
pub(super) fn pieces(syllable: &str, style: usize) -> Option<String> {
    if let Some(joined) = joined_pieces(syllable, style) {
        return Some(joined);
    }
    /// More chars than a syllable of real text has.
    const LONGEST: usize = 12;
    let mut out = String::new();
    let mut rest = syllable;
    while !rest.is_empty() {
        let ends = rest.char_indices().map(|(at, ch)| at + ch.len_utf8());
        let ends: Vec<usize> = ends.take(LONGEST).collect();
        let (end, part) = ends.into_iter().rev().find_map(|end| {
            let part = &rest[..end];
            let part = joined_pieces(part, style)
                .or_else(|| joined_pieces(&format!("{RING}{part}"), style))?;
            Some((end, part))
        })?;
        out.push_str(&part);
        rest = &rest[end..];
    }
    (!out.is_empty()).then_some(out)
}

/// The pieces of a syllable that the font can join as a whole.
fn joined_pieces(syllable: &str, style: usize) -> Option<String> {
    let mut out = Printed {
        style,
        text: String::new(),
    };
    if list("alone").contains(&syllable) {
        out.push(Piece::Alone(syllable))?;
        return Some(out.text);
    }
    let mut rest = syllable;
    while let Some(at) = full_letter_below(rest) {
        Group::read(&rest[..at])?.print(&mut out, true)?;
        rest = &rest[at + COENG.len_utf8()..];
    }
    Group::read(rest)?.print(&mut out, false)?;
    Some(out.text)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Letters from every part of the lists, with their numbers in released fonts.
    const RELEASED: [(&str, &[u32]); 8] = [
        ("ក", &[0xf9400]),
        ("កា", &[0xf9408]),
        ("ឥ", &[0xfa238]),
        ("ខ្ម", &[0xfa3de]),
        ("ហ្វ៊ី", &[0xfafb4]),
        ("ក្យ", &[0xfb012, 0xfb2f2]),
        ("ឆ្អឹ", &[0xfa5aa]),
        ("៛", &[0xfb44c]),
    ];

    /// How the pieces of `text` were made, for reading.
    fn parts(text: &str) -> Vec<Piece<'static>> {
        let printed = pieces(text, 0).unwrap_or_else(|| panic!("no pieces for {text}"));
        let mut out: Vec<Piece<'static>> = Vec::new();
        for ch in printed.chars() {
            let start = |(_, number): &(&Piece<'static>, &u32)| FIRST[0] + **number == ch as u32;
            if let Some((piece, _)) = NUMBERS.iter().find(start) {
                out.push(*piece);
            }
        }
        out
    }

    #[test]
    fn the_font_has_exactly_these_pieces_in_every_style() {
        let count: u32 = NUMBERS.keys().map(|piece| piece.columns()).sum();
        let regular = include_bytes!("../../../../assets/fonts/rayu-khmer/RayuKhmer-Regular.ttf");
        let bold = include_bytes!("../../../../assets/fonts/rayu-khmer/RayuKhmer-Bold.ttf");
        for font in [regular.as_slice(), bold.as_slice()] {
            for first in FIRST {
                // The character map of the font: from the first to the last piece.
                let mut range = first.to_be_bytes().to_vec();
                range.extend((first + count - 1).to_be_bytes());
                assert!(
                    font.windows(range.len()).any(|bytes| bytes == range),
                    "build the font again after changing pieces.txt"
                );
            }
        }
    }

    #[test]
    fn released_numbers_keep_their_pieces() {
        // Installed fonts and Rayu must agree, also across versions.
        for (text, expected) in RELEASED {
            let chars: Vec<u32> = pieces(text, 0).unwrap().chars().map(u32::from).collect();
            assert_eq!(chars, expected, "{text}");
        }
    }

    #[test]
    fn no_piece_uses_a_character_of_another_font() {
        let count: u32 = NUMBERS.keys().map(|piece| piece.columns()).sum();
        for first in FIRST {
            assert!(first > 0xf1af0, "Nerd Fonts");
            let emoji = 0xfe4e5..=0xfe837;
            assert!(first + count <= *emoji.start() || first > *emoji.end());
        }
    }

    #[test]
    fn styles_differ_only_in_their_range() {
        let first = pieces("ស្ត្រី", 0).unwrap();
        for (style, start) in FIRST.into_iter().enumerate() {
            let other = pieces("ស្ត្រី", style).unwrap();
            for (a, b) in first.chars().zip(other.chars()) {
                assert_eq!(a as u32 - FIRST[0], b as u32 - start);
            }
        }
        assert_eq!(pieces("ក", FIRST.len()), None);
    }

    #[test]
    fn letters_are_printed_from_left_to_right() {
        use Piece::*;
        for (text, expected) in [
            ("ក", vec![Base("ក", "", "")]),
            ("ខ្មែ", vec![Front("ែ"), Base("ខ", "ម", "")]),
            ("ស្រុ", vec![Ro("", false), Base("ស", "", "ុ")]),
            ("ស្ត្រី", vec![Ro("", true), Base("ស", "ត", "ី")]),
            ("ហើ", vec![Front("េ"), Base("ហ", "", "ី")]),
            (
                "គ្រឿ",
                vec![Ro("េ", false), Base("គ", "", "ឿ"), Tail("ឿ", true)],
            ),
            ("ប្បា", vec![Base("ប", "ប", ""), Beside("ប", "ា")]),
            ("ព្រះ", vec![Ro("", false), Base("ព", "", ""), Alone("ះ")]),
            ("៥", vec![Alone("៥")]),
        ] {
            assert_eq!(parts(text), expected, "{text}");
        }
    }

    #[test]
    fn signs_may_be_typed_in_any_order() {
        for (one, other) in [
            ("ម៉្លេះ", "ម្ល៉េះ"),
            ("ទាំ", "ទំា"),
            ("គ៌ា", "គា៌"),
            ("ហើ", "ហេី"),
            ("នោ", "នេា"),
            ("ក្រុ", "កុ្រ"),
            ("ប់", "ប់់"),
        ] {
            assert_eq!(pieces(one, 0), pieces(other, 0), "{one}");
        }
    }

    #[test]
    fn a_rare_pair_loses_no_letter() {
        use Piece::*;
        for (text, expected) in [
            // Two letters below, a pair no word has, and one with a rare sign.
            ("ហ្វ្លូ", vec![Base("ហ", "វ", "ូ"), Under("ល")]),
            ("ឃ្ឌី", vec![Base("ឃ", "", "ី"), Under("ឌ")]),
            ("ន្ត៉", vec![Base("ន", "", "៉"), Under("ត")]),
            ("ក្ស្មី", vec![Base("ក", "ស", ""), Beside("ស", "ី"), Under("ម")]),
            // No small form in the font.
            ("ខ្ឡួ", vec![Base("ខ", "", "្"), Base("ឡ", "", "ួ")]),
        ] {
            assert_eq!(parts(text), expected, "{text}");
        }
    }

    #[test]
    fn unfinished_and_broken_text_is_safe() {
        assert_eq!(
            pieces("ស្", 0),
            pieces("ស", 0),
            "the next letter is not typed yet"
        );
        for text in ["", "a", "ក្a"] {
            assert_eq!(pieces(text, 0), None, "{text}");
        }
    }

    #[test]
    fn what_no_font_can_join_is_drawn_in_parts() {
        use Piece::*;
        for (text, expected) in [
            ("ា", vec![Base("◌", "", "ា")]),
            ("ោ", vec![Front("េ"), Base("◌", "", "ា")]),
            ("្", vec![Base("◌", "", "")]),
            ("្ត", vec![Base("◌", "", ""), Under("ត")]),
            (
                "នែើ",
                vec![Front("ែ"), Base("ន", "", ""), Front("េ"), Base("◌", "", "ី")],
            ),
            (
                "ក្រ្រ",
                vec![Ro("", false), Base("ក", "", ""), Base("រ", "", "")],
            ),
        ] {
            assert_eq!(parts(text), expected, "{text}");
        }
    }

    #[test]
    fn any_khmer_text_has_pieces() {
        let khmer: Vec<char> = ('\u{1780}'..='\u{17e9}')
            .filter(|ch| !matches!(ch, '\u{17d3}' | '\u{17de}' | '\u{17df}'))
            .collect();
        // Keys hit at random, always the same ones.
        let mut key = 1u32;
        for length in (1..=8).cycle().take(20_000) {
            let text: String = (0..length)
                .map(|_| {
                    key = key.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    khmer[(key >> 16) as usize % khmer.len()]
                })
                .collect();
            assert!(
                pieces(&text, 0).is_some_and(|text| !text.is_empty()),
                "{text}"
            );
        }
    }
}
