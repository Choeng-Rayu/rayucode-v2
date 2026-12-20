use super::render;
use super::state::{
    AuthPromptReason, AuthSubView, PreUiSetupConfig, PreUiSetupState, SetupEffect, SetupStep,
    ThemeChoice,
};
use crate::rayu::ApiKeyVerdict;
use crate::rayu_auth_ui::RayuAuthEffect;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use rayucode_tui_style::ThemeMode;
use std::time::{Duration, Instant};

fn press(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn ctrl(ch: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(ch), KeyModifiers::CONTROL)
}

fn first_run_config() -> PreUiSetupConfig {
    PreUiSetupConfig {
        include_theme: true,
        include_auth: true,
        include_security: true,
        reason: AuthPromptReason::FirstRun,
        notice: None,
        initial_theme: ThemeChoice::Auto,
        detected_theme: ThemeMode::Dark,
    }
}

fn render_to_string_sized(state: &PreUiSetupState, width: u16, height: u16) -> String {
    let backend = TestBackend::new(width, height);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|frame| render::render(frame, state)).unwrap();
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

fn render_to_string(state: &PreUiSetupState) -> String {
    render_to_string_sized(state, 90, 32)
}

#[test]
fn first_run_wizard_runs_theme_then_auth_then_security_and_freezes_steps() {
    let mut state = PreUiSetupState::new(first_run_config());
    let now = Instant::now();

    assert_eq!(state.steps.len(), 3);
    assert!(matches!(
        state.current_step(),
        Some(SetupStep::Theme { selected: 0 })
    ));

    // Down selects Dark mode and previews it immediately.
    let effects = state.handle_key(press(KeyCode::Down), now);
    assert_eq!(effects, vec![SetupEffect::PreviewTheme(ThemeMode::Dark)]);
    assert!(matches!(
        state.current_step(),
        Some(SetupStep::Theme { selected: 1 })
    ));

    // Down again selects Light mode.
    let effects = state.handle_key(press(KeyCode::Down), now);
    assert_eq!(effects, vec![SetupEffect::PreviewTheme(ThemeMode::Light)]);

    // Enter saves Light mode and advances to RayuAuth(Choose).
    let effects = state.handle_key(press(KeyCode::Enter), now);
    assert_eq!(
        effects,
        vec![
            SetupEffect::PreviewTheme(ThemeMode::Light),
            SetupEffect::SaveTheme(ThemeChoice::Light),
        ]
    );
    assert!(matches!(
        state.current_step(),
        Some(SetupStep::RayuAuth(auth))
            if matches!(auth.view, AuthSubView::Choose { selected: 0, .. })
    ));

    // Esc on root Choose MUST NOT bypass into main UI.
    let effects = state.handle_key(press(KeyCode::Esc), now);
    assert!(effects.is_empty());
    assert!(matches!(
        state.current_step(),
        Some(SetupStep::RayuAuth(auth))
            if matches!(auth.view, AuthSubView::Choose { esc_hint: true, .. })
    ));

    // Selecting option 1 starts OAuth login.
    let effects = state.handle_key(press(KeyCode::Char('1')), now);
    assert_eq!(
        effects,
        vec![SetupEffect::Auth(RayuAuthEffect::StartOAuthLogin)]
    );
    assert!(matches!(
        state.current_step(),
        Some(SetupStep::RayuAuth(auth))
            if matches!(auth.view, AuthSubView::OAuthLogin { .. })
    ));

    // OAuth URL renders visibly so users can copy/paste it.
    let url = "https://rayucode.com/cli-login?port=41234&state=deadbeef".to_string();
    state.on_oauth_prepared(url.clone(), false);
    let screen = render_to_string(&state);
    assert!(screen.contains(&url));
    assert!(screen.contains("Sign in with RayuCode Auth"));

    // Completing OAuth advances to Security (frozen step list keeps index valid!).
    let effects = state.on_oauth_succeeded();
    assert!(effects.is_empty());
    assert!(matches!(state.current_step(), Some(SetupStep::Security)));

    // Enter on Security completes the wizard.
    let effects = state.handle_key(press(KeyCode::Enter), now);
    assert_eq!(effects, vec![SetupEffect::Completed]);
}

#[test]
fn oauth_cancel_and_error_return_cleanly_without_bypassing() {
    let mut state = PreUiSetupState::new(PreUiSetupConfig {
        include_theme: false,
        include_auth: true,
        include_security: false,
        reason: AuthPromptReason::MissingCredentials,
        notice: None,
        initial_theme: ThemeChoice::Auto,
        detected_theme: ThemeMode::Dark,
    });
    let now = Instant::now();

    assert_eq!(
        state.handle_key(press(KeyCode::Enter), now),
        vec![SetupEffect::Auth(RayuAuthEffect::StartOAuthLogin)]
    );

    // Esc cancels the loopback listener and returns to the 2-option menu.
    assert_eq!(
        state.handle_key(press(KeyCode::Esc), now),
        vec![SetupEffect::Auth(RayuAuthEffect::CancelOAuthLogin)]
    );
    assert!(matches!(
        state.current_step(),
        Some(SetupStep::RayuAuth(auth))
            if matches!(auth.view, AuthSubView::Choose { selected: 0, .. })
    ));

    // Pasted callback URL submits directly for SSH/headless login.
    assert_eq!(
        state.handle_key(press(KeyCode::Char('1')), now),
        vec![SetupEffect::Auth(RayuAuthEffect::StartOAuthLogin)]
    );
    state.on_oauth_prepared(
        "https://rayucode.com/cli-login?port=99&state=abc".into(),
        true,
    );
    state.handle_paste("http://127.0.0.1:99/callback?code=c1&state=abc\n");
    assert_eq!(
        state.handle_key(press(KeyCode::Enter), now),
        vec![SetupEffect::Auth(RayuAuthEffect::SubmitCallbackUrl(
            "http://127.0.0.1:99/callback?code=c1&state=abc".to_string()
        ))]
    );

    // OAuth failure keeps user inside OAuth screen with retry or Esc back to Choose.
    state.on_oauth_failed("Token exchange failed".into());
    let screen = render_to_string(&state);
    assert!(screen.contains("Token exchange failed"));
}

#[test]
fn api_key_input_masks_secret_validates_prefix_and_handles_all_verdicts() {
    let mut state = PreUiSetupState::new(PreUiSetupConfig {
        include_theme: false,
        include_auth: true,
        include_security: false,
        reason: AuthPromptReason::RelaunchInvalidKey,
        notice: Some("Your saved Rayu API key was rejected.".to_string()),
        initial_theme: ThemeChoice::Dark,
        detected_theme: ThemeMode::Dark,
    });
    let now = Instant::now();

    let choose_screen = render_to_string(&state);
    assert!(choose_screen.contains("Your saved Rayu API key was rejected."));
    assert!(choose_screen.contains("Sign in with RayuCode Auth"));
    assert!(choose_screen.contains("Use a Rayu API key"));

    // Choose option 2 (API key).
    assert!(state.handle_key(press(KeyCode::Char('2')), now).is_empty());

    // Wrong prefix is rejected inline before hitting network.
    state.handle_paste("sk-not-a-rayu-key");
    assert!(state.handle_key(press(KeyCode::Enter), now).is_empty());
    let err_screen = render_to_string(&state);
    assert!(err_screen.contains("rayu_sk_live_"));
    assert!(!err_screen.contains("sk-not-a-rayu-key"));

    // Clear with Ctrl+U and paste a properly prefixed secret key.
    assert!(state.handle_key(ctrl('u'), now).is_empty());
    let secret = "rayu_sk_live_SUPER_SECRET_TOKEN_12345";
    state.handle_paste(&format!("  {secret}\n"));
    let masked_screen = render_to_string(&state);
    assert!(masked_screen.contains(&"*".repeat(secret.len())));
    assert!(!masked_screen.contains(secret));

    // Submitting emits ValidateApiKey with trimmed key.
    assert_eq!(
        state.handle_key(press(KeyCode::Enter), now),
        vec![SetupEffect::Auth(RayuAuthEffect::ValidateApiKey(
            secret.to_string()
        ))]
    );
    let checking_screen = render_to_string(&state);
    assert!(checking_screen.contains("Checking your Rayu API key"));

    // Invalid, NoCredit, and Unavailable verdicts stay on the input with an error.
    for verdict in [
        ApiKeyVerdict::Invalid,
        ApiKeyVerdict::NoCredit,
        ApiKeyVerdict::Unavailable,
    ] {
        let effects = state.on_api_key_result(verdict, None);
        assert!(effects.is_empty());
        assert!(matches!(
            state.current_step(),
            Some(SetupStep::RayuAuth(auth))
                if matches!(
                    auth.view,
                    AuthSubView::ApiKeyInput {
                        checking: false,
                        error: Some(_),
                        ..
                    }
                )
        ));
    }

    // Pressing Esc while validating MUST cancel the in-flight validation task.
    assert_eq!(
        state.handle_key(press(KeyCode::Enter), now),
        vec![SetupEffect::Auth(RayuAuthEffect::ValidateApiKey(
            secret.to_string()
        ))]
    );
    assert_eq!(
        state.handle_key(press(KeyCode::Esc), now),
        vec![SetupEffect::Auth(RayuAuthEffect::CancelApiKeyValidation)]
    );

    // Re-enter API key and verify Valid verdict completes the auth-only wizard.
    assert!(state.handle_key(press(KeyCode::Char('2')), now).is_empty());
    state.handle_paste(secret);
    let _ = state.handle_key(press(KeyCode::Enter), now);
    assert_eq!(
        state.on_api_key_result(ApiKeyVerdict::Valid, None),
        vec![SetupEffect::Completed]
    );
}

#[test]
fn double_ctrl_c_cancels_setup_before_entering_main_ui() {
    let mut state = PreUiSetupState::new(first_run_config());
    let t0 = Instant::now();

    // First Ctrl+C arms exit confirmation without cancelling yet.
    assert!(state.handle_key(ctrl('c'), t0).is_empty());
    assert!(state.ctrl_c_pending());
    assert!(render_to_string(&state).contains("Press Ctrl+C again to exit"));

    // Waiting past the 1.5s window clears the pending state.
    state.tick(t0 + Duration::from_secs(2));
    assert!(!state.ctrl_c_pending());

    // Pressing Ctrl+C twice within the window returns Cancelled.
    let t1 = t0 + Duration::from_secs(3);
    assert!(state.handle_key(ctrl('c'), t1).is_empty());
    assert_eq!(
        state.handle_key(ctrl('c'), t1 + Duration::from_millis(300)),
        vec![SetupEffect::Cancelled]
    );
}

#[test]
fn windows_raw_key_paste_burst_populates_api_key_without_premature_submit() {
    use crate::tui::terminal_events::{PASTE_ACTIVE_IDLE_FLUSH, PasteBurst};
    use crossterm::event::{Event, KeyEventKind};

    let mut state = PreUiSetupState::new(PreUiSetupConfig {
        include_theme: false,
        include_auth: true,
        include_security: false,
        reason: AuthPromptReason::FirstRun,
        notice: None,
        initial_theme: ThemeChoice::Dark,
        detected_theme: ThemeMode::Dark,
    });
    let t0 = Instant::now();

    // Choose API key entry (option 2).
    assert!(state.handle_key(press(KeyCode::Char('2')), t0).is_empty());

    // Simulate Windows Terminal / ConPTY pasting an API key with trailing CRLF
    // as rapid raw Press+Release key events.
    let mut burst = PasteBurst::new(true);
    let secret = "rayu_sk_live_WIN_PASTE_SECRET_999";
    let mut now = t0 + Duration::from_millis(100);
    for ch in secret.chars() {
        burst.push(
            Event::Key(KeyEvent::new_with_kind(
                KeyCode::Char(ch),
                KeyModifiers::NONE,
                KeyEventKind::Press,
            )),
            now,
        );
        burst.push(
            Event::Key(KeyEvent::new_with_kind(
                KeyCode::Char(ch),
                KeyModifiers::NONE,
                KeyEventKind::Release,
            )),
            now,
        );
        now += Duration::from_micros(200);
    }
    burst.push(
        Event::Key(KeyEvent::new_with_kind(
            KeyCode::Enter,
            KeyModifiers::NONE,
            KeyEventKind::Press,
        )),
        now,
    );
    burst.push(
        Event::Key(KeyEvent::new_with_kind(
            KeyCode::Enter,
            KeyModifiers::NONE,
            KeyEventKind::Release,
        )),
        now,
    );

    // Nothing leaks before the idle flush window closes.
    assert!(burst.pop_ready().is_none());

    // After the paste burst flushes, it arrives as one `Event::Paste` whose
    // trailing newline is stripped by `handle_paste` without auto-submitting.
    let flushed_at = now + PASTE_ACTIVE_IDLE_FLUSH;
    burst.expire(flushed_at);
    let mut emitted = Vec::new();
    while let Some(ev) = burst.pop_ready() {
        emitted.push(ev);
    }
    assert_eq!(emitted, vec![Event::Paste(format!("{secret}\n"))]);

    for ev in emitted {
        let effects = super::dispatch_terminal_event(ev, &mut state, flushed_at);
        assert!(
            effects.is_empty(),
            "pasted trailing newline must not prematurely submit: {effects:?}"
        );
    }

    let screen = render_to_string(&state);
    assert!(screen.contains(&"*".repeat(secret.len())));
    assert!(!screen.contains(secret));

    // Explicit user Enter afterward submits the exact sanitized API key.
    assert_eq!(
        state.handle_key(press(KeyCode::Enter), flushed_at + Duration::from_secs(1)),
        vec![SetupEffect::Auth(RayuAuthEffect::ValidateApiKey(
            secret.to_string()
        ))]
    );
}

#[test]
fn logged_out_reason_shows_reauth_prompt_and_blocks_esc_bypass() {
    let mut state = PreUiSetupState::new(PreUiSetupConfig {
        include_theme: false,
        include_auth: true,
        include_security: false,
        reason: AuthPromptReason::LoggedOut,
        notice: Some("Note: RAYU_API_KEY is exported in your shell.".to_string()),
        initial_theme: ThemeChoice::Dark,
        detected_theme: ThemeMode::Dark,
    });
    let screen = render_to_string(&state);
    assert!(screen.contains("Signed out of Rayu"));
    assert!(screen.contains("RAYU_API_KEY is exported in your shell"));
    assert!(screen.contains("Sign in with RayuCode Auth"));
    assert!(screen.contains("Use a Rayu API key"));

    // Esc must never bypass re-authentication after /logout.
    assert!(
        state
            .handle_key(press(KeyCode::Esc), Instant::now())
            .is_empty()
    );
    let after_esc = render_to_string(&state);
    assert!(after_esc.contains("Rayu sign-in is required before entering the CLI"));
}

#[test]
fn standard_80x24_terminal_keeps_oauth_error_and_footer_visible() {
    let mut state = PreUiSetupState::new(PreUiSetupConfig {
        include_theme: false,
        include_auth: true,
        include_security: false,
        reason: AuthPromptReason::LoggedOut,
        notice: None,
        initial_theme: ThemeChoice::Dark,
        detected_theme: ThemeMode::Dark,
    });
    let now = Instant::now();
    assert_eq!(
        state.handle_key(press(KeyCode::Char('1')), now),
        vec![SetupEffect::Auth(RayuAuthEffect::StartOAuthLogin)]
    );
    state.on_oauth_prepared(
        "https://rayucode.com/cli-login?port=41234&state=0123456789abcdef0123456789abcdef".into(),
        true,
    );
    state.handle_paste("http://127.0.0.1:41234/callback?bad=1");
    state.on_oauth_failed("The callback URL contains no authorization code.".into());

    let compact = render_to_string_sized(&state, 80, 24);
    assert!(compact.contains("Welcome to Rayu-CLI"), "{compact}");
    assert!(
        compact.contains("The callback URL contains no authorization code."),
        "{compact}"
    );
    assert!(compact.contains("Ctrl+U"), "{compact}");
    assert!(compact.contains("Esc to go back"), "{compact}");
}
