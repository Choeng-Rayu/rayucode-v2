//! Contextual random tip row displayed beneath Rayu's active working status.
//!
//! Renders a single non-wrapping dim row (`  └ Tip: …`) while Rayu is actively
//! working so tips stay visible during turns instead of only appearing on idle
//! first-launch screens.

use super::{ProcessingStatus, TuiState, dim_color, truncate_line_with_ellipsis_to_width};
use ratatui::{prelude::*, widgets::Paragraph};
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

/// Minimum terminal columns needed to render a readable `  └ Tip: …` row.
pub(crate) const WORKING_TIP_MIN_WIDTH: u16 = 24;

/// Minimum terminal height required before reserving a row for the working tip.
pub(crate) const WORKING_TIP_MIN_HEIGHT: u16 = 10;

/// Rotate to the next tip on long-running turns every 30 seconds without
/// flickering between animation frames.
const WORKING_TIP_ROTATE_SECONDS: u64 = 30;

const WORKING_TIPS: &[&str] = &[
    "Click any highlighted file path in chat to open it in the side panel",
    "Cycle diff views (Inline, Pinned, File) · /diff",
    "Toggle full tool output and reasoning details · Ctrl+O",
    "Cycle permission modes (Plan, Auto-edit, Ask, Full Manage) · Shift+Tab",
    "Ask a quick side question without interrupting · /btw",
    "Move a long-running tool to the background · Alt+B",
    "Step back to an earlier turn in this session · /rewind",
    "Switch or pick up a previous conversation · /resume",
    "Jump between your prompts in chat · Ctrl+J / Ctrl+K",
    "Summarize older context to free up token space · /compact",
    "Start fresh when switching topics · /clear",
    "Preview and switch color themes · /theme",
    "Switch models or inspect provider status · /model",
    "Branch this conversation into a parallel session · /fork",
    "Browse recent git commits for this project · Alt+G",
    "Drag-select anywhere in chat, tasks, or status to copy",
    "Bookmark your scroll position and jump back · Ctrl+G",
    "Hit Enter while Rayu is working to queue or steer your next message",
    "Check connected provider usage limits · /usage",
    "View keyboard shortcuts and slash commands · /help",
];

fn process_tip_salt() -> u64 {
    static SALT: OnceLock<u64> = OnceLock::new();
    *SALT.get_or_init(|| {
        let mut hasher = DefaultHasher::new();
        std::process::id().hash(&mut hasher);
        if let Ok(duration) = SystemTime::now().duration_since(UNIX_EPOCH) {
            duration.as_nanos().hash(&mut hasher);
        }
        (&SALT as *const OnceLock<u64> as usize).hash(&mut hasher);
        hasher.finish()
    })
}

fn format_tip_for_platform(raw: &str) -> String {
    let alt = rayucode_tui_core::keybind::alt_label();
    if alt == "Alt" {
        raw.to_string()
    } else {
        raw.replace("Alt+", &format!("{alt}+"))
    }
}

/// True when Rayu is actively working and displaying a live status row that
/// should carry a tip directly underneath it.
pub(crate) fn is_working_status_active(app: &dyn TuiState) -> bool {
    if app.question_active() || app.is_replay() {
        return false;
    }
    if crate::build::read_build_progress().is_some() {
        return true;
    }
    if let Some(stats) = app.turn_footer() {
        return stats.outcome == crate::tui::TurnFooterOutcome::Running;
    }
    app.is_processing() && !matches!(app.status(), ProcessingStatus::Idle)
}

/// True when the viewport has enough room and Rayu is actively working.
pub(crate) fn should_show_working_tip(
    app: &dyn TuiState,
    width: u16,
    available_height: u16,
    suppressed: bool,
) -> bool {
    !suppressed
        && width >= WORKING_TIP_MIN_WIDTH
        && available_height >= WORKING_TIP_MIN_HEIGHT
        && is_working_status_active(app)
}

/// Deterministically select a tip for the current turn and rotation bucket,
/// randomized per process launch and per turn seed so consecutive turns vary
/// without flickering frame-to-frame.
pub(crate) fn select_working_tip_index(salt: u64, turn_seed: u64, elapsed_secs: u64) -> usize {
    let count = WORKING_TIPS.len();
    if count == 0 {
        return 0;
    }
    let mut hasher = DefaultHasher::new();
    salt.hash(&mut hasher);
    turn_seed.hash(&mut hasher);
    let base = (hasher.finish() as usize) % count;
    let bucket = (elapsed_secs / WORKING_TIP_ROTATE_SECONDS) as usize;
    (base + bucket) % count
}

/// Build the single-line `  └ Tip: …` row fitted to `width` display cells.
pub(crate) fn build_working_tip_line(app: &dyn TuiState, width: u16) -> Option<Line<'static>> {
    if width < WORKING_TIP_MIN_WIDTH || !is_working_status_active(app) {
        return None;
    }
    let turn_seed = app
        .turn_footer()
        .map(|stats| stats.verb as u64)
        .unwrap_or_else(|| app.display_user_message_count() as u64);
    let elapsed_secs = app
        .elapsed()
        .map(|duration| duration.as_secs())
        .or_else(|| {
            app.turn_footer()
                .and_then(|stats| stats.elapsed.map(|d| d.as_secs()))
        })
        .unwrap_or(0);
    let idx = select_working_tip_index(process_tip_salt(), turn_seed, elapsed_secs);
    let raw_tip = WORKING_TIPS.get(idx).copied()?;
    let tip = format_tip_for_platform(raw_tip);
    let dim = Style::default().fg(dim_color());
    let line = Line::from(vec![
        Span::styled("  └ ", dim),
        Span::styled("Tip: ", dim),
        Span::styled(tip, dim),
    ]);
    let fitted = truncate_line_with_ellipsis_to_width(&line, usize::from(width));
    let centered_fallback = app.centered_mode()
        && app.turn_footer().is_none()
        && crate::build::read_build_progress().is_none();
    Some(if centered_fallback {
        fitted.alignment(Alignment::Center)
    } else {
        fitted
    })
}

/// Render the working-status tip row into `area`.
pub(crate) fn draw_working_tip(frame: &mut Frame, app: &dyn TuiState, area: Rect) {
    if area.is_empty() {
        return;
    }
    let Some(line) = build_working_tip_line(app, area.width) else {
        return;
    };
    frame.render_widget(Paragraph::new(line), area);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tip_selection_is_stable_within_bucket_and_rotates_after_window() {
        let first = select_working_tip_index(1234, 7, 0);
        assert_eq!(first, select_working_tip_index(1234, 7, 15));
        assert_eq!(first, select_working_tip_index(1234, 7, 29));
        let rotated = select_working_tip_index(1234, 7, 30);
        assert_ne!(first, rotated);
    }

    #[test]
    fn tip_selection_varies_across_turns() {
        let unique: std::collections::HashSet<usize> = (0u64..12)
            .map(|turn| select_working_tip_index(9876, turn, 0))
            .collect();
        assert!(
            unique.len() >= 4,
            "expected varied tips across turns, got {unique:?}"
        );
    }
}
