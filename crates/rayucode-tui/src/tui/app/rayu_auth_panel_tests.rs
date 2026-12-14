//! Targeted regression tests for the unified docked RayuAuthPanel, composer
//! secret masking, failed-validation retry safety, and Esc cancellation.

use crate::bus::LoginCompleted;
use crate::rayu_auth_ui::{RayuAuthInitialView, RayuAuthView};
use crate::tui::TuiState;
use crate::tui::app::PendingLogin;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::TestBackend;

fn press(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

#[test]
fn rayu_only_commands_open_unified_docked_panel_and_route_paste_away_from_composer() {
    let _rayu_only = crate::rayu::scoped_other_providers_enabled_for_tests(false);
    let mut app = crate::tui::app::tests::create_test_app();

    // /account opens AccountHub inside the docked bottom panel slot.
    app.set_input_for_test("/account");
    app.submit_input();
    assert!(app.question_active());
    assert!(matches!(
        app.rayu_auth_panel.as_ref().map(|p| &p.state.view),
        Some(RayuAuthView::AccountHub { .. })
    ));

    // Selecting [2] enters ApiKeyInput; pasting a secret NEVER touches app.input.
    assert!(app.handle_rayu_auth_panel_key(press(KeyCode::Char('2'))));
    let secret = "rayu_sk_live_PANEL_SECRET_5555";
    app.handle_paste(format!("  \"{secret}\"\n"));
    assert!(
        app.input.is_empty(),
        "secret pasted into RayuAuthPanel must never enter the chat composer"
    );

    // Draw docked panel and verify secret is strictly masked.
    let backend = TestBackend::new(80, 14);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal
        .draw(|frame| app.draw_question_panel(frame, frame.area()))
        .unwrap();
    let buf = terminal.backend().buffer();
    let rendered: String = (0..buf.area.height)
        .flat_map(|y| (0..buf.area.width).map(move |x| buf[(x, y)].symbol()))
        .collect();
    assert!(!rendered.contains(secret));
    assert!(rendered.contains("****"));

    // Esc backs out to AccountHub, second Esc closes cleanly.
    assert!(app.handle_rayu_auth_panel_key(press(KeyCode::Esc)));
    assert!(matches!(
        app.rayu_auth_panel.as_ref().map(|p| &p.state.view),
        Some(RayuAuthView::AccountHub { .. })
    ));
    assert!(app.handle_rayu_auth_panel_key(press(KeyCode::Esc)));
    assert!(app.rayu_auth_panel.is_none());
    assert!(!app.question_active());
}

#[test]
fn fallback_composer_masks_api_keys_cancels_on_esc_and_rearms_after_failed_validation() {
    let mut app = crate::tui::app::tests::create_test_app();
    app.start_rayu_api_key_composer_login();
    assert!(app.mask_composer_input());

    let secret = "rayu_sk_live_COMPOSER_SECRET_8888";
    app.set_input_for_test(secret);
    let backend = TestBackend::new(80, 24);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal
        .draw(|frame| crate::tui::ui::draw(frame, &app))
        .unwrap();
    let buf = terminal.backend().buffer();
    let rendered: String = (0..buf.area.height)
        .flat_map(|y| (0..buf.area.width).map(move |x| buf[(x, y)].symbol()))
        .collect();
    assert!(
        !rendered.contains(secret),
        "fallback composer must never draw API keys in plaintext"
    );
    assert!(rendered.contains("****"));

    // Esc cancels cancellable pending_login cleanly.
    app.handle_key(KeyCode::Esc, KeyModifiers::NONE).unwrap();
    assert!(app.pending_login.is_none());
    assert!(app.input.is_empty());

    // Failed async validation during RayuApiKeyValidating must re-arm
    // ApiKeyProfile so an immediate retry paste cannot leak into chat.
    app.pending_login = Some(PendingLogin::RayuApiKeyValidating);
    assert!(
        app.login_input_hint()
            .unwrap()
            .contains("validating API key")
    );
    app.handle_login_completed(LoginCompleted {
        provider: "rayu".to_string(),
        success: false,
        message: "Rejected".to_string(),
    });
    assert!(matches!(
        &app.pending_login,
        Some(PendingLogin::ApiKeyProfile { provider_id, .. }) if provider_id == "rayu"
    ));

    // Direct panel open for Logout works even when signed out.
    app.open_rayu_auth_panel(RayuAuthInitialView::Logout);
    assert!(matches!(
        app.rayu_auth_panel.as_ref().map(|p| &p.state.view),
        Some(RayuAuthView::Logout { .. })
    ));
}

#[test]
fn rayu_auth_panel_e2e_api_key_validation_and_logout_updates_credentials() {
    let _guard = crate::storage::lock_test_env();
    let temp = tempfile::tempdir().unwrap();
    let prev_home = std::env::var_os("RAYU_HOME");
    let prev_xdg = std::env::var_os("XDG_CONFIG_HOME");
    let prev_key = std::env::var_os("RAYU_API_KEY");
    let prev_gw = std::env::var_os("RAYU_GATEWAY_URL");
    crate::env::set_var("RAYU_HOME", temp.path().to_str().unwrap());
    crate::env::set_var("XDG_CONFIG_HOME", temp.path().to_str().unwrap());
    crate::env::remove_var("RAYU_API_KEY");
    let _rayu_only = crate::rayu::scoped_other_providers_enabled_for_tests(false);

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        use std::io::{Read, Write};
        if let Ok((mut stream, _)) = listener.accept() {
            let mut buf = [0u8; 1024];
            let _ = stream.read(&mut buf);
            let body = r#"{"plan":"pro","planName":"Pro","creditsPerPeriod":100.0,"usedCredits":2.0,"remainingCredits":98.0,"resetSeconds":3600,"topupBalance":0.0,"topUpEnabled":false}"#;
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
        }
    });
    crate::env::set_var("RAYU_GATEWAY_URL", &base);

    let rt = tokio::runtime::Runtime::new().unwrap();
    let _enter = rt.enter();
    let mut app = crate::tui::app::tests::create_test_app();
    app.set_input_for_test("/login rayu-api");
    app.submit_input();

    let key = "rayu_sk_live_E2E_PANEL_KEY_9876";
    app.handle_paste(format!("RAYU_API_KEY=\"{key}\"\n"));
    app.handle_rayu_auth_panel_key(press(KeyCode::Enter));

    rt.block_on(async {
        for _ in 0..80 {
            app.poll_rayu_auth_panel();
            if app.rayu_auth_panel.is_none() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    });
    let _ = server.join();
    assert!(app.rayu_auth_panel.is_none(), "panel must close on valid key");
    assert_eq!(crate::rayu::configured_api_key().as_deref(), Some(key));

    // Now open /logout via panel and pick [1] to clear the saved key.
    app.set_input_for_test("/logout");
    app.submit_input();
    app.handle_rayu_auth_panel_key(press(KeyCode::Char('1')));
    assert!(app.rayu_auth_panel.is_none());
    assert!(!crate::rayu::has_saved_api_key());

    // Restore env vars cleanly.
    match prev_home {
        Some(v) => crate::env::set_var("RAYU_HOME", v.to_string_lossy().as_ref()),
        None => crate::env::remove_var("RAYU_HOME"),
    }
    match prev_xdg {
        Some(v) => crate::env::set_var("XDG_CONFIG_HOME", v.to_string_lossy().as_ref()),
        None => crate::env::remove_var("XDG_CONFIG_HOME"),
    }
    match prev_key {
        Some(v) => crate::env::set_var("RAYU_API_KEY", v.to_string_lossy().as_ref()),
        None => crate::env::remove_var("RAYU_API_KEY"),
    }
    match prev_gw {
        Some(v) => crate::env::set_var("RAYU_GATEWAY_URL", v.to_string_lossy().as_ref()),
        None => crate::env::remove_var("RAYU_GATEWAY_URL"),
    }
}
