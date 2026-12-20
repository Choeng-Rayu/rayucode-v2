//! Keyboard focus/selection state machine for the overscroll footer activity
//! badge (`🐝 N active · N bg · ⚠1 fail · Alt+N`).
//!
//! Single shared implementation consumed by both the local TUI key path
//! (`app/input.rs`) and the remote daemon client key path
//! (`app/remote/key_handling/key_events.rs`), as well as renderer/mouse hooks.
//!
//! Pressing `Down` or `PageDown` first completes normal downward movement
//! (multiline composer lines, prompt history forward, and scrolling down while
//! scrolled up in chat). Once already at the bottom and a footer activity badge
//! is visible, the next `Down` / `PageDown` selects the footer badge. Pressing
//! `Enter` while selected opens the shared Project Activity Dashboard
//! (`ActivityTab::All`) showing background tasks, watchers, subagents, swarm
//! workers, peers, and autonomous runners.

use crossterm::event::{KeyCode, KeyModifiers};
use rayucode_tui_render::activity_dashboard::ActivityTab;
use rayucode_tui_render::agent_activity::has_activity_footer_badge;

use crate::protocol::{SubagentActivityItem, SwarmLiveStatus};

use super::App;

#[cfg(test)]
#[path = "footer_focus_tests.rs"]
mod tests;

impl App {
    /// Return `true` when the overscroll footer activity badge is visible and
    /// no modal, dialog, overlay, picker, suggestion popup, or side pane
    /// currently owns keyboard focus.
    pub(crate) fn can_focus_footer_activity_badge(&self) -> bool {
        use crate::tui::TuiState as _;

        if self.has_bottom_panel_dialog()
            || self.activity_dashboard.open
            || self.is_replay
            || self.remote_login.is_some()
            || self.pending_login.is_some()
            || self.prompt_history_search.is_some()
            || self.file_review_overlay.is_some()
            || self.commit_log_overlay.is_some()
            || self.changelog_scroll.is_some()
            || self.pop_messages.is_overlay_open()
            || self.help_scroll.is_some()
            || self.model_status_scroll.is_some()
            || self.session_picker_overlay.is_some()
            || self.login_picker_overlay.is_some()
            || self.copy_selection_mode
            || self.transcript_view.is_some()
            || self.theme_picker_selected().is_some()
            || self.panel_image_preview.is_some()
            || self.login_input_hint().is_some()
            || self.inline_interactive_state.is_some()
            || self.inline_view_state.is_some()
            || self.swarm_panel_focused()
            || self.swarm_panel_full_page()
            || self.diff_pane_focus
            || self.diagram_focus
            || (self.pending_provider_failover.is_some() && !self.is_processing)
            || !self.command_suggestions().is_empty()
        {
            return false;
        }

        let onboarding_takes_over = self.onboarding_welcome_active()
            && !matches!(
                self.onboarding_welcome_kind(),
                crate::tui::OnboardingWelcomeKind::Suggestions
            );
        if onboarding_takes_over {
            return false;
        }

        let summary = self.effective_project_activity_summary();
        has_activity_footer_badge(&summary, self.has_session_return_target())
    }

    /// Return `true` when the overscroll footer activity badge is actively
    /// keyboard-focused and eligible to render highlighted.
    pub(crate) fn is_footer_activity_focused(&self) -> bool {
        self.activity_dashboard.footer_focused && self.can_focus_footer_activity_badge()
    }

    /// Clear keyboard focus on the overscroll footer activity badge.
    pub(crate) fn clear_footer_activity_focus(&mut self) {
        self.activity_dashboard.footer_focused = false;
    }

    /// Drop stale footer focus whenever activity counts disappear or a blocking
    /// UI surface becomes active so a later badge never reappears pre-focused.
    pub(crate) fn sync_footer_activity_focus(&mut self) {
        if self.activity_dashboard.footer_focused && !self.can_focus_footer_activity_badge() {
            self.activity_dashboard.footer_focused = false;
        }
    }

    /// Handle a key while the overscroll footer activity badge is focused.
    ///
    /// - `Enter`: open the full Project Activity Dashboard (`ActivityTab::All`).
    /// - `Up` / `PageUp` / `Esc`: return focus cleanly to the composer without
    ///   scrolling chat, recalling history, clearing drafts, or cancelling turns.
    /// - `Down` / `PageDown`: remain focused on the footer badge (idempotent).
    /// - Any other key: clear focus and return `false` so normal typing and
    ///   global shortcuts (`Alt+N`, `Alt+B`, `Ctrl+C`, etc.) run unmodified.
    pub(crate) fn handle_footer_activity_focus_key(
        &mut self,
        code: KeyCode,
        modifiers: KeyModifiers,
    ) -> bool {
        if !self.activity_dashboard.footer_focused {
            return false;
        }
        if !self.can_focus_footer_activity_badge() {
            self.activity_dashboard.footer_focused = false;
            return false;
        }

        if modifiers.is_empty() {
            match code {
                KeyCode::Enter => {
                    self.activity_dashboard.footer_focused = false;
                    self.open_activity_dashboard(ActivityTab::All);
                    return true;
                }
                KeyCode::Up | KeyCode::PageUp | KeyCode::Esc => {
                    self.activity_dashboard.footer_focused = false;
                    return true;
                }
                KeyCode::Down | KeyCode::PageDown => {
                    return true;
                }
                _ => {}
            }
        }

        self.activity_dashboard.footer_focused = false;
        false
    }

    /// Return a fallback [`SubagentActivityItem`] derived from `self.subagent_status`
    /// when running locally or before a server `ProjectActivitySnapshot` arrives.
    pub(super) fn local_fallback_subagents(
        &self,
        parent_session_id: &str,
    ) -> Vec<SubagentActivityItem> {
        let Some(detail) = self
            .subagent_status
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return Vec::new();
        };
        vec![SubagentActivityItem {
            subagent_id: "local-subagent".to_string(),
            parent_session_id: parent_session_id.to_string(),
            kind: "subagent".to_string(),
            label: "subagent".to_string(),
            role: String::new(),
            status: "running".to_string(),
            live_status: Some(SwarmLiveStatus {
                phase: "running".to_string(),
                status_detail: Some(detail.to_string()),
                ..Default::default()
            }),
            started_at_ms: 0,
        }]
    }

    /// Return `true` when local `subagent_status` indicates active subagent work.
    pub(super) fn has_local_subagent_activity(&self) -> bool {
        self.subagent_status
            .as_deref()
            .map(str::trim)
            .is_some_and(|s| !s.is_empty())
    }

    /// Scroll chat down by `amount`; if already pinned at the bottom on an
    /// unmodified `Down` or `PageDown` press and the footer activity badge is
    /// visible, move keyboard focus onto the footer activity badge instead.
    pub(crate) fn scroll_down_or_focus_footer_activity(
        &mut self,
        amount: usize,
        code: KeyCode,
        modifiers: KeyModifiers,
    ) {
        if !self.scroll_down(amount)
            && modifiers.is_empty()
            && matches!(code, KeyCode::Down | KeyCode::PageDown)
            && self.can_focus_footer_activity_badge()
        {
            self.activity_dashboard.footer_focused = true;
        }
    }
}
