//! Terminal light/dark theme detection.
//!
//! Resolves the initial theme before the TUI enters raw mode. Auto mode is
//! refreshed by `terminal_events` during the session using the existing reader:
//!
//! 1. `RAYU_THEME` environment override.
//! 2. `display.theme` config preset.
//! 3. Auto: query the terminal's background color (OSC 11 via
//!    `terminal-colorsaurus`) and classify by perceived lightness. Terminals
//!    known not to support OSC queries are rejected before the bounded query so
//!    they do not add hundreds of milliseconds to startup.
//! 4. Fallback: dark (rayu's native palette).
//!
//! The result is stored in `rayucode_tui_style::theme_mode` where the renderer
//! adapts colors for light backgrounds at frame time.

use rayucode_tui_style::{ThemeMode, ThemePreset};
use std::sync::{Mutex, OnceLock};

static DETECTED: OnceLock<ThemeMode> = OnceLock::new();

/// In-flight prewarm of the (blocking) terminal background query. See
/// [`prewarm_theme_mode`].
static PREWARM: Mutex<Option<std::thread::JoinHandle<ThemeMode>>> = Mutex::new(None);

/// Start resolving the theme mode on a background thread so the OSC 11 round
/// trip overlaps other startup work (notably spawning/awaiting the server)
/// instead of adding its full latency to the critical path.
///
/// Only safe before the terminal enters raw mode and while nothing else reads
/// stdin, because the query writes an escape sequence and consumes the reply.
/// Idempotent, and a no-op once the mode is already resolved.
pub fn prewarm_theme_mode() {
    if DETECTED.get().is_some() {
        return;
    }
    let Ok(mut slot) = PREWARM.lock() else {
        return;
    };
    if slot.is_some() {
        return;
    }
    if let Ok(handle) = std::thread::Builder::new()
        .name("rayu-theme-detect".to_string())
        .spawn(resolve_theme_mode)
    {
        *slot = Some(handle);
    }
}

/// Join a prewarm started by [`prewarm_theme_mode`], if any.
fn take_prewarmed_theme_mode() -> Option<ThemeMode> {
    let handle = PREWARM.lock().ok()?.take()?;
    handle.join().ok()
}

/// Resolve and install the global theme mode. Idempotent; the first call does
/// the (potentially blocking, sub-second) terminal query and later calls are
/// free. Must be called before entering raw mode / the alternate screen.
pub fn init_theme_mode() -> ThemeMode {
    if DETECTED.get().is_some() {
        rayucode_tui_style::set_theme_preset(configured_theme_preset());
        init_palette();
        return rayucode_tui_style::theme_mode();
    }
    let mode = match take_prewarmed_theme_mode() {
        Some(prewarmed) => *DETECTED.get_or_init(|| prewarmed),
        None => *DETECTED.get_or_init(resolve_theme_mode),
    };
    rayucode_tui_style::set_theme_mode(mode);
    rayucode_tui_style::set_theme_preset(configured_theme_preset());
    init_palette();
    rayucode_tui_style::theme_mode()
}

/// Resolve the theme while resuming an already-active TUI after an `exec` handoff.
///
/// The inherited terminal is already in raw mode and may already have a crossterm
/// event reader attached. Sending a fresh OSC 11 query in that state can leave the
/// terminal's color response in stdin, where it is decoded as ordinary composer
/// input. Prefer the theme captured by the previous process and otherwise resolve
/// configuration without querying the terminal.
pub fn init_theme_mode_for_resume(inherited_theme: Option<&str>) -> ThemeMode {
    if DETECTED.get().is_some() {
        rayucode_tui_style::set_theme_preset(configured_theme_preset());
        init_palette();
        return rayucode_tui_style::theme_mode();
    }
    let inherited_theme = inherited_theme.and_then(|value| match value {
        "dark" => Some(ThemeMode::Dark),
        "light" => Some(ThemeMode::Light),
        _ => None,
    });
    // A prewarm may already have queried the terminal; prefer its answer over a
    // second query, but never start one on an inherited raw-mode terminal.
    let prewarmed = take_prewarmed_theme_mode();
    let mode = *DETECTED.get_or_init(|| {
        inherited_theme
            .or(prewarmed)
            .unwrap_or_else(resolve_theme_mode_without_terminal_query)
    });
    rayucode_tui_style::set_theme_mode(mode);
    rayucode_tui_style::set_theme_preset(configured_theme_preset());
    init_palette();
    rayucode_tui_style::theme_mode()
}

/// Install the user's configured color palette from `[display.colors]`.
///
/// Invalid entries are logged and skipped rather than failing the palette, so
/// one typo can never leave the TUI unstyled. Safe to call repeatedly; the TUI
/// calls it again after `/colors` edits so changes apply without a restart.
pub fn init_palette() {
    let configured = &crate::config::config().display.colors;
    let (palette, errors) = rayucode_tui_style::Palette::from_pairs(
        configured
            .iter()
            .map(|(key, value)| (key.as_str(), value.as_str())),
    );
    for error in errors {
        crate::logging::warn(&format!("display.colors: {error}"));
    }
    rayucode_tui_style::set_palette(palette);
}

pub fn current_theme_label() -> &'static str {
    match rayucode_tui_style::theme_mode() {
        ThemeMode::Dark => "dark",
        ThemeMode::Light => "light",
    }
}

fn resolve_theme_mode() -> ThemeMode {
    resolve_configured_theme(true)
}

fn resolve_theme_mode_without_terminal_query() -> ThemeMode {
    resolve_configured_theme(false)
}

fn configured_theme() -> String {
    std::env::var("RAYU_THEME")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| crate::config::config().display.theme.clone())
}

fn configured_theme_preset() -> ThemePreset {
    let value = configured_theme();
    parse_theme_preset(&value)
}

fn parse_theme_preset(value: &str) -> ThemePreset {
    if value.trim().is_empty() {
        return ThemePreset::Auto;
    }
    ThemePreset::from_name(value).unwrap_or_else(|| {
        crate::logging::info(&format!("Unknown theme '{value}'; using auto detection"));
        ThemePreset::Auto
    })
}

pub(super) fn auto_theme_enabled() -> bool {
    rayucode_tui_style::theme_preset() == ThemePreset::Auto
}

pub(super) fn runtime_queries_enabled() -> bool {
    use std::io::IsTerminal;
    // On Windows, crossterm reads Win32 INPUT_RECORDs and drops synthetic
    // ESC (0x1b) bytes from ConPTY VT replies instead of emitting Alt+]/Esc,
    // so runtime OSC 11 replies bypass `ColorReports` and leak into the draft.
    // Startup theme detection before raw mode uses terminal-colorsaurus's own
    // Win32 reader and remains unaffected.
    !cfg!(windows)
        && auto_theme_enabled()
        && std::io::stdin().is_terminal()
        && std::io::stdout().is_terminal()
        && terminal_background_query_supported(
            // These optional hints must be valid UTF-8 to match known terminal names.
            std::env::var_os("TERM")
                .as_deref()
                .and_then(std::ffi::OsStr::to_str),
            std::env::var_os("TERM_PROGRAM")
                .as_deref()
                .and_then(std::ffi::OsStr::to_str),
            std::env::var_os("LC_TERMINAL")
                .as_deref()
                .and_then(std::ffi::OsStr::to_str),
            detected_windows_terminal(),
        )
}

fn resolve_configured_theme(query_terminal: bool) -> ThemeMode {
    let preset = configured_theme_preset();
    if preset != ThemePreset::Auto {
        return if preset.is_light() {
            ThemeMode::Light
        } else {
            ThemeMode::Dark
        };
    }

    if query_terminal {
        detect_terminal_theme().unwrap_or(ThemeMode::Dark)
    } else {
        crate::logging::info(
            "Skipping terminal background query during reload handoff; preserving a safe theme",
        );
        ThemeMode::Dark
    }
}

/// Query the terminal background color and classify it as dark or light.
/// Returns None when the terminal does not support querying or the query
/// fails, in which case the caller falls back to dark.
fn detect_terminal_theme() -> Option<ThemeMode> {
    use std::io::IsTerminal;
    if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
        return None;
    }
    if !terminal_background_query_supported(
        std::env::var("TERM").ok().as_deref(),
        std::env::var("TERM_PROGRAM").ok().as_deref(),
        std::env::var("LC_TERMINAL").ok().as_deref(),
        detected_windows_terminal(),
    ) {
        crate::logging::info(
            "Skipping terminal background query for a terminal without OSC query support",
        );
        return None;
    }
    // A terminal that advertises OSC support but never answers costs the full
    // timeout on every single launch. Remember that verdict per terminal
    // identity so only the first launch pays it.
    if silent_terminal_is_cached_at(
        silent_terminal_cache_path().as_deref(),
        &terminal_identity(),
    ) {
        crate::logging::info(
            "Skipping terminal background query for a terminal cached as non-answering",
        );
        return None;
    }
    let mut options = terminal_colorsaurus::QueryOptions::default();
    // Keep startup snappy; supporting terminals answer in a few ms, and
    // colorsaurus detects non-supporting terminals before the timeout anyway.
    // This bound lands on the launch critical path whenever a terminal claims
    // OSC support but never replies (multiplexers, remote shells), so keep it
    // far below the perceptible-stall threshold.
    options.timeout = std::time::Duration::from_millis(120);
    // Ask for only OSC 11. `theme_mode` queries both OSC 10 (foreground) and
    // OSC 11 (background); on some terminals the two replies can be split far
    // enough apart that the query consumes one and crossterm later decodes the
    // other as ordinary keys. That produces composer garbage such as
    // `10;rgb:cdcd/d6d6/f4f4\\11;rgb:0000/0000/0000\\` at startup. Background
    // lightness is all our renderer needs, and a single request has no second
    // reply that can escape into the event reader.
    match terminal_colorsaurus::background_color(options) {
        Ok(background) if background.perceived_lightness() > 0.5 => {
            crate::logging::info("Detected light terminal background; adapting theme");
            Some(ThemeMode::Light)
        }
        Ok(_) => Some(ThemeMode::Dark),
        Err(e) => {
            if matches!(e, terminal_colorsaurus::Error::Timeout(_)) {
                cache_silent_terminal_at(
                    silent_terminal_cache_path().as_deref(),
                    &terminal_identity(),
                );
            }
            crate::logging::info(&format!(
                "Terminal background detection unavailable ({e}); defaulting to dark theme"
            ));
            None
        }
    }
}

/// Identity of the terminal we are talking to, for caching purposes. Keep it
/// coarse: the emulator identity, not the individual window or session.
fn terminal_identity() -> String {
    let value = |name: &str| std::env::var(name).unwrap_or_default();
    terminal_identity_for(
        host_identity_hint(),
        &value("TERM"),
        &value("TERM_PROGRAM"),
        &value("LC_TERMINAL"),
    )
}

#[cfg(windows)]
fn host_identity_hint() -> Option<&'static str> {
    Some(crate::perf::profile().terminal.as_str())
}

#[cfg(not(windows))]
fn host_identity_hint() -> Option<&'static str> {
    None
}

#[cfg(windows)]
fn detected_windows_terminal() -> bool {
    crate::perf::profile().is_windows_terminal()
}

#[cfg(not(windows))]
fn detected_windows_terminal() -> bool {
    false
}

fn terminal_identity_for(
    host: Option<&str>,
    term: &str,
    term_program: &str,
    lc_terminal: &str,
) -> String {
    match host {
        Some(host) => format!("{host}|{term}|{term_program}|{lc_terminal}"),
        None => format!("{term}|{term_program}|{lc_terminal}"),
    }
}

fn silent_terminal_cache_path() -> Option<std::path::PathBuf> {
    Some(
        crate::storage::rayu_dir()
            .ok()?
            .join("cache")
            .join("osc11-silent-terminals"),
    )
}

/// Longest cache we keep, so an upgraded or reconfigured terminal that gains
/// OSC support is re-probed instead of being written off forever.
const SILENT_TERMINAL_CACHE_TTL: std::time::Duration =
    std::time::Duration::from_secs(60 * 60 * 24 * 7);

/// Cap on remembered terminal identities. This is a cache, not a record.
const SILENT_TERMINAL_CACHE_MAX: usize = 32;

fn silent_terminal_is_cached_at(path: Option<&std::path::Path>, identity: &str) -> bool {
    let Some(path) = path else {
        return false;
    };
    let Ok(modified) = std::fs::metadata(path).and_then(|meta| meta.modified()) else {
        return false;
    };
    if modified
        .elapsed()
        .is_ok_and(|age| age > SILENT_TERMINAL_CACHE_TTL)
    {
        return false;
    }
    let Ok(contents) = std::fs::read_to_string(path) else {
        return false;
    };
    contents.lines().any(|line| line == identity)
}

fn cache_silent_terminal_at(path: Option<&std::path::Path>, identity: &str) {
    let Some(path) = path else {
        return;
    };
    if let Some(parent) = path.parent()
        && let Err(error) = std::fs::create_dir_all(parent)
    {
        crate::logging::debug(&format!(
            "Failed to create terminal cache directory: {error}"
        ));
        return;
    }
    let existing = match std::fs::read_to_string(path) {
        Ok(existing) => existing,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(error) => {
            crate::logging::debug(&format!("Failed to read terminal cache: {error}"));
            return;
        }
    };
    if existing.lines().any(|line| line == identity) {
        return;
    }
    let mut kept: Vec<&str> = existing
        .lines()
        .filter(|line| !line.trim().is_empty())
        .rev()
        .take(SILENT_TERMINAL_CACHE_MAX - 1)
        .collect();
    kept.reverse();
    let mut out = kept.join("\n");
    if !out.is_empty() {
        out.push('\n');
    }
    out.push_str(identity);
    out.push('\n');
    if let Err(error) = std::fs::write(path, out) {
        crate::logging::debug(&format!("Failed to save terminal cache: {error}"));
    }
}

/// Reject terminal classes that cannot answer OSC 11 before entering the
/// colorsaurus timeout path. A concrete terminal-program hint wins because
/// launchers and multiplexers occasionally leave a conservative `TERM` value
/// in place even though the outer emulator supports OSC queries.
fn terminal_background_query_supported(
    term: Option<&str>,
    term_program: Option<&str>,
    lc_terminal: Option<&str>,
    windows_terminal: bool,
) -> bool {
    if term_program.is_some_and(|value| !value.trim().is_empty())
        || lc_terminal.is_some_and(|value| !value.trim().is_empty())
    {
        return true;
    }

    let term = term.unwrap_or("").trim().to_ascii_lowercase();
    if windows_terminal && term.is_empty() {
        return true;
    }
    !matches!(term.as_str(), "" | "dumb" | "linux" | "cons25" | "emacs")
}

#[cfg(test)]
mod tests {
    use super::{
        SILENT_TERMINAL_CACHE_MAX, cache_silent_terminal_at, silent_terminal_is_cached_at,
        terminal_background_query_supported, terminal_identity_for,
    };

    #[test]
    fn advanced_theme_presets_resolve_from_startup_settings() {
        use rayucode_tui_style::{ALL_THEME_PRESETS, ThemePreset};

        for preset in ALL_THEME_PRESETS {
            assert_eq!(super::parse_theme_preset(preset.id()), *preset);
        }
        assert_eq!(
            super::parse_theme_preset(" LIGHT_ANSI "),
            ThemePreset::LightAnsi
        );
        assert_eq!(super::parse_theme_preset(""), ThemePreset::Auto);
        assert_eq!(super::parse_theme_preset("unknown"), ThemePreset::Auto);
    }

    #[test]
    fn skips_terminals_without_osc_query_support() {
        for term in [None, Some(""), Some("dumb"), Some("linux"), Some("cons25")] {
            assert!(!terminal_background_query_supported(
                term, None, None, false
            ));
        }
    }

    #[test]
    fn queries_terminal_emulators_and_honors_program_hints() {
        assert!(terminal_background_query_supported(
            Some("xterm-256color"),
            None,
            None,
            false
        ));
        assert!(terminal_background_query_supported(
            Some("linux"),
            Some("kitty"),
            None,
            false
        ));
        assert!(terminal_background_query_supported(
            Some("linux"),
            None,
            Some("iTerm2"),
            false
        ));
    }

    #[test]
    fn windows_terminal_is_queried_without_unix_term_hints() {
        assert!(terminal_background_query_supported(None, None, None, true));
        assert!(!terminal_background_query_supported(
            None, None, None, false
        ));
        for term in ["dumb", "linux", "cons25", "emacs"] {
            assert!(!terminal_background_query_supported(
                Some(term),
                None,
                None,
                true
            ));
        }
    }

    #[test]
    fn cache_identity_includes_detected_host() {
        let wt = terminal_identity_for(Some("windows-terminal"), "", "", "");
        let console = terminal_identity_for(Some("windows-console"), "", "", "");
        assert_ne!(wt, console);
        assert_eq!(wt, "windows-terminal|||");
        assert_eq!(console, "windows-console|||");
        assert_eq!(
            terminal_identity_for(None, "xterm", "kitty", ""),
            "xterm|kitty|"
        );
    }

    #[cfg(windows)]
    #[test]
    fn runtime_queries_stay_disabled_on_windows() {
        assert!(!super::runtime_queries_enabled());
    }

    #[test]
    fn caches_a_non_answering_terminal_so_only_the_first_launch_pays_the_timeout() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cache").join("osc11-silent-terminals");

        assert!(!silent_terminal_is_cached_at(Some(&path), "xterm|kitty|"));
        cache_silent_terminal_at(Some(&path), "xterm|kitty|");
        assert!(silent_terminal_is_cached_at(Some(&path), "xterm|kitty|"));
        // A different terminal must still be probed.
        assert!(!silent_terminal_is_cached_at(Some(&path), "xterm|wezterm|"));
    }

    #[test]
    fn silent_terminal_cache_is_bounded_and_keeps_the_newest_entries() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("osc11-silent-terminals");
        for i in 0..(SILENT_TERMINAL_CACHE_MAX * 2) {
            cache_silent_terminal_at(Some(&path), &format!("term-{i}||"));
        }
        let contents = std::fs::read_to_string(&path).unwrap();
        let lines: Vec<&str> = contents.lines().filter(|l| !l.is_empty()).collect();
        assert!(lines.len() <= SILENT_TERMINAL_CACHE_MAX, "{}", lines.len());
        let newest = format!("term-{}||", SILENT_TERMINAL_CACHE_MAX * 2 - 1);
        assert!(silent_terminal_is_cached_at(Some(&path), &newest));
    }

    #[test]
    fn missing_cache_path_never_skips_the_query() {
        assert!(!silent_terminal_is_cached_at(None, "xterm||"));
        // Must not panic when there is nowhere to write.
        cache_silent_terminal_at(None, "xterm||");
    }
}
