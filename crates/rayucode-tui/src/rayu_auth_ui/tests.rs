use super::{
    AccountHubAction, AuthPromptReason, LogoutOption, LogoutScope, RayuAuthConfig, RayuAuthEffect,
    RayuAuthInitialView, RayuAuthState, RayuAuthView, render,
};
use crate::rayu::{ActiveRayuCredential, ApiKeySource, ApiKeyVerdict, RayuAuthSnapshot};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use rayucode_tui_style::ThemeMode;

fn press(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn ctrl(ch: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(ch), KeyModifiers::CONTROL)
}

fn signed_out_snapshot() -> RayuAuthSnapshot {
    RayuAuthSnapshot {
        active: ActiveRayuCredential::SignedOut,
        has_oauth_session: false,
        oauth_email: None,
        oauth_display_name: None,
        saved_api_key_masked: None,
        env_api_key_masked: None,
        legacy_api_key_masked: None,
        oauth_shadows_api_key: false,
        env_overrides_saved_key: false,
        api_key_verdict: None,
        api_key_plan_name: None,
        env_file_display: "~/.config/rayucode/rayu.env".to_string(),
    }
}

fn dual_credential_snapshot() -> RayuAuthSnapshot {
    RayuAuthSnapshot {
        active: ActiveRayuCredential::OAuth {
            email: Some("dev@rayu.dev".to_string()),
            display_name: Some("Dev".to_string()),
            expires_at: 9_999_999_999_000,
        },
        has_oauth_session: true,
        oauth_email: Some("dev@rayu.dev".to_string()),
        oauth_display_name: Some("Dev".to_string()),
        saved_api_key_masked: Some("rayu_sk_live_••••1234".to_string()),
        env_api_key_masked: Some("rayu_sk_live_••••9999".to_string()),
        legacy_api_key_masked: None,
        oauth_shadows_api_key: true,
        env_overrides_saved_key: true,
        api_key_verdict: Some(ApiKeyVerdict::Valid),
        api_key_plan_name: Some("Pro".to_string()),
        env_file_display: "~/.config/rayucode/rayu.env".to_string(),
    }
}

fn render_docked(state: &RayuAuthState, width: u16, height: u16) -> String {
    let backend = TestBackend::new(width, height);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal
        .draw(|frame| render::draw_docked_panel(frame, frame.area(), state))
        .unwrap();
    let buf = terminal.backend().buffer();
    let mut out = String::new();
    for y in 0..buf.area.height {
        for x in 0..buf.area.width {
            out.push_str(buf[(x, y)].symbol());
        }
        out.push('\n');
    }
    out
}

#[test]
fn api_key_esc_during_validation_emits_cancel_and_unavailable_allows_offline_save() {
    let (mut state, effects) = RayuAuthState::new(RayuAuthConfig {
        dismissible: true,
        reason: None,
        notice: None,
        initial_view: RayuAuthInitialView::ApiKeyInput,
        snapshot: signed_out_snapshot(),
    });
    assert!(effects.is_empty());

    // Quoted export assignment normalizes cleanly and never renders plaintext.
    let secret = "rayu_sk_live_SUPER_SECRET_KEY_4321";
    state.handle_paste(&format!("export RAYU_API_KEY=\"{secret}\"\n"));
    let masked_frame = render_docked(&state, 80, 14);
    assert!(!masked_frame.contains(secret));
    assert!(masked_frame.contains("****"));

    assert_eq!(
        state.handle_key(press(KeyCode::Enter)),
        vec![RayuAuthEffect::ValidateApiKey(secret.to_string())]
    );

    // Esc while validating MUST cancel the in-flight task.
    assert_eq!(
        state.handle_key(press(KeyCode::Esc)),
        vec![RayuAuthEffect::CancelApiKeyValidation]
    );
    assert!(matches!(state.view, RayuAuthView::Choose { selected: 1, .. }));

    // Re-enter API key, simulate Unavailable -> [S] saves offline cleanly.
    state.handle_key(press(KeyCode::Char('2')));
    state.handle_paste(secret);
    assert_eq!(
        state.handle_key(press(KeyCode::Enter)),
        vec![RayuAuthEffect::ValidateApiKey(secret.to_string())]
    );
    assert!(
        state
            .on_api_key_result(ApiKeyVerdict::Unavailable, None, Some(secret.to_string()))
            .is_empty()
    );
    let warn_frame = render_docked(&state, 84, 14);
    assert!(warn_frame.contains("Save anyway"));

    assert_eq!(
        state.handle_key(press(KeyCode::Char('s'))),
        vec![RayuAuthEffect::SaveApiKeyOffline(secret.to_string())]
    );
}

#[test]
fn logout_view_adapts_to_credentials_and_warns_on_env_var() {
    let (mut state, _) = RayuAuthState::new(RayuAuthConfig {
        dismissible: true,
        reason: None,
        notice: None,
        initial_view: RayuAuthInitialView::Logout,
        snapshot: dual_credential_snapshot(),
    });

    let frame = render_docked(&state, 88, 16);
    assert!(frame.contains("dev@rayu.dev"));
    assert!(frame.contains("unset RAYU_API_KEY"));

    assert_eq!(
        state.handle_key(press(KeyCode::Char('1'))),
        vec![RayuAuthEffect::PerformLogout(LogoutScope::All)]
    );
    assert_eq!(
        state.handle_key(press(KeyCode::Char('2'))),
        vec![RayuAuthEffect::PerformLogout(LogoutScope::SessionOnly)]
    );
    assert_eq!(
        state.handle_key(press(KeyCode::Char('3'))),
        vec![RayuAuthEffect::PerformLogout(LogoutScope::ApiKeyOnly)]
    );

    // Already signed out shows a single "Sign in to Rayu now" shortcut.
    let (mut empty_state, _) = RayuAuthState::new(RayuAuthConfig {
        dismissible: true,
        reason: None,
        notice: None,
        initial_view: RayuAuthInitialView::Logout,
        snapshot: signed_out_snapshot(),
    });
    assert!(matches!(
        &empty_state.view,
        RayuAuthView::Logout { options, .. } if options == &vec![LogoutOption::SignInNow]
    ));
    empty_state.handle_key(press(KeyCode::Enter));
    assert!(matches!(empty_state.view, RayuAuthView::Choose { .. }));
}

#[test]
fn account_hub_transitions_and_renders_cleanly_at_narrow_width_in_light_theme() {
    rayucode_tui_style::set_theme_mode(ThemeMode::Light);
    let snapshot = RayuAuthSnapshot {
        active: ActiveRayuCredential::ApiKey {
            source: ApiKeySource::SavedEnvFile,
            masked_preview: "rayu_sk_live_••••7777".to_string(),
            verdict: Some(ApiKeyVerdict::Valid),
            plan_name: Some("Pro".to_string()),
        },
        saved_api_key_masked: Some("rayu_sk_live_••••7777".to_string()),
        ..signed_out_snapshot()
    };
    let (mut state, _) = RayuAuthState::new(RayuAuthConfig {
        dismissible: true,
        reason: Some(AuthPromptReason::FirstRun),
        notice: None,
        initial_view: RayuAuthInitialView::AccountHub,
        snapshot,
    });

    assert!(matches!(
        &state.view,
        RayuAuthView::AccountHub { actions, .. }
            if actions.contains(&AccountHubAction::OpenLogout)
                && actions.contains(&AccountHubAction::RunDiagnostics)
    ));

    let narrow = render_docked(&state, 54, 14);
    assert!(narrow.contains("[ACCOUNT]"));
    assert!(narrow.contains("rayu_sk_live_••••7777") || narrow.contains("••••7777"));

    // Quick-pick [4] runs diagnostics; Esc closes when dismissible.
    assert_eq!(
        state.handle_key(press(KeyCode::Char('4'))),
        vec![RayuAuthEffect::RunDiagnostics]
    );
    assert_eq!(
        state.handle_key(press(KeyCode::Esc)),
        vec![RayuAuthEffect::Closed]
    );

    // Ctrl+U clears cursor cleanly on OAuth callback input.
    state.handle_key(press(KeyCode::Char('1')));
    state.handle_paste("http://127.0.0.1:9999/callback?code=abc");
    state.handle_key(ctrl('u'));
    assert!(matches!(
        &state.view,
        RayuAuthView::OAuthLogin { callback_input, cursor: 0, .. } if callback_input.is_empty()
    ));

    rayucode_tui_style::set_theme_mode(ThemeMode::Dark);
}

#[test]
fn ctrl_v_paste_oauth_api_key_autoforward_and_narrow_footer_preservation() {
    let (mut state, _) = RayuAuthState::new(RayuAuthConfig {
        dismissible: true,
        reason: None,
        notice: None,
        initial_view: RayuAuthInitialView::OAuthLogin,
        snapshot: signed_out_snapshot(),
    });

    // Ctrl+V requests clipboard paste in OAuthLogin.
    assert_eq!(
        state.handle_key(ctrl('v')),
        vec![RayuAuthEffect::RequestClipboardPaste]
    );

    // Pasting a rayu_sk_live_ key on OAuthLogin + Enter cancels OAuth and validates key directly.
    let key = "rayu_sk_live_PASTED_IN_OAUTH_1234";
    state.handle_paste(&format!("\"{key}\""));
    assert_eq!(
        state.handle_key(press(KeyCode::Enter)),
        vec![
            RayuAuthEffect::CancelOAuthLogin,
            RayuAuthEffect::ValidateApiKey(key.to_string()),
        ]
    );
    assert!(matches!(
        &state.view,
        RayuAuthView::ApiKeyInput { checking: true, .. }
    ));

    // After a long Invalid error message at narrow width, footer and bottom rule MUST stay visible.
    let _ = state.on_api_key_result(ApiKeyVerdict::Invalid, None, Some(key.to_string()));
    assert_eq!(
        state.handle_key(ctrl('v')),
        vec![RayuAuthEffect::RequestClipboardPaste]
    );
    let height = render::panel_height(&state, 56, 20);
    let narrow = render_docked(&state, 56, height);
    assert!(
        narrow.contains("[Enter]"),
        "footer must not be clipped by wrapped error rows:\n{narrow}"
    );
    assert!(
        narrow.lines().last().is_some_and(|line| line.contains('─')),
        "bottom border rule must remain visible:\n{narrow}"
    );
}
