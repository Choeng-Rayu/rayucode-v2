//! Rows with Khmer text must keep their right edge straight.
//!
//! Terminals join Khmer letters into fewer columns than we count, or give them
//! more. These tests draw through the real `CrosstermBackend` into a tiny
//! terminal that does that, and check that everything else stays in its column.

use ratatui::backend::CrosstermBackend;
use ratatui::layout::Rect;
use ratatui::{Terminal, TerminalOptions, Viewport};

const WIDTH: usize = 40;
const COENG: char = '\u{17d2}';

/// How a terminal counts Khmer.
#[derive(Clone, Copy, Debug)]
enum Counts {
    /// A letter under another letter takes no column (Apple Terminal).
    Fewer,
    /// Every sign takes a column.
    More,
}

/// Replay `wire` and return the first row, one string per column.
fn screen(wire: &str, counts: Counts) -> Vec<String> {
    let mut row = vec![" ".to_string(); WIDTH + 8];
    let (mut col, mut last, mut after_coeng) = (0usize, 0usize, false);
    let mut chars = wire.chars();
    while let Some(ch) = chars.next() {
        if ch == '\u{1b}' {
            assert_eq!(chars.next(), Some('['));
            let mut args = String::new();
            let end = loop {
                let c = chars.next().expect("complete escape");
                if c.is_ascii_alphabetic() {
                    break c;
                }
                args.push(c);
            };
            if end == 'H' {
                col = args
                    .split(';')
                    .nth(1)
                    .map_or(0, |x| x.parse::<usize>().unwrap() - 1);
                after_coeng = false;
            }
            continue;
        }
        let khmer_sign = ('\u{17b4}'..='\u{17d3}').contains(&ch);
        let joins = matches!(counts, Counts::Fewer) && (khmer_sign || after_coeng);
        if joins {
            row[last].push(ch);
        } else {
            row[col] = ch.to_string();
            last = col;
            col += 1;
        }
        after_coeng = ch == COENG;
    }
    row
}

/// Draw each line as one frame on the same screen; return the raw bytes.
fn wire(frames: &[&str]) -> String {
    let mut out = Vec::new();
    {
        let mut terminal = Terminal::with_options(
            CrosstermBackend::new(&mut out),
            TerminalOptions {
                viewport: Viewport::Fixed(Rect::new(0, 0, WIDTH as u16, 1)),
            },
        )
        .unwrap();
        // Start from a full row: blanks are only written over older text, and that
        // is when a shifted cursor carries on to the edge.
        terminal
            .draw(|frame| {
                let full = "x".repeat(WIDTH);
                frame
                    .buffer_mut()
                    .set_string(0, 0, full, ratatui::style::Style::default());
            })
            .unwrap();
        for line in frames {
            terminal
                .draw(|frame| {
                    let buf = frame.buffer_mut();
                    buf.set_string(0, 0, line, ratatui::style::Style::default());
                    buf.set_string(30, 0, "1d ago │", ratatui::style::Style::default());
                })
                .unwrap();
        }
    }
    String::from_utf8(out).unwrap()
}

fn assert_edge_is_straight(frames: &[&str]) {
    let wire = wire(frames);
    for counts in [Counts::Fewer, Counts::More] {
        let row = screen(&wire, counts);
        assert_eq!(row[30..38].concat(), "1d ago │", "{counts:?}: {row:?}");
        assert_eq!(row[38..].concat().trim(), "", "{counts:?}: {row:?}");
    }
}

#[test]
fn the_edge_stays_straight_after_khmer_text() {
    // No vowel here takes a column of its own: after those the cursor is moved
    // anyway, which hides the shift.
    assert_edge_is_straight(&["ស្រុកស្រុកប្រុស"]);
    assert_edge_is_straight(&["\"Atithi\" (ស្រុក) ok"]);
}

#[test]
fn the_edge_stays_straight_when_khmer_text_changes() {
    let full = "x".repeat(WIDTH);
    assert_edge_is_straight(&["ខ្មែរ ស្រុក", "ស្រុក ប្រុស ស្រុក", &full, "ខ្ញុំ ស្រុក"]);
}

#[test]
fn nothing_old_shows_when_a_box_opens_over_khmer_text() {
    let old = "ស្រ្តីខ្មែរស្រ្តីខ្មែរ";
    let row = screen(&wire(&[old, "ស្រ្តី│box"]), Counts::Fewer);
    let text = row.concat();
    assert!(text.starts_with("ស្រ្តី "), "{text:?}");
    assert_eq!(text.matches('ខ').count(), 0, "{text:?}");
    assert_eq!(text.matches("│box").count(), 1, "{text:?}");
}

#[test]
fn words_in_a_khmer_sentence_keep_one_space_between_them() {
    let row = screen(&wire(&["ស្រុក ប្រុស ស្រុក"]), Counts::Fewer).concat();
    assert!(row.starts_with("ស្រុក ប្រុស ស្រុក  "), "{row:?}");
}

#[test]
fn plain_text_is_still_drawn_in_one_go() {
    // The backend resets its colors once per `draw` call.
    let wire = wire(&["hello │ 日本 world"]);
    assert_eq!(wire.matches("\u{1b}[0m").count(), 2, "{wire:?}");
}

/// In Apple Terminal a syllable can take fewer columns than it is measured to be
/// wide, so the next one starts under it.
#[test]
fn an_unchanged_khmer_row_is_not_drawn_again() {
    let mut out = Vec::new();
    {
        let options = TerminalOptions {
            viewport: Viewport::Fixed(Rect::new(0, 0, WIDTH as u16, 2)),
        };
        let mut terminal =
            Terminal::with_options(CrosstermBackend::new(&mut out), options).unwrap();
        terminal.set_slides_joined_text(true);
        for frame_number in ["1", "2", "3"] {
            terminal
                .draw(|frame| {
                    let buf = frame.buffer_mut();
                    for (x, syllable) in ["ប្រា", "ទា", "ន់"].into_iter().enumerate()
                    {
                        buf[(x as u16, 0)].set_symbol(syllable);
                    }
                    buf[(0, 1)].set_symbol(frame_number);
                })
                .unwrap();
        }
    }
    let wire = String::from_utf8(out).unwrap();
    assert_eq!(wire.matches("ទា").count(), 1, "{wire:?}");
    assert_eq!(wire.matches("ន់").count(), 1, "{wire:?}");
    assert!(wire.contains('3'));
}
