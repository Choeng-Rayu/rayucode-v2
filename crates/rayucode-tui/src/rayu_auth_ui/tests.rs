use super::{
    AuthPromptReason, RayuAuthConfig, RayuAuthEffect, RayuAuthInitialView, RayuAuthState,
    RayuAuthView, render,
};
use crate::rayu::{ActiveRayuCredential, ApiKeyVerdict, RayuAuthSnapshot};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::widgets::{Paragraph, Wrap};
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

fn render_screen(state: &RayuAuthState, width: u16, height: u16) -> String {
    let backend = TestBackend::new(width, height);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal
        .draw(|frame| {
            let lines = render::build_auth_lines(state, frame.area().width);
            frame.render_widget(
                Paragraph::new(lines).wrap(Wrap { trim: false }),
                frame.area(),
            );
        })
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
fn choose_view_offers_only_single_auth_options_and_blocks_esc_bypass() {
    let (mut state, effects) = RayuAuthState::new(RayuAuthConfig {
        reason: Some(AuthPromptReason::LoggedOut),
        notice: None,
        initial_view: RayuAuthInitialView::Choose,
        snapshot: signed_out_snapshot(),
    });
    assert!(effects.is_empty());

    let screen = render_screen(&state, 84, 18);
    assert!(screen.contains("Signed out of Rayu"));
    assert!(screen.contains("RayuCode Auth"));
    assert!(screen.contains("Use a Rayu API key"));

    // Esc MUST show hint instead of dismissing.
    assert!(state.handle_key(press(KeyCode::Esc)).is_empty());
    assert!(matches!(
        state.view,
        RayuAuthView::Choose { esc_hint: true, .. }
    ));
    let hint_screen = render_screen(&state, 84, 18);
    assert!(hint_screen.contains("Choose option 1 or 2"));

    // Down toggles cleanly between the 2 options only.
    assert!(state.handle_key(press(KeyCode::Down)).is_empty());
    assert!(matches!(
        state.view,
        RayuAuthView::Choose { selected: 1, .. }
    ));
    assert!(state.handle_key(press(KeyCode::Down)).is_empty());
    assert!(matches!(
        state.view,
        RayuAuthView::Choose { selected: 0, .. }
    ));
}

#[test]
fn api_key_esc_during_validation_emits_cancel_and_unavailable_allows_offline_save() {
    let (mut state, effects) = RayuAuthState::new(RayuAuthConfig {
        reason: Some(AuthPromptReason::FirstRun),
        notice: None,
        initial_view: RayuAuthInitialView::ApiKeyInput,
        snapshot: signed_out_snapshot(),
    });
    assert!(effects.is_empty());

    // Quoted export assignment normalizes cleanly and never renders plaintext.
    let secret = "rayu_sk_live_SUPER_SECRET_KEY_4321";
    state.handle_paste(&format!("export RAYU_API_KEY=\"{secret}\"\n"));
    let masked_frame = render_screen(&state, 80, 14);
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
    assert!(matches!(
        state.view,
        RayuAuthView::Choose { selected: 1, .. }
    ));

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
    let warn_frame = render_screen(&state, 84, 16);
    assert!(warn_frame.contains("save anyway"));

    assert_eq!(
        state.handle_key(press(KeyCode::Char('s'))),
        vec![RayuAuthEffect::SaveApiKeyOffline(secret.to_string())]
    );
}

#[test]
fn ctrl_v_paste_oauth_api_key_autoforward_and_light_theme_render() {
    rayucode_tui_style::set_theme_mode(ThemeMode::Light);
    let (mut state, _) = RayuAuthState::new(RayuAuthConfig {
        reason: Some(AuthPromptReason::LoggedOut),
        notice: Some("Note: $RAYU_API_KEY is exported in your shell.".to_string()),
        initial_view: RayuAuthInitialView::OAuthLogin,
        snapshot: signed_out_snapshot(),
    });

    assert_eq!(
        state.handle_key(ctrl('v')),
        vec![RayuAuthEffect::RequestClipboardPaste]
    );

    // Ctrl+U clears OAuth callback input cleanly.
    state.handle_paste("http://127.0.0.1:9999/callback?code=abc");
    state.handle_key(ctrl('u'));
    assert!(matches!(
        &state.view,
        RayuAuthView::OAuthLogin { callback_input, cursor: 0, .. } if callback_input.is_empty()
    ));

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

    let _ = state.on_api_key_result(ApiKeyVerdict::Invalid, None, Some(key.to_string()));
    assert_eq!(
        state.handle_key(ctrl('v')),
        vec![RayuAuthEffect::RequestClipboardPaste]
    );
    let narrow = render_screen(&state, 56, 20);
    assert!(narrow.contains("Enter to validate"));

    rayucode_tui_style::set_theme_mode(ThemeMode::Dark);
}
