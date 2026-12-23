use super::agents_runtime_args;
use super::ensure_swarm_prompt_edit_path;
use super::parse_diff_mode_name;
use super::parse_manual_subagent_spec;

#[test]
fn agents_profile_and_target_set_route_to_daemon_but_picker_stays_local() {
    let args = |s: &str| agents_runtime_args(s).map(|v| v.join(" "));
    assert_eq!(
        args("/agents profile add coder claude:x Code edits").as_deref(),
        Some("profile add coder claude:x Code edits")
    );
    assert_eq!(
        args("/agents default profile list").as_deref(),
        Some("global profile list")
    );
    assert_eq!(
        args("/agents reviewer research").as_deref(),
        Some("review research")
    );
    assert_eq!(
        args("/agents global swarm coder").as_deref(),
        Some("global swarm coder")
    );
    assert_eq!(
        args("/agent profile add coder claude:x Code edits").as_deref(),
        Some("profile add coder claude:x Code edits")
    );
    assert_eq!(
        args("/agent global swarm default").as_deref(),
        Some("global swarm default")
    );
    assert_eq!(
        args("/agent subagent-model inherit").as_deref(),
        Some("swarm inherit")
    );
    for local in [
        "/agent",
        "/agent global",
        "/agent swarm",
        "/agentx profile",
        "/agents",
        "/agents global",
        "/agents review",
        "/agentsx profile",
        "/agents foo bar",
    ] {
        assert_eq!(args(local), None, "{local}");
    }
}

#[test]
fn parse_diff_mode_name_maps_known_aliases() {
    use crate::config::DiffDisplayMode;
    assert_eq!(parse_diff_mode_name("off"), Some(DiffDisplayMode::Off));
    assert_eq!(parse_diff_mode_name("none"), Some(DiffDisplayMode::Off));
    assert_eq!(
        parse_diff_mode_name("inline"),
        Some(DiffDisplayMode::Inline)
    );
    assert_eq!(parse_diff_mode_name("on"), Some(DiffDisplayMode::Inline));
    assert_eq!(
        parse_diff_mode_name("full"),
        Some(DiffDisplayMode::FullInline)
    );
    assert_eq!(parse_diff_mode_name("file"), Some(DiffDisplayMode::File));
}

#[test]
fn parse_diff_mode_name_is_case_insensitive_and_trims() {
    use crate::config::DiffDisplayMode;
    assert_eq!(parse_diff_mode_name("  FILE "), Some(DiffDisplayMode::File));
}

#[test]
fn parse_diff_mode_name_rejects_unknown() {
    for removed in ["pinned", "pin", "pane", "  PINNED "] {
        assert_eq!(parse_diff_mode_name(removed), None);
    }
    assert_eq!(parse_diff_mode_name("sidebyside"), None);
    assert_eq!(parse_diff_mode_name(""), None);
}

#[test]
fn parse_manual_subagent_spec_accepts_flags_and_prompt() {
    let spec = parse_manual_subagent_spec(
        "--type research --model gpt-5.4 --continue session_123 investigate this bug",
    )
    .expect("parse manual subagent spec");

    assert_eq!(spec.subagent_type, "research");
    assert_eq!(spec.model.as_deref(), Some("gpt-5.4"));
    assert_eq!(spec.session_id.as_deref(), Some("session_123"));
    assert_eq!(spec.prompt, "investigate this bug");
}

#[test]
fn parse_manual_subagent_spec_rejects_missing_prompt() {
    let err = parse_manual_subagent_spec("--model gpt-5.4")
        .expect_err("missing prompt should be rejected");
    assert!(err.contains("Missing prompt"));
}

#[test]
fn swarm_prompt_edit_path_prefers_nonblank_project_override() {
    let project = tempfile::tempdir().expect("project tempdir");
    let rayu_home = tempfile::tempdir().expect("rayu tempdir");
    let project_prompt = project.path().join(".rayu/swarm-prompt.md");
    std::fs::create_dir_all(project_prompt.parent().expect("prompt parent"))
        .expect("create project config dir");
    std::fs::write(&project_prompt, "project routing").expect("write project prompt");
    std::fs::write(rayu_home.path().join("swarm-prompt.md"), "global routing")
        .expect("write global prompt");

    let path = ensure_swarm_prompt_edit_path(project.path().to_str(), rayu_home.path())
        .expect("resolve prompt path");
    assert_eq!(path, project_prompt);
}

#[test]
fn swarm_prompt_edit_path_falls_back_to_nonblank_global_override() {
    let project = tempfile::tempdir().expect("project tempdir");
    let rayu_home = tempfile::tempdir().expect("rayu tempdir");
    let project_prompt = project.path().join(".rayu/swarm-prompt.md");
    std::fs::create_dir_all(project_prompt.parent().expect("prompt parent"))
        .expect("create project config dir");
    std::fs::write(&project_prompt, "  \n").expect("write blank project prompt");
    let global_prompt = rayu_home.path().join("swarm-prompt.md");
    std::fs::write(&global_prompt, "global routing").expect("write global prompt");

    let path = ensure_swarm_prompt_edit_path(project.path().to_str(), rayu_home.path())
        .expect("resolve prompt path");
    assert_eq!(path, global_prompt);
}

#[test]
fn swarm_prompt_edit_path_materializes_builtin_default_globally() {
    let project = tempfile::tempdir().expect("project tempdir");
    let rayu_home = tempfile::tempdir().expect("rayu tempdir");

    let path = ensure_swarm_prompt_edit_path(project.path().to_str(), rayu_home.path())
        .expect("create editable prompt");
    assert_eq!(path, rayu_home.path().join("swarm-prompt.md"));
    let content = std::fs::read_to_string(path).expect("read created prompt");
    assert_eq!(content.trim(), crate::prompt::DEFAULT_SWARM_PROMPT.trim());
}

#[test]
fn openrouter_402_payment_required_is_non_retryable() {
    use super::is_non_retryable_auto_poke_error;
    let err = "OpenAI-compatible chat request failed\n  endpoint: \
        https://openrouter.ai/api/v1/chat/completions\n  model: openai/gpt-5.4\n  \
        auth: OPENROUTER_API_KEY\n  status: 402 Payment Required\n  response: \
        {\"error\":{\"message\":\"This request requires more credits, or fewer max_tokens. \
        You requested up to 65536 tokens, but can only afford 34424. To increase, visit \
        https://openrouter.ai/settings/credits and add more credits\",\"code\":402}}";
    assert!(is_non_retryable_auto_poke_error(err));
}

#[test]
fn transient_server_error_remains_retryable_for_auto_poke() {
    use super::is_non_retryable_auto_poke_error;
    let err = "OpenAI-compatible chat request failed\n  status: 503 Service Unavailable";
    assert!(!is_non_retryable_auto_poke_error(err));
}

#[test]
fn rejected_refresh_token_is_non_retryable_for_auto_poke() {
    assert!(super::is_non_retryable_auto_poke_error(
        "Claude OAuth refresh token was previously rejected by Anthropic and cannot be refreshed. Run `rayu login --provider claude` to mint a fresh token."
    ));
    assert!(super::is_non_retryable_auto_poke_error(
        "No Rayu credentials available: sign in with /login rayu or set RAYU_API_KEY"
    ));
    assert!(super::is_non_retryable_auto_poke_error(
        "Your Rayu session has expired (HTTP 401). Sign in again with /login rayu."
    ));
    assert!(!super::is_non_retryable_auto_poke_error(
        "Claude token refresh failed: 503 Service Unavailable"
    ));
    assert!(!super::is_non_retryable_auto_poke_error(
        "Could not renew your Rayu session temporarily (HTTP 503). Your login is still saved — retrying shortly."
    ));
}

#[test]
fn openai_usage_limit_reached_is_non_retryable() {
    use super::is_non_retryable_auto_poke_error;
    assert!(is_non_retryable_auto_poke_error(
        "usage_limit_reached: The usage limit has been reached"
    ));
    assert!(is_non_retryable_auto_poke_error(
        "Rate limited: The usage limit has been reached. Plan: team. \
         Resets in 30d 4h 29m (2026-08-21 04:31 UTC)."
    ));
}

#[test]
fn volcengine_ark_unsupported_model_is_fatal_model_endpoint_error() {
    use super::{is_fatal_model_endpoint_error, is_non_retryable_auto_poke_error};
    let err = "OpenAI-compatible chat request failed\n  endpoint: \
        https://ark.cn-beijing.volces.com/api/coding/v3/chat/completions\n  model: \
        volcengine:ark-code-latest\n  auth: ARK_API_KEY\n  status: 404 Not Found\n  response: \
        {\"error\":{\"code\":\"UnsupportedModel\",\"message\":\"The requested model does not \
        support the coding plan feature.\"}}";
    // It is both a fatal model/endpoint error (fail fast, no retries) and a
    // non-retryable auto-poke error (don't keep poking).
    assert!(is_fatal_model_endpoint_error(err));
    assert!(is_non_retryable_auto_poke_error(err));
}

#[test]
fn transient_5xx_is_not_a_fatal_model_endpoint_error() {
    use super::is_fatal_model_endpoint_error;
    let err = "OpenAI-compatible chat request failed\n  status: 503 Service Unavailable";
    assert!(!is_fatal_model_endpoint_error(err));
}

#[test]
fn model_not_found_is_fatal_model_endpoint_error() {
    use super::is_fatal_model_endpoint_error;
    let err = "chat request failed: 404 model_not_found: The model `gpt-foo` does not exist";
    assert!(is_fatal_model_endpoint_error(err));
}

/// Behavioral tests for `/colors`, driven through the real `App` so they cover
/// what a user actually types: dispatch, message text, config persistence, and
/// error handling.
///
/// These use an isolated `RAYU_HOME` (`create_test_app` sets one) so they write
/// to a throwaway config rather than the developer's real one.
mod colors {
    use crate::tui::app::commands_dispatch::dispatch_local_command;
    use crate::tui::app::tests::{create_test_app, ensure_test_rayu_home_if_unset};

    /// These tests write the config file and mutate the process-global palette,
    /// so they must serialize against *every* test touching shared config or
    /// env state, not merely against each other. A module-private lock would
    /// still let them swap the config out from under another module's test
    /// mid-assertion, which is the race class that makes unrelated provider and
    /// header tests fail intermittently.
    fn lock_shared_state() -> std::sync::MutexGuard<'static, ()> {
        crate::storage::lock_test_env()
    }

    /// Take the shared lock and leave the config and palette clean afterwards,
    /// even if the test body panics.
    fn with_clean_config(body: impl FnOnce()) {
        struct Restore;
        impl Drop for Restore {
            fn drop(&mut self) {
                let mut config = crate::config::Config::load();
                config.display.colors.clear();
                config.display.khmer_font.clear();
                let _ = config.save();
                rayucode_tui_style::set_palette(rayucode_tui_style::Palette::default());
            }
        }
        let _lock = lock_shared_state();
        // First of all, or this would rewrite the developer's own config.
        ensure_test_rayu_home_if_unset();
        let _restore = Restore;
        {
            let mut config = crate::config::Config::load();
            config.display.colors.clear();
            config.display.khmer_font.clear();
            let _ = config.save();
        }
        body();
    }

    /// Text of the last message the app pushed, whatever its role.
    fn last_message(app: &crate::tui::app::App) -> String {
        app.display_messages
            .last()
            .map(|message| message.content.clone())
            .unwrap_or_default()
    }

    #[test]
    fn theme_picker_previews_cancels_and_persists_on_enter() {
        use crossterm::event::{KeyCode, KeyModifiers};
        use rayucode_tui_style::{
            ThemeMode, ThemePreset, set_theme_mode, set_theme_preset, theme_mode, theme_preset,
        };

        let name = "RAYU_THEME_PICKER_TEST";
        if std::env::var_os(name).is_none() {
            let home = tempfile::tempdir().unwrap();
            let result = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "theme_picker_previews_cancels_and_persists_on_enter",
                    "--test-threads=1",
                ])
                .env(name, "1")
                .env("RAYU_HOME", home.path())
                .env_remove("RAYU_THEME")
                .output()
                .unwrap();
            assert!(
                result.status.success(),
                "{}{}",
                String::from_utf8_lossy(&result.stdout),
                String::from_utf8_lossy(&result.stderr)
            );
            return;
        }

        let mut app = create_test_app();
        crate::config::Config::set_display_theme("auto").unwrap();
        set_theme_preset(ThemePreset::Auto);
        set_theme_mode(ThemeMode::Light);
        app.set_input_for_test("Keep 界 e\u{301}");
        assert!(dispatch_local_command(&mut app, "/theme"));
        app.handle_key(KeyCode::Up, KeyModifiers::NONE).unwrap();
        assert_eq!(theme_preset(), ThemePreset::LightAnsi);
        assert_eq!(crate::config::Config::load().display.theme, "auto");

        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(20, 6)).unwrap();
        terminal
            .draw(|frame| crate::tui::ui::draw(frame, &app))
            .unwrap();
        let text: String = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        assert!(text.contains("light-ansi"));
        assert!(text.contains("Keep"));
        app.handle_key(KeyCode::Esc, KeyModifiers::NONE).unwrap();
        assert_eq!(
            (theme_preset(), theme_mode()),
            (ThemePreset::Auto, ThemeMode::Light)
        );
        assert_eq!(app.input(), "Keep 界 e\u{301}");

        assert!(dispatch_local_command(&mut app, "/theme"));
        app.handle_key(KeyCode::Up, KeyModifiers::NONE).unwrap();
        app.handle_key(KeyCode::Enter, KeyModifiers::NONE).unwrap();
        assert!(app.theme_picker.is_none());
        assert_eq!(crate::config::Config::load().display.theme, "light-ansi");
        assert!(dispatch_local_command(&mut app, "/theme list"));
        assert!(last_message(&app).contains("Active TUI theme: light-ansi"));
        assert!(dispatch_local_command(&mut app, "/theme dark"));
        assert_eq!(crate::config::Config::load().display.theme, "dark");
    }

    #[test]
    fn font_picker_shows_all_letters_and_saves_the_chosen_ones() {
        use crate::tui::khmer_text::{has_khmer, own_style};
        use crossterm::event::{KeyCode, KeyModifiers};

        with_clean_config(|| {
            let mut app = create_test_app();
            crate::config::Config::set_display_khmer_font("terminal").unwrap();
            let screen = |app: &crate::tui::app::App, width: u16| {
                let backend = ratatui::backend::TestBackend::new(width, 28);
                let mut terminal = ratatui::Terminal::new(backend).unwrap();
                terminal
                    .draw(|frame| crate::tui::ui::draw(frame, app))
                    .unwrap();
                let buffer = terminal.backend().buffer().clone();
                let rows = buffer.content.chunks(width.into());
                rows.map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
                    .collect::<Vec<_>>()
            };
            let pieces = |row: &str| -> String {
                let piece = |ch: &char| ('\u{f2000}'..'\u{fffff}').contains(ch);
                row.chars().filter(piece).collect()
            };
            app.set_input_for_test("keep this");

            assert!(dispatch_local_command(&mut app, "/config-font"));
            for width in [100, 40] {
                let rows = screen(&app, width);
                let sample = |name: &str| {
                    let row = rows.iter().position(|row| row.contains(name)).unwrap();
                    &rows[row + usize::from(width == 40)]
                };
                assert_eq!(pieces(sample("Like Khmer OS")).chars().count(), 18);
                assert!(has_khmer(sample("Your terminal's letters")), "{rows:#?}");
                let selected = rows.iter().find(|row| row.contains('❯')).unwrap();
                assert!(
                    selected.contains("Your terminal's letters"),
                    "the saved one"
                );
            }

            // The screen follows the selection; cancelling changes nothing.
            let saved = || crate::config::Config::load().display.khmer_font;
            for style in [Some(2), None, Some(2)] {
                app.handle_key(KeyCode::Up, KeyModifiers::NONE).unwrap();
                assert_eq!(own_style(), style);
            }
            app.handle_key(KeyCode::Esc, KeyModifiers::NONE).unwrap();
            assert!(app.khmer_font.picker().is_none());
            assert_eq!((own_style(), saved().as_str()), (None, "terminal"));

            for (key, id, style) in [
                (KeyCode::Down, "siemreap", Some(2)),
                (KeyCode::Up, "terminal", None),
            ] {
                assert!(dispatch_local_command(&mut app, "/config-font"));
                app.handle_key(key, KeyModifiers::NONE).unwrap();
                app.handle_key(KeyCode::Enter, KeyModifiers::NONE).unwrap();
                assert!(app.khmer_font.picker().is_none());
                assert_eq!((own_style(), saved().as_str()), (style, id));
                assert!(last_message(&app).starts_with("Khmer now has"));
                let rows = screen(&app, 100).concat();
                assert!(pieces(&rows).is_empty() && !has_khmer(&rows), "no samples");
            }
            assert_eq!(app.input(), "keep this");

            // With the mouse: select, look at it, save.
            use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
            assert!(dispatch_local_command(&mut app, "/config-font"));
            let rows = screen(&app, 100);
            let row = rows.iter().position(|row| row.contains("Like Khmer OS"));
            let click = |app: &mut crate::tui::app::App| {
                app.handle_mouse_event(MouseEvent {
                    kind: MouseEventKind::Down(MouseButton::Left),
                    column: 5,
                    row: row.unwrap() as u16,
                    modifiers: KeyModifiers::NONE,
                });
            };
            click(&mut app);
            assert_eq!((own_style(), saved().as_str()), (Some(2), "terminal"));
            click(&mut app);
            assert_eq!(saved(), "siemreap");
            assert!(app.khmer_font.picker().is_none());
        });
    }

    #[test]
    fn typing_khmer_points_at_the_font_command_until_the_user_has_chosen() {
        with_clean_config(|| {
            let mut app = create_test_app();
            let tip = |app: &crate::tui::app::App| {
                crate::tui::TuiState::status_notice(app)
                    .is_some_and(|notice| notice.contains("/config-font"))
            };
            app.set_input_for_test("hello");
            assert!(!app.poll_khmer_font() && !tip(&app));
            app.set_input_for_test("សួស្ដី");
            assert!(app.poll_khmer_font() && tip(&app));

            crate::config::Config::set_display_khmer_font("terminal").unwrap();
            let mut app = create_test_app();
            app.set_input_for_test("សួស្ដី");
            assert!(!app.poll_khmer_font() && !tip(&app));
        });
    }

    #[test]
    fn colors_lists_every_role_with_its_hex_value() {
        let mut app = create_test_app();
        assert!(
            dispatch_local_command(&mut app, "/colors"),
            "/colors should be claimed by the shared dispatch table"
        );
        let output = last_message(&app);
        for role in rayucode_tui_style::ALL_ROLES.iter().copied() {
            assert!(
                output.contains(role.key()),
                "listing should mention {}: {output}",
                role.key()
            );
        }
        assert!(
            output.contains("#38bdf8"),
            "listing should show hex values: {output}"
        );
    }

    #[test]
    fn colors_harmony_reports_a_score_and_named_criteria() {
        let mut app = create_test_app();
        assert!(dispatch_local_command(&mut app, "/colors harmony"));
        let output = last_message(&app);
        assert!(
            output.contains("/100"),
            "harmony should report a score: {output}"
        );
        for criterion in [
            "readability",
            "distinctness",
            "hue harmony",
            "chroma coherence",
            "colorblind safety",
        ] {
            assert!(
                output.contains(criterion),
                "harmony should report {criterion}: {output}"
            );
        }
    }

    #[test]
    fn setting_a_role_persists_it_and_reports_the_new_score() {
        with_clean_config(|| {
            let mut app = create_test_app();
            assert!(dispatch_local_command(&mut app, "/colors error #1050f0"));
            let output = last_message(&app);
            assert!(
                output.contains("#1050f0"),
                "should confirm the new value: {output}"
            );
            assert!(
                output.contains("/100"),
                "should report the resulting harmony: {output}"
            );

            let saved = crate::config::Config::load();
            assert_eq!(
                saved.display.colors.get("error").map(String::as_str),
                Some("#1050f0"),
                "the role should be saved to config"
            );

            // And the live palette must reflect it without a restart.
            assert!(
                rayucode_tui_style::palette().is_overridden(rayucode_tui_style::Role::Error),
                "the running palette should pick the change up immediately"
            );

            assert!(dispatch_local_command(&mut app, "/colors reset"));
            assert!(
                crate::config::Config::load().display.colors.is_empty(),
                "reset should clear the configured colors"
            );
        });
    }

    #[test]
    fn generate_writes_a_complete_palette_and_scores_it() {
        with_clean_config(|| {
            let mut app = create_test_app();
            assert!(dispatch_local_command(&mut app, "/colors generate #8ab4f8"));
            let output = last_message(&app);
            assert!(
                output.contains("/100"),
                "generate should report the harmony score: {output}"
            );

            let saved = crate::config::Config::load();
            assert_eq!(
                saved.display.colors.len(),
                rayucode_tui_style::ALL_ROLES.len(),
                "generate should write every role"
            );
            for role in rayucode_tui_style::ALL_ROLES.iter().copied() {
                let value = saved
                    .display
                    .colors
                    .get(role.key())
                    .unwrap_or_else(|| panic!("generate should write {}", role.key()));
                assert!(
                    rayucode_tui_style::palette::parse_hex(value).is_some(),
                    "{} should be a valid hex color, got {value}",
                    role.key()
                );
            }

            assert!(dispatch_local_command(&mut app, "/colors reset"));
        });
    }

    #[test]
    fn bad_input_is_rejected_without_touching_the_config() {
        with_clean_config(|| {
            let mut app = create_test_app();
            for (input, expected) in [
                ("/colors bogus-role #ffffff", "Unknown color role"),
                ("/colors error not-a-color", "Invalid color"),
                ("/colors generate nope", "Invalid seed color"),
                ("/colors error", "Missing color value"),
            ] {
                assert!(dispatch_local_command(&mut app, input), "{input}");
                let output = last_message(&app);
                assert!(
                    output.contains(expected),
                    "{input} should report '{expected}', got: {output}"
                );
            }
            assert!(
                crate::config::Config::load().display.colors.is_empty(),
                "rejected input must not write anything"
            );
        });
    }

    #[test]
    fn unrelated_commands_are_not_swallowed() {
        // `/colors` shares a prefix with nothing today, but a future `/color*`
        // command must not be silently captured by this handler.
        let mut app = create_test_app();
        assert!(
            !dispatch_local_command(&mut app, "/colorscheme dracula"),
            "/colorscheme must not be claimed by /colors"
        );
    }
}

#[test]
fn cache_extend_saves_preference_and_reset_survives_reload() {
    let _guard = crate::storage::lock_test_env();
    let temp = tempfile::tempdir().unwrap();
    let previous = std::env::var_os("RAYU_HOME");
    struct Restore(Option<std::ffi::OsString>);
    impl Drop for Restore {
        fn drop(&mut self) {
            match &self.0 {
                Some(value) => crate::env::set_var("RAYU_HOME", value),
                None => crate::env::remove_var("RAYU_HOME"),
            }
            crate::config::Config::invalidate_cache();
        }
    }
    let _restore = Restore(previous);
    crate::env::set_var("RAYU_HOME", temp.path());
    crate::config::Config::invalidate_cache();
    let mut app = crate::tui::app::tests::create_test_app();
    for (command, expected) in [
        ("/cache 5m", false),
        ("/cache extend", true),
        ("/cache extend", true),
        ("/cache 5m", false),
    ] {
        assert!(crate::tui::app::commands_dispatch::dispatch_local_command(
            &mut app, command
        ));
        crate::config::Config::invalidate_cache();
        assert_eq!(
            crate::config::Config::load()
                .provider
                .anthropic_cache_ttl_1h,
            expected
        );
        assert!(
            app.display_messages
                .last()
                .unwrap()
                .content
                .contains("Saved Anthropic cache TTL")
        );
    }
    let path = crate::config::Config::path().unwrap();
    std::fs::write(&path, "[broken").unwrap();
    assert!(crate::tui::app::commands_dispatch::dispatch_local_command(
        &mut app,
        "/cache extend"
    ));
    assert!(
        app.display_messages
            .last()
            .unwrap()
            .content
            .contains("Could not save cache preference")
    );
    assert_eq!(std::fs::read_to_string(path).unwrap(), "[broken");
}
