use std::sync::atomic::{AtomicBool, Ordering};

pub const QUIET_ENV: &str = "RAYU_QUIET";

static TUI_STDERR_SUPPRESSED: AtomicBool = AtomicBool::new(false);

pub fn set_quiet_enabled(enabled: bool) {
    if enabled {
        crate::env::set_var(QUIET_ENV, "1");
    } else {
        crate::env::remove_var(QUIET_ENV);
    }
}

pub fn quiet_enabled() -> bool {
    std::env::var(QUIET_ENV)
        .map(|value| value == "1" || value.eq_ignore_ascii_case("true"))
        .unwrap_or(false)
}

/// Suppress informational stderr writes while the interactive TUI owns the
/// terminal (alternate screen + raw mode), routing them to the log instead so
/// background server recovery or startup notices cannot scroll or corrupt the
/// live TUI frame.
pub fn set_tui_stderr_suppressed(suppressed: bool) {
    TUI_STDERR_SUPPRESSED.store(suppressed, Ordering::Release);
}

pub fn tui_stderr_suppressed() -> bool {
    TUI_STDERR_SUPPRESSED.load(Ordering::Acquire)
}

fn inheriting_live_tui_terminal() -> bool {
    std::env::var_os("RAYU_RESUMING").is_some()
        && std::env::var_os(super::terminal::INHERITED_MODES_ENV).is_some()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StderrInfoAction {
    Emit,
    LogOnly,
    Skip,
}

fn decide_stderr_info_action(
    quiet: bool,
    tui_active: bool,
    inheriting_live_tui: bool,
) -> StderrInfoAction {
    if quiet {
        StderrInfoAction::Skip
    } else if tui_active || inheriting_live_tui {
        StderrInfoAction::LogOnly
    } else {
        StderrInfoAction::Emit
    }
}

pub fn stderr_info(message: impl AsRef<str>) {
    match decide_stderr_info_action(
        quiet_enabled(),
        tui_stderr_suppressed(),
        inheriting_live_tui_terminal(),
    ) {
        StderrInfoAction::Emit => {
            eprintln!("{}", crate::output_style::terminal_text(message.as_ref()));
        }
        StderrInfoAction::LogOnly => {
            crate::logging::info(message.as_ref());
        }
        StderrInfoAction::Skip => {}
    }
}

pub fn terminal_title(title: impl AsRef<str>) -> String {
    crate::output_style::terminal_text(title.as_ref()).into_owned()
}

pub fn stderr_blank_line() {
    if decide_stderr_info_action(
        quiet_enabled(),
        tui_stderr_suppressed(),
        inheriting_live_tui_terminal(),
    ) == StderrInfoAction::Emit
    {
        eprintln!();
    }
}

/// Print each line centered to the terminal width (CLI update/restart banners).
pub fn print_centered(msg: &str) {
    let msg = crate::output_style::terminal_text(msg);
    let width = crossterm::terminal::size()
        .map(|(w, _)| w as usize)
        .unwrap_or(80);
    for line in msg.lines() {
        let visible_len = unicode_display_width(line);
        if visible_len >= width {
            println!("{}", line);
        } else {
            let pad = (width - visible_len) / 2;
            println!("{:>pad$}{}", "", line, pad = pad);
        }
    }
}

fn unicode_display_width(s: &str) -> usize {
    use unicode_width::UnicodeWidthChar;
    let mut w = 0;
    let mut in_escape = false;
    for c in s.chars() {
        if in_escape {
            if c == 'm' {
                in_escape = false;
            }
            continue;
        }
        if c == '\x1b' {
            in_escape = true;
            continue;
        }
        w += UnicodeWidthChar::width(c).unwrap_or(0);
    }
    w
}

#[cfg(test)]
mod tests {
    use super::{StderrInfoAction, decide_stderr_info_action};

    #[test]
    fn stderr_info_is_routed_to_logs_while_tui_owns_terminal() {
        assert_eq!(
            decide_stderr_info_action(false, false, false),
            StderrInfoAction::Emit
        );
        assert_eq!(
            decide_stderr_info_action(false, true, false),
            StderrInfoAction::LogOnly
        );
        assert_eq!(
            decide_stderr_info_action(false, false, true),
            StderrInfoAction::LogOnly
        );
        assert_eq!(
            decide_stderr_info_action(true, false, false),
            StderrInfoAction::Skip
        );
        assert_eq!(
            decide_stderr_info_action(true, true, true),
            StderrInfoAction::Skip
        );
    }
}
