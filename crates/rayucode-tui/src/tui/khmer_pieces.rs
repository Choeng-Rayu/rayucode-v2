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
/// Letter ro, which stands in front of the letter it is written below.
const RO: &str = "រ";
/// The first piece. Icon fonts use the private characters before it.
const FIRST: u32 = 0xf4000;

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
        let items = if value.contains(' ') {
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

/// The first character of each piece, in the order of the font.
///
/// These are the loops of `add_all` in `assets/fonts/rayu-khmer/build/make_font.py`.
static FIRST_CHARS: LazyLock<HashMap<Piece<'static>, u32>> = LazyLock::new(|| {
    let mut chars = HashMap::new();
    let mut next = FIRST;
    let mut add = |piece: Piece<'static>| {
        chars.insert(piece, next);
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
        for low in list(&format!("below.{base}")) {
            let loan = list("loans").contains(&format!("{base}{low}").as_str());
            let loan_signs = if loan { list("shift_signs") } else { &[] };
            for signs in list("low_signs").iter().chain(loan_signs) {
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
    chars
});

/// Add the characters of `piece` to `out`. `None` if the font does not have it.
fn push(out: &mut String, piece: Piece<'_>) -> Option<()> {
    let first = *FIRST_CHARS.get(&piece)?;
    out.extend((first..first + piece.columns()).filter_map(char::from_u32));
    Some(())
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
    fn print(&self, out: &mut String, full_letter_next: bool) -> Option<()> {
        let base = self.base.as_str();
        if self.ro {
            push(out, Piece::Ro(self.front, !self.below.is_empty()))?;
        } else if !self.front.is_empty() {
            push(out, Piece::Front(self.front))?;
        }
        let signs: String = self.signs.iter().collect();
        let (low, beside): (Vec<&str>, Vec<&str>) = self
            .below
            .iter()
            .map(String::as_str)
            .partition(|letter| list("below").contains(letter));
        let mut under = low.as_slice();
        if let [first, .., last] | [first @ last] = beside.as_slice() {
            push(out, Piece::Base(base, first, ""))?;
            for letter in &beside[..beside.len() - 1] {
                push(out, Piece::Beside(letter, ""))?;
            }
            push(out, Piece::Beside(last, &signs))?;
        } else if let Some((first, others)) = low.split_first()
            && push(out, Piece::Base(base, first, &signs)).is_some()
        {
            under = others;
        } else if !full_letter_next
            || push(out, Piece::Base(base, "", &format!("{signs}{COENG}"))).is_none()
        {
            push(out, Piece::Base(base, "", &signs))?;
        }
        for letter in under {
            push(out, Piece::Under(letter))?;
        }
        if !self.tail.is_empty() {
            push(
                out,
                Piece::Tail(self.tail, self.ro || !self.below.is_empty()),
            )?;
        }
        for ch in &self.last {
            push(out, Piece::Alone(ch.encode_utf8(&mut [0; 4])))?;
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

/// `syllable` as pieces, one character for each column. `None` if the font cannot
/// show all of it.
pub(super) fn pieces(syllable: &str) -> Option<String> {
    let mut out = String::new();
    if list("alone").contains(&syllable) {
        push(&mut out, Piece::Alone(syllable))?;
        return Some(out);
    }
    let mut rest = syllable;
    while let Some(at) = full_letter_below(rest) {
        Group::read(&rest[..at])?.print(&mut out, true)?;
        rest = &rest[at + COENG.len_utf8()..];
    }
    Group::read(rest)?.print(&mut out, false)?;
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// How the pieces of `text` were made, for reading.
    fn parts(text: &str) -> Vec<Piece<'static>> {
        let printed = pieces(text).unwrap_or_else(|| panic!("no pieces for {text}"));
        let mut out: Vec<Piece<'static>> = Vec::new();
        for ch in printed.chars() {
            let start = |(_, first): &(&Piece<'static>, &u32)| **first == ch as u32;
            if let Some((piece, _)) = FIRST_CHARS.iter().find(start) {
                out.push(*piece);
            }
        }
        out
    }

    #[test]
    fn the_font_has_exactly_these_pieces() {
        let count: u32 = FIRST_CHARS.keys().map(|piece| piece.columns()).sum();
        let regular = include_bytes!("../../../../assets/fonts/rayu-khmer/RayuKhmer-Regular.ttf");
        let bold = include_bytes!("../../../../assets/fonts/rayu-khmer/RayuKhmer-Bold.ttf");
        for font in [regular.as_slice(), bold.as_slice()] {
            // The character map of the font: from the first to the last piece.
            let mut range = FIRST.to_be_bytes().to_vec();
            range.extend((FIRST + count - 1).to_be_bytes());
            assert!(
                font.windows(range.len()).any(|bytes| bytes == range),
                "build the font again after changing pieces.txt"
            );
        }
    }

    #[test]
    fn released_numbers_keep_their_pieces() {
        // Installed fonts and Rayu must agree, also across versions.
        for (text, expected) in [("ក", vec![0xf4000]), ("កា", vec![0xf4008])] {
            let chars: Vec<u32> = pieces(text).unwrap().chars().map(|ch| ch as u32).collect();
            assert_eq!(chars, expected, "{text}");
        }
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
            assert_eq!(pieces(one), pieces(other), "{one}");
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
        assert_eq!(pieces("ស្"), pieces("ស"), "the next letter is not typed yet");
        for text in ["", "្", "ា", "្ត", "a", "ក្a", "នែើ", "ក្រ្រ"] {
            assert_eq!(pieces(text), None, "{text}");
        }
    }
}
