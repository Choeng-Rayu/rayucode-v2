//! Coalesce rapid raw key bursts into `Event::Paste` on platforms without
//! bracketed paste parsing (Windows / ConPTY / conhost).
//!
//! Crossterm 0.29's `WindowsEventSource` reads Win32 `INPUT_RECORD`s and never
//! emits `Event::Paste`. Because Windows Terminal / ConPTY / conhost intercept
//! `Ctrl+V` and right-click paste at the terminal layer and synthesize raw
//! `KEY_EVENT_RECORD`s (including `VK_RETURN` as `KeyCode::Enter`), pasting
//! multi-line text would otherwise submit one prompt per line.

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// Short hold window for an unconfirmed candidate burst (1–5 chars or a bare
/// Enter). Shorter than Windows hardware key auto-repeat (~30–33ms) and below
/// one 60fps frame, so single-keystroke typing stays responsive while pasted
/// characters arriving <1ms apart are caught before the first char leaks.
pub(crate) const PASTE_CANDIDATE_HOLD: Duration = Duration::from_millis(10);

/// Idle flush window once a burst is confirmed as a paste. Sized above 3×
/// Windows' default 15.6ms timer tick so ConPTY chunk gaps inside large
/// (30KB+) pastes do not split a single paste into multiple events.
pub(crate) const PASTE_ACTIVE_IDLE_FLUSH: Duration = Duration::from_millis(50);

/// Minimum rapid ASCII characters (<10ms apart, >1,200 WPM) to confirm a
/// single-line paste without newlines (e.g. URLs, file paths, API keys).
const PASTE_CONFIRM_MIN_ASCII_CHARS: usize = 6;

/// Higher threshold for single-line non-ASCII bursts so short Windows IME
/// commits (Korean/CJK/Khmer words of 2–15 chars with no Enter) replay as
/// normal `Event::Key` events across composer, pickers, and search overlays.
const PASTE_CONFIRM_MIN_NON_ASCII_CHARS: usize = 32;

/// Minimum rapid ASCII characters before a trailing Enter to confirm a
/// single-line paste ending in `\n` (keeps fast two-hand `y`/`ok`/`yes`+Enter
/// confirmations submitting normally).
const PASTE_CONFIRM_MIN_CHARS_BEFORE_ENTER: usize = 4;

/// Safety cap per synthesized `Event::Paste` payload (slightly above the 3 MiB
/// composer submit limit so oversized pastes still reach the normal notice).
const PASTE_MAX_BYTES: usize = 4 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PasteChar {
    Char(char),
    Enter,
    RawLf,
    Tab,
}

fn pasteable_char(key: &KeyEvent) -> Option<PasteChar> {
    if key
        .modifiers
        .intersects(KeyModifiers::SUPER | KeyModifiers::HYPER | KeyModifiers::META)
    {
        return None;
    }

    let has_ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let has_alt = key.modifiers.contains(KeyModifiers::ALT);

    match key.code {
        KeyCode::Enter if key.modifiers.is_empty() => Some(PasteChar::Enter),
        KeyCode::Tab if key.modifiers.is_empty() => Some(PasteChar::Tab),
        KeyCode::Char('\r') if key.modifiers.is_empty() => Some(PasteChar::Enter),
        KeyCode::Char('\n') if key.modifiers.is_empty() => Some(PasteChar::RawLf),
        KeyCode::Char(c) if !c.is_control() => match (has_ctrl, has_alt) {
            (false, false) => Some(PasteChar::Char(c)),
            // Windows AltGr layout-generated symbols arrive as Ctrl+Alt plus the
            // final printable symbol. Exclude ASCII alphanumerics, space, and
            // Hangul compatibility jamo so Ctrl+Alt shortcuts never match.
            (true, true)
                if c != ' '
                    && !c.is_ascii_alphanumeric()
                    && !matches!(c, '\u{3131}'..='\u{3163}') =>
            {
                Some(PasteChar::Char(c))
            }
            _ => None,
        },
        _ => None,
    }
}

pub(crate) struct PasteBurst {
    enabled: bool,
    held: Vec<Event>,
    buf: String,
    char_count: usize,
    enter_count: usize,
    has_content_after_enter: bool,
    all_ascii: bool,
    last_was_enter: bool,
    confirmed: bool,
    last_event_at: Option<Instant>,
    deferred: VecDeque<Event>,
    ready: VecDeque<Event>,
}

impl PasteBurst {
    pub(crate) fn new(enabled: bool) -> Self {
        Self {
            enabled,
            held: Vec::new(),
            buf: String::new(),
            char_count: 0,
            enter_count: 0,
            has_content_after_enter: false,
            all_ascii: true,
            last_was_enter: false,
            confirmed: false,
            last_event_at: None,
            deferred: VecDeque::new(),
            ready: VecDeque::new(),
        }
    }

    pub(crate) fn for_platform() -> Self {
        Self::new(cfg!(windows))
    }

    pub(super) fn is_confirmed(&self) -> bool {
        self.confirmed
    }

    fn has_pending(&self) -> bool {
        self.last_event_at.is_some()
    }

    fn current_timeout(&self) -> Duration {
        if self.confirmed {
            PASTE_ACTIVE_IDLE_FLUSH
        } else {
            PASTE_CANDIDATE_HOLD
        }
    }

    pub(crate) fn next_deadline(&self) -> Option<Instant> {
        self.last_event_at.map(|at| at + self.current_timeout())
    }

    fn should_confirm(&self) -> bool {
        self.enter_count >= 2
            || self.has_content_after_enter
            || (self.all_ascii
                && self.enter_count >= 1
                && self.char_count > PASTE_CONFIRM_MIN_CHARS_BEFORE_ENTER)
            || (self.all_ascii && self.char_count >= PASTE_CONFIRM_MIN_ASCII_CHARS)
            || (!self.all_ascii && self.char_count >= PASTE_CONFIRM_MIN_NON_ASCII_CHARS)
    }

    fn clear_active_state(&mut self) {
        self.held.clear();
        self.buf.clear();
        self.char_count = 0;
        self.enter_count = 0;
        self.has_content_after_enter = false;
        self.all_ascii = true;
        self.last_was_enter = false;
        self.confirmed = false;
        self.last_event_at = None;
    }

    pub(super) fn flush_now(&mut self) {
        if !self.has_pending() {
            return;
        }
        if self.confirmed {
            let text = std::mem::take(&mut self.buf);
            self.clear_active_state();
            if !text.is_empty() {
                self.ready.push_back(Event::Paste(text));
            }
            self.ready.extend(self.deferred.drain(..));
        } else {
            self.ready.extend(self.held.drain(..));
            self.ready.extend(self.deferred.drain(..));
            self.clear_active_state();
        }
    }

    pub(crate) fn expire(&mut self, now: Instant) {
        if let Some(at) = self.last_event_at
            && now.duration_since(at) >= self.current_timeout()
        {
            self.flush_now();
        }
    }

    pub(crate) fn push(&mut self, event: Event, now: Instant) {
        if !self.enabled {
            self.ready.push_back(event);
            return;
        }

        self.expire(now);

        match &event {
            Event::Key(key) if key.kind == KeyEventKind::Release => {
                if !self.has_pending() {
                    self.ready.push_back(event);
                    return;
                }
                if !self.confirmed {
                    self.held.push(event);
                } else if !matches!(key.code, KeyCode::Char(_) | KeyCode::Enter | KeyCode::Tab) {
                    self.deferred.push_back(event);
                }
                return;
            }
            Event::Key(key) if matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat) => {
                if let Some(pchar) = pasteable_char(key) {
                    if self.confirmed && self.buf.len() >= PASTE_MAX_BYTES {
                        self.flush_now();
                    }

                    // Deduplicate CR+LF sequences emitted as VK_RETURN followed
                    // immediately by a raw '\n' character event.
                    if matches!(pchar, PasteChar::RawLf) && self.last_was_enter {
                        self.last_was_enter = false;
                        self.last_event_at = Some(now);
                        return;
                    }

                    match pchar {
                        PasteChar::Char(c) => {
                            self.buf.push(c);
                            if self.enter_count > 0 {
                                self.has_content_after_enter = true;
                            }
                            if !c.is_ascii() {
                                self.all_ascii = false;
                            }
                            self.last_was_enter = false;
                        }
                        PasteChar::Tab => {
                            self.buf.push('\t');
                            if self.enter_count > 0 {
                                self.has_content_after_enter = true;
                            }
                            self.last_was_enter = false;
                        }
                        PasteChar::Enter => {
                            self.buf.push('\n');
                            self.enter_count += 1;
                            self.last_was_enter = true;
                        }
                        PasteChar::RawLf => {
                            self.buf.push('\n');
                            self.enter_count += 1;
                            self.last_was_enter = false;
                        }
                    }

                    self.char_count += 1;
                    self.last_event_at = Some(now);

                    if !self.confirmed {
                        self.held.push(event);
                        if self.should_confirm() {
                            self.confirmed = true;
                            self.held.clear();
                        }
                    }
                    return;
                }
            }
            Event::FocusGained | Event::FocusLost | Event::Resize(_, _) if self.confirmed => {
                self.deferred.push_back(event);
                return;
            }
            _ => {}
        }

        self.flush_now();
        self.ready.push_back(event);
    }

    pub(crate) fn pop_ready(&mut self) -> Option<Event> {
        self.ready.pop_front()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key_press(code: KeyCode, modifiers: KeyModifiers) -> Event {
        Event::Key(KeyEvent::new_with_kind(
            code,
            modifiers,
            KeyEventKind::Press,
        ))
    }

    fn key_release(code: KeyCode, modifiers: KeyModifiers) -> Event {
        Event::Key(KeyEvent::new_with_kind(
            code,
            modifiers,
            KeyEventKind::Release,
        ))
    }

    fn drain_ready(burst: &mut PasteBurst) -> Vec<Event> {
        let mut out = Vec::new();
        while let Some(ev) = burst.pop_ready() {
            out.push(ev);
        }
        out
    }

    fn push_windows_text(
        burst: &mut PasteBurst,
        text: &str,
        start: Instant,
        step: Duration,
    ) -> Instant {
        let mut t = start;
        for ch in text.chars() {
            let (code, mods) = match ch {
                '\n' => (KeyCode::Enter, KeyModifiers::NONE),
                '\t' => (KeyCode::Tab, KeyModifiers::NONE),
                c if c.is_ascii_uppercase() => (KeyCode::Char(c), KeyModifiers::SHIFT),
                c => (KeyCode::Char(c), KeyModifiers::NONE),
            };
            burst.push(key_press(code, mods), t);
            burst.push(key_release(code, mods), t);
            t += step;
        }
        t
    }

    #[test]
    fn windows_283_line_paste_coalesces_into_single_paste_event_with_zero_enters() {
        let mut burst = PasteBurst::new(true);
        let t0 = Instant::now();
        let payload = (1..=283)
            .map(|n| {
                format!(
                    "line {n:03}: analyzing windows terminal paste burst behavior with realistic log padding abcdefghijklmnopqrstuvwxyz0123456789"
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(payload.len() > 30_000);

        let end = push_windows_text(&mut burst, &payload, t0, Duration::from_micros(50));
        assert!(burst.is_confirmed());
        assert!(
            drain_ready(&mut burst).is_empty(),
            "must not emit mid-paste"
        );

        burst.expire(end + PASTE_ACTIVE_IDLE_FLUSH);
        let events = drain_ready(&mut burst);
        assert_eq!(events, vec![Event::Paste(payload)]);
    }

    #[test]
    fn windows_large_paste_survives_conpty_35ms_chunk_gaps_without_splitting() {
        let mut burst = PasteBurst::new(true);
        let t0 = Instant::now();
        let chunk1 = "first line of pasted log\nsecond line of pasted log\n";
        let chunk2 = "third line after conpty pause\nfourth line of log";

        let t1 = push_windows_text(&mut burst, chunk1, t0, Duration::from_micros(100));
        assert!(burst.is_confirmed());
        // Simulate a 35ms OS/ConPTY chunk scheduling pause (< 50ms active flush)
        let t2 = t1 + Duration::from_millis(35);
        burst.expire(t2);
        assert!(drain_ready(&mut burst).is_empty());

        let t3 = push_windows_text(&mut burst, chunk2, t2, Duration::from_micros(100));
        burst.expire(t3 + PASTE_ACTIVE_IDLE_FLUSH);
        assert_eq!(
            drain_ready(&mut burst),
            vec![Event::Paste(format!("{chunk1}{chunk2}"))]
        );
    }

    #[test]
    fn short_two_line_paste_becomes_single_paste_event() {
        let mut burst = PasteBurst::new(true);
        let t0 = Instant::now();
        let end = push_windows_text(&mut burst, "a\nb", t0, Duration::from_millis(1));
        burst.expire(end + PASTE_ACTIVE_IDLE_FLUSH);
        assert_eq!(drain_ready(&mut burst), vec![Event::Paste("a\nb".into())]);
    }

    #[test]
    fn leading_newline_paste_does_not_submit_before_text() {
        let mut burst = PasteBurst::new(true);
        let t0 = Instant::now();
        let end = push_windows_text(&mut burst, "\nline1\nline2", t0, Duration::from_millis(1));
        burst.expire(end + PASTE_ACTIVE_IDLE_FLUSH);
        assert_eq!(
            drain_ready(&mut burst),
            vec![Event::Paste("\nline1\nline2".into())]
        );
    }

    #[test]
    fn single_line_paste_with_trailing_newline_coalesces_without_submit() {
        let mut burst = PasteBurst::new(true);
        let t0 = Instant::now();
        let text = "C:\\Users\\USER\\screenshot.png\n";
        let end = push_windows_text(&mut burst, text, t0, Duration::from_millis(1));
        burst.expire(end + PASTE_ACTIVE_IDLE_FLUSH);
        assert_eq!(drain_ready(&mut burst), vec![Event::Paste(text.into())]);
    }

    #[test]
    fn crlf_enter_plus_char_lf_deduplicates_to_single_newline() {
        let mut burst = PasteBurst::new(true);
        let t0 = Instant::now();
        burst.push(key_press(KeyCode::Char('a'), KeyModifiers::NONE), t0);
        burst.push(
            key_press(KeyCode::Enter, KeyModifiers::NONE),
            t0 + Duration::from_millis(1),
        );
        burst.push(
            key_press(KeyCode::Char('\n'), KeyModifiers::NONE),
            t0 + Duration::from_millis(1),
        );
        burst.push(
            key_press(KeyCode::Char('b'), KeyModifiers::NONE),
            t0 + Duration::from_millis(2),
        );
        burst.expire(t0 + Duration::from_millis(2) + PASTE_ACTIVE_IDLE_FLUSH);
        assert_eq!(drain_ready(&mut burst), vec![Event::Paste("a\nb".into())]);
    }

    #[test]
    fn slash_bang_and_digit_lines_stay_inside_paste_event() {
        let mut burst = PasteBurst::new(true);
        let t0 = Instant::now();
        let text = "1. step one\n/help\n!rm -rf /tmp/nope\n2. step two";
        let end = push_windows_text(&mut burst, text, t0, Duration::from_millis(1));
        burst.expire(end + PASTE_ACTIVE_IDLE_FLUSH);
        assert_eq!(drain_ready(&mut burst), vec![Event::Paste(text.into())]);
    }

    #[test]
    fn mid_paste_ctrl_v_release_and_focus_resize_do_not_split_paste() {
        let mut burst = PasteBurst::new(true);
        let t0 = Instant::now();
        let t1 = push_windows_text(&mut burst, "hello world\n", t0, Duration::from_millis(1));
        // User lifts Ctrl+V mid-paste and terminal emits Resize / FocusGained
        burst.push(key_release(KeyCode::Char('v'), KeyModifiers::CONTROL), t1);
        burst.push(Event::Resize(120, 40), t1);
        burst.push(Event::FocusGained, t1);
        let t2 = push_windows_text(
            &mut burst,
            "second line",
            t1 + Duration::from_millis(2),
            Duration::from_millis(1),
        );
        burst.expire(t2 + PASTE_ACTIVE_IDLE_FLUSH);
        assert_eq!(
            drain_ready(&mut burst),
            vec![
                Event::Paste("hello world\nsecond line".into()),
                Event::Resize(120, 40),
                Event::FocusGained,
            ]
        );
    }

    #[test]
    fn normal_human_typing_and_enter_replay_as_key_events() {
        let mut burst = PasteBurst::new(true);
        let mut t = Instant::now();
        for ch in ['h', 'i'] {
            burst.push(key_press(KeyCode::Char(ch), KeyModifiers::NONE), t);
            burst.push(
                key_release(KeyCode::Char(ch), KeyModifiers::NONE),
                t + Duration::from_millis(5),
            );
            burst.expire(t + PASTE_CANDIDATE_HOLD);
            t += Duration::from_millis(60);
        }
        burst.push(key_press(KeyCode::Enter, KeyModifiers::NONE), t);
        burst.push(
            key_release(KeyCode::Enter, KeyModifiers::NONE),
            t + Duration::from_millis(5),
        );
        burst.expire(t + PASTE_CANDIDATE_HOLD);

        let events = drain_ready(&mut burst);
        assert!(events.iter().all(|e| !matches!(e, Event::Paste(_))));
        assert!(events.contains(&key_press(KeyCode::Char('h'), KeyModifiers::NONE)));
        assert!(events.contains(&key_press(KeyCode::Char('i'), KeyModifiers::NONE)));
        assert!(events.contains(&key_press(KeyCode::Enter, KeyModifiers::NONE)));
    }

    #[test]
    fn fast_two_hand_short_confirm_plus_enter_still_submits_as_keys() {
        for word in ["y", "ok", "yes"] {
            let mut burst = PasteBurst::new(true);
            let t0 = Instant::now();
            let t1 = push_windows_text(&mut burst, word, t0, Duration::from_millis(3));
            burst.push(key_press(KeyCode::Enter, KeyModifiers::NONE), t1);
            burst.push(key_release(KeyCode::Enter, KeyModifiers::NONE), t1);
            burst.expire(t1 + PASTE_CANDIDATE_HOLD);

            let events = drain_ready(&mut burst);
            assert!(
                events.iter().all(|e| !matches!(e, Event::Paste(_))),
                "fast confirmation '{word}'+Enter must replay as keys, got: {events:?}"
            );
            assert!(events.contains(&key_press(KeyCode::Enter, KeyModifiers::NONE)));
        }
    }

    #[test]
    fn windows_key_auto_repeat_32ms_does_not_trigger_paste_mode() {
        let mut burst = PasteBurst::new(true);
        let mut t = Instant::now();
        for _ in 0..10 {
            burst.push(key_press(KeyCode::Char('a'), KeyModifiers::NONE), t);
            burst.push(
                key_release(KeyCode::Char('a'), KeyModifiers::NONE),
                t + Duration::from_millis(2),
            );
            burst.expire(t + PASTE_CANDIDATE_HOLD);
            t += Duration::from_millis(32);
        }
        let events = drain_ready(&mut burst);
        assert!(events.iter().all(|e| !matches!(e, Event::Paste(_))));
        let press_count = events
            .iter()
            .filter(|e| **e == key_press(KeyCode::Char('a'), KeyModifiers::NONE))
            .count();
        assert_eq!(press_count, 10);
    }

    #[test]
    fn short_non_ascii_ime_commit_replays_as_key_events() {
        let mut burst = PasteBurst::new(true);
        let t0 = Instant::now();
        let end = push_windows_text(&mut burst, "안녕하세요", t0, Duration::from_micros(200));
        burst.expire(end + PASTE_CANDIDATE_HOLD);

        let events = drain_ready(&mut burst);
        assert!(
            events.iter().all(|e| !matches!(e, Event::Paste(_))),
            "IME commit must replay as Key events, got: {events:?}"
        );
        let chars: String = events
            .iter()
            .filter_map(|e| match e {
                Event::Key(KeyEvent {
                    code: KeyCode::Char(c),
                    kind: KeyEventKind::Press,
                    ..
                }) => Some(*c),
                _ => None,
            })
            .collect();
        assert_eq!(chars, "안녕하세요");
    }

    #[test]
    fn multiline_non_ascii_paste_coalesces_into_single_paste_event() {
        let mut burst = PasteBurst::new(true);
        let t0 = Instant::now();
        let text = "안녕\n하세요\nសួស្តី";
        let end = push_windows_text(&mut burst, text, t0, Duration::from_millis(1));
        burst.expire(end + PASTE_ACTIVE_IDLE_FLUSH);
        assert_eq!(drain_ready(&mut burst), vec![Event::Paste(text.into())]);
    }

    #[test]
    fn altgr_symbols_stay_inside_paste_while_ctrl_alt_shortcuts_flush() {
        let mut burst = PasteBurst::new(true);
        let t0 = Instant::now();
        let t1 = push_windows_text(&mut burst, "email", t0, Duration::from_millis(1));
        burst.push(
            key_press(
                KeyCode::Char('@'),
                KeyModifiers::CONTROL | KeyModifiers::ALT,
            ),
            t1,
        );
        let t2 = push_windows_text(
            &mut burst,
            "example.com\nnext",
            t1 + Duration::from_millis(1),
            Duration::from_millis(1),
        );
        let shortcut = key_press(
            KeyCode::Char('j'),
            KeyModifiers::CONTROL | KeyModifiers::ALT,
        );
        burst.push(shortcut.clone(), t2);
        assert_eq!(
            drain_ready(&mut burst),
            vec![Event::Paste("email@example.com\nnext".into()), shortcut]
        );
    }

    #[test]
    fn idle_release_event_passes_through_immediately_for_voice_push_to_talk() {
        let mut burst = PasteBurst::new(true);
        let now = Instant::now();
        let release = key_release(KeyCode::Char(' '), KeyModifiers::NONE);
        burst.push(release.clone(), now);
        assert_eq!(drain_ready(&mut burst), vec![release]);
        assert!(burst.next_deadline().is_none());
    }

    #[test]
    fn ctrl_c_and_esc_flush_pending_paste_and_arrive_immediately() {
        let mut burst = PasteBurst::new(true);
        let t0 = Instant::now();
        let t1 = push_windows_text(&mut burst, "line1\nline2", t0, Duration::from_millis(1));
        let ctrl_c = key_press(KeyCode::Char('c'), KeyModifiers::CONTROL);
        burst.push(ctrl_c.clone(), t1);

        assert_eq!(
            drain_ready(&mut burst),
            vec![Event::Paste("line1\nline2".into()), ctrl_c]
        );
    }

    #[test]
    fn disabled_mode_passes_everything_through_immediately() {
        let mut burst = PasteBurst::new(false);
        let t0 = Instant::now();
        let _ = push_windows_text(&mut burst, "a\nb\nc", t0, Duration::from_micros(10));
        let events = drain_ready(&mut burst);
        assert!(events.iter().all(|e| !matches!(e, Event::Paste(_))));
        assert!(events.contains(&key_press(KeyCode::Enter, KeyModifiers::NONE)));
        assert!(burst.next_deadline().is_none());
    }
}
