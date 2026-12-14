//! Thin in-TUI adapter for the shared `crate::rayu_auth_ui` engine plus shared
//! auth-panel dispatch helpers reused across local, remote, and fallback flows.

use crate::bus::{Bus, BusEvent, LoginCompleted};
use crate::rayu::RayuAuthSnapshot;
use crate::rayu_auth_ui::{
    RayuAuthConfig, RayuAuthInitialView, RayuAuthOutcome, RayuAuthRunner, RayuAuthState,
    RayuAuthView, render as auth_render,
};
use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::Frame;
use ratatui::layout::Rect;

use super::PendingLogin;
use super::{App, DisplayMessage};

#[cfg(test)]
#[path = "rayu_auth_panel_tests.rs"]
mod tests;

#[derive(Debug)]
pub(super) struct RayuAuthPanel {
    pub(super) state: RayuAuthState,
    runner: RayuAuthRunner,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RemoteRayuPanelEvent {
    NotActive,
    PassThrough,
    Consumed { needs_redraw: bool },
    ScrollHistory(i32),
}

impl RayuAuthPanel {
    pub(super) fn open(initial_view: RayuAuthInitialView) -> (Self, Vec<RayuAuthOutcome>) {
        let (mut state, initial_effects) = RayuAuthState::new(RayuAuthConfig {
            dismissible: true,
            reason: None,
            notice: None,
            initial_view,
            snapshot: RayuAuthSnapshot::load(),
        });
        let mut runner = RayuAuthRunner::new();
        let outcomes = runner.apply_effects(&mut state, initial_effects);
        (Self { state, runner }, outcomes)
    }

    pub(super) fn handle_key(&mut self, key: KeyEvent) -> Vec<RayuAuthOutcome> {
        let effects = self.state.handle_key(key);
        self.runner.apply_effects(&mut self.state, effects)
    }

    pub(super) fn handle_paste(&mut self, text: &str) -> Vec<RayuAuthOutcome> {
        let effects = self.state.handle_paste(text);
        self.runner.apply_effects(&mut self.state, effects)
    }

    pub(super) fn poll(&mut self) -> (bool, Vec<RayuAuthOutcome>) {
        let animating = matches!(
            &self.state.view,
            RayuAuthView::OAuthLogin { error: None, .. }
                | RayuAuthView::ApiKeyInput { checking: true, .. }
        );
        if animating {
            self.state.tick();
        }
        let outcomes = self.runner.poll(&mut self.state);
        (animating || !outcomes.is_empty(), outcomes)
    }

    pub(super) fn height(&self, width: u16, budget: u16) -> u16 {
        auth_render::panel_height(&self.state, width, budget)
    }

    pub(super) fn draw(&self, frame: &mut Frame<'_>, area: Rect) {
        auth_render::draw_docked_panel(frame, area, &self.state);
    }
}

pub(super) fn pending_login_input_hint(pending: &PendingLogin) -> &'static str {
    match pending {
        PendingLogin::Exchanging { .. } => {
            "Login only: exchanging credentials · not sent to AI · please wait"
        }
        PendingLogin::RayuApiKeyValidating => {
            "Login only: validating API key · not sent to AI · please wait"
        }
        PendingLogin::OpenAiAccount { .. }
        | PendingLogin::Gemini { .. }
        | PendingLogin::Antigravity { .. }
        | PendingLogin::RayuCallback => {
            "Login only: paste callback URL · not sent to AI · Esc or /cancel"
        }
        PendingLogin::ApiKeyProfile { .. }
        | PendingLogin::CursorApiKey
        | PendingLogin::AzureApiKey { .. } => {
            "Login only: API key input (masked) · not sent to AI · Esc or /cancel"
        }
        _ => "Login only: authentication input · not sent to AI · Esc or /cancel",
    }
}

pub(super) fn pending_login_masks_composer(pending: Option<&PendingLogin>) -> bool {
    matches!(
        pending,
        Some(
            PendingLogin::ApiKeyProfile { .. }
                | PendingLogin::CursorApiKey
                | PendingLogin::AzureApiKey { .. }
        )
    )
}

pub(super) fn rayu_only_command_help(name: &str, fallback: &'static str) -> &'static str {
    match name {
        "/auth" => "Show Rayu authentication status",
        "/login" => "Sign in to Rayu (browser account or API key)",
        "/logout" => "Sign out of Rayu or remove saved API key",
        "/account" => "Manage Rayu account, API key, and diagnostics",
        _ => fallback,
    }
}

impl App {
    /// True when any docked bottom panel owns the composer slot.
    pub(super) fn has_bottom_panel_dialog(&self) -> bool {
        self.permission_dialog.is_some()
            || self.question_dialog.is_some()
            || self.model_access_dialog.is_some()
            || self.rayu_auth_panel.is_some()
    }

    pub(super) fn open_account_surface(&mut self, provider_filter: Option<&str>) {
        if !crate::rayu::other_providers_enabled() {
            self.open_rayu_auth_panel(RayuAuthInitialView::AccountHub);
        } else if self.should_open_inline_account_picker(provider_filter) {
            self.open_account_picker(provider_filter);
        } else {
            self.open_account_center(provider_filter);
        }
    }

    pub(super) fn handle_bottom_dialog_local_key(
        &mut self,
        code: KeyCode,
        modifiers: KeyModifiers,
    ) -> bool {
        if modifiers.contains(KeyModifiers::CONTROL) && code == KeyCode::Char('c') {
            return false;
        }
        if let Some(dialog) = &mut self.model_access_dialog {
            if let Some(action) = dialog.handle_key(KeyEvent::new(code, modifiers)) {
                self.apply_model_access_dialog_action_local(action);
            }
            return true;
        }
        self.handle_rayu_auth_panel_local_key(code, modifiers)
    }

    fn remaining_rayu_api_key_logout_note() -> Option<&'static str> {
        if crate::rayu::has_env_api_key() {
            Some(
                "\n\nNote: RAYU_API_KEY is still set in your shell environment; unset it to stop using it.",
            )
        } else if crate::rayu::has_api_key() {
            Some(
                "\n\nNote: RAYU_API_KEY is still present in read-only ~/.rayu/providers.json; remove it there to stop using it.",
            )
        } else {
            None
        }
    }

    pub(super) fn start_rayu_account_logout(&mut self) {
        self.clear_pending_rayu_login();
        self.set_status_notice("Rayu account: logging out");
        let configured = crate::rayu::has_credentials()
            || crate::rayu::read_session().is_some()
            || crate::rayu::has_saved_api_key();
        match crate::rayu::logout() {
            Ok(()) => {
                crate::auth::AuthStatus::invalidate_cache();
                crate::tui::ui::header::invalidate_account_header_cache();
                self.invalidate_model_picker_cache();
                Bus::global().publish(BusEvent::AuthInvalidated {
                    provider: Some("rayu".to_string()),
                });
                let mut body = if configured {
                    "Rayu Account Logout\n\nThe local session, saved API key, and Rayu caches were securely cleared.".to_string()
                } else {
                    "Rayu Account Logout\n\nNo local credential was present. Local account cache is clear.".to_string()
                };
                if let Some(note) = Self::remaining_rayu_api_key_logout_note() {
                    body.push_str(note);
                }
                self.push_display_message(DisplayMessage::system(body));
                self.set_status_notice("Rayu account logout complete");
            }
            Err(error) => {
                self.push_display_message(DisplayMessage::error(format!(
                    "Rayu Account Logout\n\nFailed to securely clear local credentials: {error}"
                )));
                self.set_status_notice("Rayu logout failed");
            }
        }
    }

    pub(super) fn start_rayu_api_key_logout(&mut self) {
        self.clear_pending_rayu_login();
        self.set_status_notice("Rayu API key: clearing");
        let had_saved_key = crate::rayu::has_saved_api_key();
        let has_session = crate::rayu::has_usable_session();
        match crate::rayu::logout_api_key() {
            Ok(()) => {
                crate::auth::AuthStatus::invalidate_cache();
                crate::tui::ui::header::invalidate_account_header_cache();
                self.invalidate_model_picker_cache();
                Bus::global().publish(BusEvent::AuthInvalidated {
                    provider: Some("rayu".to_string()),
                });
                let mut body = if had_saved_key {
                    "Rayu API Key Logout\n\nCleared the saved RAYU_API_KEY and cached Rayu API-key state.".to_string()
                } else {
                    "Rayu API Key Logout\n\nNo saved RAYU_API_KEY was found in rayu.env."
                        .to_string()
                };
                if has_session {
                    body.push_str(
                        "\n\nYour Rayu account session is still active. Run /logout rayu to sign out of it too.",
                    );
                }
                if let Some(note) = Self::remaining_rayu_api_key_logout_note() {
                    body.push_str(note);
                }
                self.push_display_message(DisplayMessage::system(body));
                self.set_status_notice("Rayu API key cleared");
            }
            Err(error) => {
                self.push_display_message(DisplayMessage::error(format!(
                    "Rayu API Key Logout\n\nFailed to clear saved RAYU_API_KEY: {error}"
                )));
                self.set_status_notice("Rayu API key logout failed");
            }
        }
    }

    pub(super) fn open_rayu_auth_panel(&mut self, initial_view: RayuAuthInitialView) {
        self.inline_interactive_state = None;
        self.inline_view_state = None;
        if matches!(
            self.pending_login,
            Some(
                PendingLogin::Rayu
                    | PendingLogin::RayuCallback
                    | PendingLogin::RayuApiKeyValidating
            )
        ) {
            self.abort_rayu_oauth_login_task();
            self.pending_login = None;
        }
        let notice = match initial_view {
            RayuAuthInitialView::Choose => "Sign in to Rayu",
            RayuAuthInitialView::OAuthLogin => "Rayu browser sign-in",
            RayuAuthInitialView::ApiKeyInput => "Rayu API key (input masked)",
            RayuAuthInitialView::Logout => "Sign out of Rayu",
            RayuAuthInitialView::AccountHub => "Rayu account",
        };
        let (panel, outcomes) = RayuAuthPanel::open(initial_view);
        self.rayu_auth_panel = Some(panel);
        self.set_status_notice(notice);
        self.apply_rayu_auth_outcomes(outcomes);
    }

    pub(super) fn handle_rayu_auth_panel_local_key(
        &mut self,
        code: KeyCode,
        modifiers: KeyModifiers,
    ) -> bool {
        if self.rayu_auth_panel.is_none()
            || (modifiers.contains(KeyModifiers::CONTROL) && code == KeyCode::Char('c'))
        {
            return false;
        }
        if modifiers.contains(KeyModifiers::SHIFT)
            && matches!(code, KeyCode::PageUp | KeyCode::PageDown)
        {
            if code == KeyCode::PageUp {
                self.scroll_up(10);
            } else {
                self.scroll_down(10);
            }
            return true;
        }
        self.handle_rayu_auth_panel_key(KeyEvent::new(code, modifiers))
    }

    pub(super) fn handle_rayu_auth_panel_remote_event(
        &mut self,
        event: &Option<std::result::Result<Event, std::io::Error>>,
    ) -> RemoteRayuPanelEvent {
        if self.rayu_auth_panel.is_none() {
            return RemoteRayuPanelEvent::NotActive;
        }
        let Some(Ok(Event::Key(key))) = event else {
            return RemoteRayuPanelEvent::PassThrough;
        };
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            return RemoteRayuPanelEvent::PassThrough;
        }
        if matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat) {
            crate::tui::ui::note_key_event_read();
            self.note_client_interaction();
            if key.modifiers.contains(KeyModifiers::SHIFT)
                && matches!(key.code, KeyCode::PageUp | KeyCode::PageDown)
            {
                let delta = if key.code == KeyCode::PageUp { -10 } else { 10 };
                return RemoteRayuPanelEvent::ScrollHistory(delta);
            }
            if !(key.kind == KeyEventKind::Repeat && key.code == KeyCode::Enter) {
                self.handle_rayu_auth_panel_key(
                    rayucode_tui_core::korean_input::normalize_key_event(*key),
                );
            }
        }
        RemoteRayuPanelEvent::Consumed {
            needs_redraw: key.kind != KeyEventKind::Release,
        }
    }

    pub(super) fn handle_rayu_auth_panel_key(&mut self, key: KeyEvent) -> bool {
        let Some(panel) = &mut self.rayu_auth_panel else {
            return false;
        };
        let outcomes = panel.handle_key(key);
        self.apply_rayu_auth_outcomes(outcomes);
        true
    }

    pub(super) fn handle_rayu_auth_panel_paste(&mut self, text: &str) -> bool {
        let Some(panel) = &mut self.rayu_auth_panel else {
            return false;
        };
        let outcomes = panel.handle_paste(text);
        self.apply_rayu_auth_outcomes(outcomes);
        true
    }

    pub(super) fn poll_rayu_auth_panel(&mut self) -> bool {
        let Some(panel) = &mut self.rayu_auth_panel else {
            return false;
        };
        let (changed, outcomes) = panel.poll();
        let applied = self.apply_rayu_auth_outcomes(outcomes);
        changed || applied
    }

    pub(super) fn cancel_cancellable_pending_login(&mut self) -> bool {
        let cancellable = matches!(
            self.pending_login.as_ref(),
            Some(pending)
                if !matches!(
                    pending,
                    PendingLogin::Exchanging { .. }
                        | PendingLogin::RayuApiKeyValidating
                        | PendingLogin::Remote
                )
        );
        if !cancellable {
            return false;
        }
        if let Some(pending) = self.pending_login.take() {
            self.handle_login_input(pending, "/cancel".to_string());
        }
        true
    }

    pub(super) fn rearm_rayu_api_key_pending_login(&mut self) {
        let url = format!("{}/dashboard/api-keys", crate::rayu::web_base());
        self.pending_login = Some(PendingLogin::ApiKeyProfile {
            provider_id: "rayu".to_string(),
            provider: "Rayu".to_string(),
            auth_method: "api_key".to_string(),
            docs_url: url,
            env_file: "rayu.env".to_string(),
            key_name: crate::rayu::RAYU_API_KEY_ENV.to_string(),
            default_model: None,
            endpoint: None,
            api_key_optional: false,
            openai_compatible_profile: None,
        });
    }

    pub(super) fn apply_rayu_auth_outcomes(&mut self, outcomes: Vec<RayuAuthOutcome>) -> bool {
        if outcomes.is_empty() {
            return false;
        }
        for outcome in outcomes {
            match outcome {
                RayuAuthOutcome::SignedInOAuth { label } => {
                    self.rayu_auth_panel = None;
                    crate::auth::AuthStatus::invalidate_cache();
                    crate::tui::ui::header::invalidate_account_header_cache();
                    crate::telemetry::record_auth_success("rayu", "oauth");
                    let message = match label.as_deref().filter(|s| !s.trim().is_empty()) {
                        Some(who) => format!("Signed in to Rayu as {who}."),
                        None => "Signed in to Rayu.".to_string(),
                    };
                    self.set_status_notice("Signed in to Rayu");
                    Bus::global().publish(BusEvent::LoginCompleted(LoginCompleted {
                        provider: "rayu".to_string(),
                        success: true,
                        message,
                    }));
                }
                RayuAuthOutcome::SignedInApiKey {
                    masked_preview,
                    offline_unverified,
                } => {
                    self.rayu_auth_panel = None;
                    crate::auth::AuthStatus::invalidate_cache();
                    crate::tui::ui::header::invalidate_account_header_cache();
                    crate::telemetry::record_auth_success("rayu", "api_key");
                    let message = if offline_unverified {
                        format!(
                            "Rayu API key ({masked_preview}) saved offline — will verify on your first request."
                        )
                    } else {
                        format!("Rayu API key ({masked_preview}) verified and activated.")
                    };
                    self.set_status_notice("Rayu API key activated");
                    Bus::global().publish(BusEvent::LoginCompleted(LoginCompleted {
                        provider: "rayu".to_string(),
                        success: true,
                        message,
                    }));
                }
                RayuAuthOutcome::SignedOut { summary, .. } => {
                    self.rayu_auth_panel = None;
                    crate::auth::AuthStatus::invalidate_cache();
                    crate::tui::ui::header::invalidate_account_header_cache();
                    self.invalidate_model_picker_cache();
                    self.push_display_message(DisplayMessage::system(summary));
                    self.set_status_notice("Signed out of Rayu");
                    Bus::global().publish(BusEvent::AuthInvalidated {
                        provider: Some("rayu".to_string()),
                    });
                }
                RayuAuthOutcome::RunDiagnostics => {
                    self.rayu_auth_panel = None;
                    let report = super::auth::render_auth_doctor_markdown(Some("rayu"));
                    self.push_display_message(DisplayMessage::system(report));
                    self.set_status_notice("Auth diagnostics ready");
                }
                RayuAuthOutcome::Closed => {
                    self.rayu_auth_panel = None;
                }
            }
        }
        true
    }
}
