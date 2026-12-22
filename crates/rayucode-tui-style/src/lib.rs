pub mod color;
pub mod harmony;
mod khmer_font;
pub mod palette;
pub mod theme;
pub mod theme_mode;
pub mod themes;

pub use color::{ColorCapability, clear_buf, color_capability, has_truecolor, indexed_to_rgb, rgb};
pub use harmony::{Criterion, HarmonyReport, Oklab, analyze as analyze_harmony, analyze_active};
pub use palette::{ALL_ROLES, Palette, Role, palette, role_color, set_palette};
pub use theme_mode::{
    ThemeMode, adapt_buffer, adapt_buffer_for_display, adapt_buffer_for_theme,
    adapt_color_for_theme, adapt_foreground_for_display, adapt_foreground_for_theme,
    ensure_contrast_on_bg, is_light_theme, set_theme_mode, theme_mode,
};
pub use themes::{
    ALL_THEME_PRESETS, RAYU_DARK_DALTONIZED_TOKENS, RAYU_DARK_TOKENS, RAYU_LIGHT_DALTONIZED_TOKENS,
    RAYU_LIGHT_TOKENS, RayuThemeTokens, ThemePreset, active_theme_cache_key, active_theme_tokens,
    set_theme_preset, theme_preset, tokens_for_preset,
};

/// The active palette and theme mode are process-global. One lock serializes
/// every test that reads or mutates them, wherever the test lives (palette and
/// theme-mode tests used to carry separate locks and could interleave).
#[cfg(test)]
pub(crate) static STYLE_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Restore the terminal, logging any failure instead of printing it.
///
/// `ratatui::restore()` reports failures with `eprintln!`. On a dead terminal
/// (closed window, dropped SSH) the restore fails with EIO and stderr is
/// equally dead, so that `eprintln!` itself panics inside
/// `std::io::stdio::print_to`. The panic hook can then record a live session as
/// crashed and clobber its snapshot.
///
/// Always prefer this over `ratatui::restore()` on cleanup and orphan-exit
/// paths. See issue #599 (and #129, the same class via another path).
static LINK_POINTER_ACTIVE: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Ask the terminal to show a hand pointer while the mouse is over a link
/// (`active = true`) or the default pointer again (`false`), via OSC 22.
/// Kitty, Ghostty, WezTerm, foot and xterm honour it; other terminals ignore
/// the sequence. Skipped on Windows consoles without VT support, where an
/// unknown escape could print as text. Only writes when the state changes.
pub fn set_link_pointer(active: bool) {
    use std::io::Write;
    use std::sync::atomic::Ordering;
    if LINK_POINTER_ACTIVE.swap(active, Ordering::Relaxed) == active {
        return;
    }
    #[cfg(windows)]
    if !ratatui::crossterm::ansi_support::supports_ansi() {
        return;
    }
    let sequence: &[u8] = if active {
        b"\x1b]22;pointer\x1b\\"
    } else {
        b"\x1b]22;\x1b\\"
    };
    let mut stdout = std::io::stdout();
    let _ = stdout.write_all(sequence);
    let _ = stdout.flush();
}

/// Put the terminal's default mouse pointer back if rayu changed it.
pub fn reset_link_pointer() {
    set_link_pointer(false);
}

pub fn restore_terminal_quietly() {
    reset_link_pointer();
    // Undo the `DisableLineWrap` from setup first: DECAWM is a terminal-wide
    // mode, not per-screen, so leaving it off would stop the user's shell from
    // wrapping long lines after rayu exits.
    let _ = ratatui::crossterm::execute!(
        std::io::stdout(),
        ratatui::crossterm::terminal::EnableLineWrap
    );
    if let Err(error) = ratatui::try_restore() {
        rayucode_logging::warn(&format!("failed to restore terminal: {error}"));
    }
}

thread_local! {
    /// Nesting depth of `catch_recoverable_panic` scopes on this thread.
    static RECOVERABLE_PANIC_DEPTH: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// Run `f` and catch a panic that the caller recovers from and keeps running.
///
/// The panic hook runs before unwinding starts, so it cannot tell a fatal
/// panic from one a `catch_unwind` is about to absorb. Without this scope the
/// hook restored the terminal for a draw panic the TUI then recovered from:
/// rayucode kept running on the primary screen in cooked mode with mouse
/// reporting still on, so the pane filled with escape garbage and ignored
/// keys. A tmux pane squeezed to one row was enough to trigger it.
pub fn catch_recoverable_panic<R>(f: impl FnOnce() -> R) -> std::thread::Result<R> {
    struct Scope;
    impl Drop for Scope {
        fn drop(&mut self) {
            RECOVERABLE_PANIC_DEPTH.with(|depth| depth.set(depth.get().saturating_sub(1)));
        }
    }
    RECOVERABLE_PANIC_DEPTH.with(|depth| depth.set(depth.get() + 1));
    let _scope = Scope;
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f))
}

/// Whether a panic raised on this thread right now will be recovered.
pub fn panic_will_be_recovered() -> bool {
    RECOVERABLE_PANIC_DEPTH.with(|depth| depth.get() > 0)
}

fn install_panic_hook_with(restore: fn()) {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if panic_will_be_recovered() {
            // The TUI is still live on the alternate screen. Restoring the
            // terminal or printing a backtrace here would corrupt it.
            rayucode_logging::error(&format!("recovered panic: {info}"));
            return;
        }
        restore();
        previous(info);
    }));
}

/// Install the terminal-restoring panic hook once per process.
///
/// Called by both [`init_terminal`] and the CLI exec-resume terminal path so
/// reloaded TUI processes also restore the terminal on fatal panics while
/// staying quiet for panics absorbed by [`catch_recoverable_panic`].
pub fn install_terminal_panic_hook() {
    static HOOK: std::sync::Once = std::sync::Once::new();
    HOOK.call_once(|| install_panic_hook_with(restore_terminal_quietly));
}

/// Enter raw mode and the alternate screen, like `ratatui::init`.
///
/// Always use this instead of `ratatui::init`, whose panic hook restores the
/// terminal on every panic, including recovered ones (see
/// [`catch_recoverable_panic`]). The hook is installed once per process, so
/// re-entering the TUI after an editor handoff does not stack hooks.
///
/// If setup fails after enabling raw mode or the alternate screen, only the
/// modes enabled by this call are rolled back before returning the error.
pub fn init_terminal() -> std::io::Result<ratatui::DefaultTerminal> {
    use ratatui::crossterm::{execute, terminal};

    install_terminal_panic_hook();

    init_terminal_with(
        terminal::is_raw_mode_enabled,
        |action| match action {
            SetupAction::EnableRawMode => terminal::enable_raw_mode(),
            SetupAction::DisableRawMode => terminal::disable_raw_mode(),
            // Auto-wrap is disabled while the TUI owns the screen. ratatui
            // measures glyph widths with unicode-width; when a terminal draws a
            // glyph wider than measured (text-presentation symbols such as `⚠`,
            // emoji with VS16, stacked Khmer clusters), the row overflows. With
            // auto-wrap on, the overflow spills onto the next row and lines look
            // mixed together; with it off, the overflow is clipped at the edge.
            SetupAction::EnterAlternateScreen => execute!(
                std::io::stdout(),
                terminal::EnterAlternateScreen,
                terminal::DisableLineWrap
            ),
            SetupAction::LeaveAlternateScreen => execute!(
                std::io::stdout(),
                terminal::EnableLineWrap,
                terminal::LeaveAlternateScreen
            ),
        },
        || {
            let backend = ratatui::backend::CrosstermBackend::new(std::io::stdout());
            let mut terminal = ratatui::Terminal::new(backend)?;
            prepare_khmer(&mut terminal);
            Ok(terminal)
        },
    )
}

/// Set `terminal` up for how the user's terminal and font draw Khmer.
pub fn prepare_khmer<B: ratatui::backend::Backend>(terminal: &mut ratatui::Terminal<B>) {
    let slides = terminal_slides_joined_text();
    terminal.set_slides_joined_text(slides);
    ratatui::buffer::set_letters_fill_columns(slides && khmer_font::fills_columns());
}

/// Whether the terminal draws joined letters (Khmer) in fewer columns than it
/// counts, so the rest of the row slides left. Measured in Apple Terminal. Inside
/// `screen` the variable is inherited but another program lays out the rows.
pub fn terminal_slides_joined_text() -> bool {
    std::env::var("TERM_PROGRAM").is_ok_and(|name| name == "Apple_Terminal")
        && std::env::var_os("STY").is_none()
        && std::env::var_os("TMUX").is_none()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SetupAction {
    EnableRawMode,
    DisableRawMode,
    EnterAlternateScreen,
    LeaveAlternateScreen,
}

fn init_terminal_with<T>(
    is_raw_mode_enabled: impl FnOnce() -> std::io::Result<bool>,
    mut run: impl FnMut(SetupAction) -> std::io::Result<()>,
    create_terminal: impl FnOnce() -> std::io::Result<T>,
) -> std::io::Result<T> {
    let raw_mode_was_enabled = is_raw_mode_enabled()?;
    run(SetupAction::EnableRawMode)?;
    let raw_mode_owned = !raw_mode_was_enabled;

    if let Err(error) = run(SetupAction::EnterAlternateScreen) {
        restore_owned_terminal_setup(raw_mode_owned, false, &mut run);
        return Err(error);
    }

    match create_terminal() {
        Ok(terminal) => Ok(terminal),
        Err(error) => {
            restore_owned_terminal_setup(raw_mode_owned, true, &mut run);
            Err(error)
        }
    }
}

fn restore_owned_terminal_setup(
    raw_mode_owned: bool,
    alternate_screen_owned: bool,
    run: &mut impl FnMut(SetupAction) -> std::io::Result<()>,
) {
    // Match ratatui::try_restore's order: raw mode first, then alternate
    // screen. A failed restore must not skip the other owned mode.
    //
    // crossterm's disable_raw_mode restores the mode saved by its first
    // enable_raw_mode (on Windows it sets the cooked console bits). Calling it
    // when raw mode predated setup would revert a mode this call did not own.
    if raw_mode_owned && let Err(error) = run(SetupAction::DisableRawMode) {
        rayucode_logging::warn(&format!(
            "failed to restore raw mode during terminal setup rollback: {error}"
        ));
    }
    if alternate_screen_owned && let Err(error) = run(SetupAction::LeaveAlternateScreen) {
        rayucode_logging::warn(&format!(
            "failed to leave alternate screen during terminal setup rollback: {error}"
        ));
    }
}

#[cfg(test)]
mod panic_hook_tests {
    use super::*;

    thread_local! {
        static RESTORES: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    }

    fn count_restore() {
        RESTORES.with(|restores| restores.set(restores.get() + 1));
    }

    #[test]
    fn recovered_panics_do_not_restore_the_terminal() {
        // The hook runs on the panicking thread, so a thread-local counter
        // isolates this test from panics in tests running in parallel.
        install_panic_hook_with(count_restore);

        assert!(!panic_will_be_recovered());
        let recovered = catch_recoverable_panic(|| {
            assert!(panic_will_be_recovered());
            panic!("draw outside buffer");
        });
        assert!(recovered.is_err());
        assert!(!panic_will_be_recovered(), "scope must end on unwind");
        assert_eq!(RESTORES.with(std::cell::Cell::get), 0);

        assert_eq!(catch_recoverable_panic(|| 7).ok(), Some(7));
        assert!(!panic_will_be_recovered());

        let fatal = std::panic::catch_unwind(|| panic!("fatal"));
        assert!(fatal.is_err());
        assert_eq!(RESTORES.with(std::cell::Cell::get), 1);
    }
}

#[cfg(test)]
mod init_terminal_tests {
    use super::*;
    use std::cell::RefCell;
    use std::io;

    impl SetupAction {
        fn name(self) -> &'static str {
            match self {
                Self::EnableRawMode => "enable_raw_mode",
                Self::DisableRawMode => "disable_raw_mode",
                Self::EnterAlternateScreen => "enter_alternate_screen",
                Self::LeaveAlternateScreen => "leave_alternate_screen",
            }
        }
    }

    struct Fake {
        raw: bool,
        alternate: bool,
        calls: Vec<&'static str>,
        fail_actions: &'static [SetupAction],
    }

    impl Fake {
        fn query(&mut self) -> io::Result<bool> {
            self.calls.push("is_raw_mode_enabled");
            Ok(self.raw)
        }

        fn apply(&mut self, action: SetupAction) -> io::Result<()> {
            let name = action.name();
            self.calls.push(name);
            if self.fail_actions.contains(&action) {
                return Err(io::Error::other(format!("injected {name} failure")));
            }
            match action {
                SetupAction::EnableRawMode => self.raw = true,
                SetupAction::DisableRawMode => self.raw = false,
                SetupAction::EnterAlternateScreen => self.alternate = true,
                SetupAction::LeaveAlternateScreen => self.alternate = false,
            }
            Ok(())
        }
    }

    fn run(fake: &RefCell<Fake>, fail_terminal: bool) -> io::Result<()> {
        init_terminal_with(
            || fake.borrow_mut().query(),
            |action| fake.borrow_mut().apply(action),
            || {
                if fail_terminal {
                    Err(io::Error::other("injected terminal creation failure"))
                } else {
                    Ok(())
                }
            },
        )
    }

    struct Case {
        name: &'static str,
        initial_raw: bool,
        fail_actions: &'static [SetupAction],
        fail_terminal: bool,
        expected_calls: &'static [&'static str],
        expected_raw: bool,
        expected_alternate: bool,
        expected_error: Option<&'static str>,
    }

    #[test]
    fn setup_failures_roll_back_only_owned_terminal_changes() {
        use SetupAction::{
            DisableRawMode, EnableRawMode, EnterAlternateScreen, LeaveAlternateScreen,
        };

        let cases = [
            Case {
                name: "success keeps owned modes for normal exit",
                initial_raw: false,
                fail_actions: &[],
                fail_terminal: false,
                expected_calls: &[
                    "is_raw_mode_enabled",
                    "enable_raw_mode",
                    "enter_alternate_screen",
                ],
                expected_raw: true,
                expected_alternate: true,
                expected_error: None,
            },
            Case {
                name: "raw mode enable failure performs no rollback",
                initial_raw: false,
                fail_actions: &[EnableRawMode],
                fail_terminal: false,
                expected_calls: &["is_raw_mode_enabled", "enable_raw_mode"],
                expected_raw: false,
                expected_alternate: false,
                expected_error: Some("injected enable_raw_mode failure"),
            },
            Case {
                name: "alternate screen failure restores owned raw mode",
                initial_raw: false,
                fail_actions: &[EnterAlternateScreen],
                fail_terminal: false,
                expected_calls: &[
                    "is_raw_mode_enabled",
                    "enable_raw_mode",
                    "enter_alternate_screen",
                    "disable_raw_mode",
                ],
                expected_raw: false,
                expected_alternate: false,
                expected_error: Some("injected enter_alternate_screen failure"),
            },
            Case {
                name: "terminal creation failure restores every owned mode",
                initial_raw: false,
                fail_actions: &[],
                fail_terminal: true,
                expected_calls: &[
                    "is_raw_mode_enabled",
                    "enable_raw_mode",
                    "enter_alternate_screen",
                    "disable_raw_mode",
                    "leave_alternate_screen",
                ],
                expected_raw: false,
                expected_alternate: false,
                expected_error: Some("injected terminal creation failure"),
            },
            Case {
                name: "preexisting raw mode survives terminal creation failure",
                initial_raw: true,
                fail_actions: &[],
                fail_terminal: true,
                expected_calls: &[
                    "is_raw_mode_enabled",
                    "enable_raw_mode",
                    "enter_alternate_screen",
                    "leave_alternate_screen",
                ],
                expected_raw: true,
                expected_alternate: false,
                expected_error: Some("injected terminal creation failure"),
            },
            Case {
                name: "preexisting raw mode survives alternate screen failure",
                initial_raw: true,
                fail_actions: &[EnterAlternateScreen],
                fail_terminal: false,
                expected_calls: &[
                    "is_raw_mode_enabled",
                    "enable_raw_mode",
                    "enter_alternate_screen",
                ],
                expected_raw: true,
                expected_alternate: false,
                expected_error: Some("injected enter_alternate_screen failure"),
            },
            Case {
                name: "rollback keeps setup error and tries every owned restore",
                initial_raw: false,
                fail_actions: &[DisableRawMode, LeaveAlternateScreen],
                fail_terminal: true,
                expected_calls: &[
                    "is_raw_mode_enabled",
                    "enable_raw_mode",
                    "enter_alternate_screen",
                    "disable_raw_mode",
                    "leave_alternate_screen",
                ],
                expected_raw: true,
                expected_alternate: true,
                expected_error: Some("injected terminal creation failure"),
            },
        ];

        for case in cases {
            let fake = RefCell::new(Fake {
                raw: case.initial_raw,
                alternate: false,
                calls: Vec::new(),
                fail_actions: case.fail_actions,
            });

            let result = run(&fake, case.fail_terminal);
            match (result, case.expected_error) {
                (Ok(()), None) => {}
                (Err(error), Some(expected)) => {
                    assert_eq!(error.to_string(), expected, "{}", case.name);
                }
                (result, expected) => panic!(
                    "{}: unexpected result {result:?}, expected error {expected:?}",
                    case.name
                ),
            }

            let fake = fake.into_inner();
            assert_eq!(fake.calls.as_slice(), case.expected_calls, "{}", case.name);
            assert_eq!(fake.raw, case.expected_raw, "{}", case.name);
            assert_eq!(fake.alternate, case.expected_alternate, "{}", case.name);
        }
    }
}
