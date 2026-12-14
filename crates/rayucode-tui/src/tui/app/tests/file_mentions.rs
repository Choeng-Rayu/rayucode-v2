fn create_file_mention_test_workspace() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    std::fs::create_dir_all(root.join("src/cli")).unwrap();
    std::fs::create_dir_all(root.join("docs/guides")).unwrap();
    std::fs::create_dir_all(root.join("empty_folder")).unwrap();
    std::fs::create_dir_all(root.join("my notes")).unwrap();
    std::fs::create_dir_all(root.join("target/debug")).unwrap();
    std::fs::write(root.join("Cargo.toml"), "[package]\nname = \"demo\"\n").unwrap();
    std::fs::write(root.join("README.md"), "# Demo\n").unwrap();
    std::fs::write(root.join("src/main.rs"), "fn main() {}\n").unwrap();
    std::fs::write(root.join("src/cli/login.rs"), "// login\n").unwrap();
    std::fs::write(root.join("docs/guides/auth.md"), "# Auth\n").unwrap();
    std::fs::write(root.join("my notes/plan 1.md"), "# Plan\n").unwrap();
    std::fs::write(root.join("target/debug/out.bin"), "bin").unwrap();
    dir
}

#[test]
fn at_mention_lists_files_and_folders_and_accepts_in_place_without_clobbering_prompt() {
    let ws = create_file_mention_test_workspace();
    let mut app = create_test_app();
    app.session.working_dir = Some(ws.path().display().to_string());

    // Bare `@` mid-sentence opens both folders and files.
    app.set_input_for_test("Please inspect @");
    let suggestions = app.command_suggestions();
    assert!(
        suggestions
            .iter()
            .any(|(s, d)| s == "@src/" && *d == "Folder"),
        "expected @src/ folder in suggestions: {suggestions:?}"
    );
    assert!(
        suggestions
            .iter()
            .any(|(s, d)| s == "@empty_folder/" && *d == "Folder"),
        "expected @empty_folder/ in suggestions: {suggestions:?}"
    );
    assert!(
        suggestions
            .iter()
            .any(|(s, d)| s == "@Cargo.toml" && *d == "File"),
        "expected @Cargo.toml file in suggestions: {suggestions:?}"
    );

    // Narrow query and accept via Enter — replaces ONLY `@lo`, preserves prefix & suffix.
    app.input = "Compare @lo with main".to_string();
    app.cursor_pos = "Compare @lo".len();
    let narrowed = app.command_suggestions();
    assert_eq!(narrowed[0], ("@src/cli/login.rs".to_string(), "File"));

    app.handle_key(KeyCode::Enter, KeyModifiers::NONE)
        .expect("accept @ mention with Enter");
    assert_eq!(app.input(), "Compare @src/cli/login.rs with main");
    assert_eq!(app.cursor_pos, "Compare @src/cli/login.rs ".len());
    assert!(
        app.command_suggestions().is_empty(),
        "cursor moved past whitespace, closing @ popup"
    );
    assert!(
        !app.pending_turn,
        "Enter accepted suggestion instead of sending"
    );
}

#[test]
fn at_mention_folder_enter_tags_with_space_and_tab_drills_into_folder() {
    let ws = create_file_mention_test_workspace();
    let mut app = create_test_app();
    app.session.working_dir = Some(ws.path().display().to_string());

    // Enter on a folder inserts `@docs/ ` (tagged directly into the prompt).
    app.set_input_for_test("Review @doc");
    app.handle_key(KeyCode::Enter, KeyModifiers::NONE)
        .expect("accept folder with Enter");
    assert_eq!(app.input(), "Review @docs/ ");
    assert_eq!(app.cursor_pos, "Review @docs/ ".len());
    assert!(app.command_suggestions().is_empty());

    // Tab on a folder inserts `@docs/` (no trailing space) so user can drill into children.
    app.set_input_for_test("Review @doc");
    assert!(app.autocomplete());
    assert_eq!(app.input(), "Review @docs/");
    assert_eq!(app.cursor_pos, "Review @docs/".len());
    let children = app.command_suggestions();
    assert!(
        children
            .iter()
            .any(|(s, d)| s == "@docs/guides/" && *d == "Folder"),
        "expected child folder inside @docs/: {children:?}"
    );
    assert!(
        children
            .iter()
            .any(|(s, d)| s == "@docs/guides/auth.md" && *d == "File"),
        "expected nested file inside @docs/: {children:?}"
    );

    // Pressing Down selects the first child, then Enter tags it cleanly.
    app.handle_key(KeyCode::Down, KeyModifiers::NONE)
        .expect("move down to child");
    app.handle_key(KeyCode::Enter, KeyModifiers::NONE)
        .expect("accept child");
    assert!(
        app.input().starts_with("Review @docs/guides/"),
        "unexpected input after child accept: {}",
        app.input()
    );
}

#[test]
fn at_mention_supports_multiple_tags_spaces_and_submits_exact_mention_on_enter() {
    let ws = create_file_mention_test_workspace();
    let mut app = create_test_app();
    app.session.working_dir = Some(ws.path().display().to_string());

    // Tag file with spaces (`my notes/plan 1.md`) via quoted mention output.
    app.set_input_for_test("Compare @src/main.rs and @plan");
    let suggestions = app.command_suggestions();
    assert_eq!(
        suggestions[0],
        ("@\"my notes/plan 1.md\"".to_string(), "File")
    );
    app.handle_key(KeyCode::Enter, KeyModifiers::NONE)
        .expect("accept quoted mention");
    assert_eq!(
        app.input(),
        "Compare @src/main.rs and @\"my notes/plan 1.md\" "
    );

    // Pressing Enter when the user already typed the exact file mention submits directly.
    app.set_input_for_test("Check @Cargo.toml");
    assert_eq!(app.command_suggestions()[0].0, "@Cargo.toml");
    app.handle_key(KeyCode::Enter, KeyModifiers::NONE)
        .expect("submit exact mention");
    assert!(
        app.pending_turn,
        "Enter on already-exact @Cargo.toml must submit the prompt"
    );
    assert!(
        app.display_messages()
            .iter()
            .any(|m| m.role == "user" && m.content == "Check @Cargo.toml")
    );
}

#[test]
fn at_mention_escape_dismisses_popup_without_clearing_draft() {
    let ws = create_file_mention_test_workspace();
    let mut app = create_test_app();
    app.session.working_dir = Some(ws.path().display().to_string());

    app.set_input_for_test("Explain @src");
    assert!(!app.command_suggestions().is_empty());

    // First Esc dismisses only the @ popup while keeping the draft intact.
    app.handle_key(KeyCode::Esc, KeyModifiers::NONE)
        .expect("dismiss @ popup");
    assert_eq!(app.input(), "Explain @src");
    assert!(app.command_suggestions().is_empty());

    // Explicit Tab re-opens / completes even after Esc dismissal.
    assert!(app.autocomplete());
    assert_eq!(app.input(), "Explain @src/");

    // Editing input after Esc also clears dismissal.
    app.handle_key(KeyCode::Esc, KeyModifiers::NONE)
        .expect("dismiss @ popup again");
    assert!(app.command_suggestions().is_empty());
    app.handle_key(KeyCode::Char('m'), KeyModifiers::NONE)
        .expect("type filter char");
    assert!(
        app.command_suggestions()
            .iter()
            .any(|(s, _)| s == "@src/main.rs")
    );
}

#[test]
fn at_mention_works_with_slash_commands_processing_spinner_and_respects_pending_and_ssh_guards() {
    let ws = create_file_mention_test_workspace();
    let mut app = create_test_app();
    app.session.working_dir = Some(ws.path().display().to_string());

    // Works after slash commands like `/review @src/main`.
    app.set_input_for_test("/review @main");
    let review_suggestions = app.command_suggestions();
    assert_eq!(review_suggestions[0], ("@src/main.rs".to_string(), "File"));

    // Works while a turn is processing and causes the spinner fast path to yield.
    app.is_processing = true;
    app.status = ProcessingStatus::Streaming;
    app.processing_started = Some(Instant::now());
    app.set_input_for_test("Also check @src");
    assert!(!app.command_suggestions().is_empty());
    assert!(
        super::run_shell::status_spinner_only_symbol(&app).is_none(),
        "one-cell spinner fast path must yield while @ mention overlay is visible"
    );
    app.is_processing = false;

    // Moving cursor between two @ mentions in one frame invalidates the memo cleanly.
    app.input = "Diff @Cargo and @README".to_string();
    app.cursor_pos = "Diff @Cargo".len();
    let first = app.command_suggestions();
    assert_eq!(first[0].0, "@Cargo.toml");
    app.cursor_pos = app.input.len();
    let second = app.command_suggestions();
    assert_eq!(second[0].0, "@README.md");

    // Suppressed while an interactive login prompt is pending (issue #496).
    app.pending_login = Some(PendingLogin::RayuCallback);
    app.set_input_for_test("@src");
    assert!(app.command_suggestions().is_empty());
    app.pending_login = None;

    // Email addresses and OpenRouter model pins never trigger @ file mentions.
    app.set_input_for_test("email alice@example.com");
    assert!(app.command_suggestions().is_empty());
}

#[test]
fn at_mention_renders_overlay_and_preserves_cursor_geometry() {
    let _render_lock = scroll_render_test_lock();
    let ws = create_file_mention_test_workspace();
    let mut app = create_test_app();
    app.session.working_dir = Some(ws.path().display().to_string());
    app.set_input_for_test("Check @src/main.rs and @doc");

    let backend = ratatui::backend::TestBackend::new(90, 28);
    let mut terminal = ratatui::Terminal::new(backend).unwrap();
    let rendered = render_and_snap(&app, &mut terminal);
    assert!(
        rendered.contains("@docs/") && rendered.contains("Folder"),
        "expected @docs/ Folder suggestion in rendered overlay:\n{rendered}"
    );
    assert!(
        rendered.contains("Check @src/main.rs and @doc"),
        "expected composer text with @ mentions intact:\n{rendered}"
    );
}

include!("tui_rich_display_tests.rs");
include!("working_tips_and_selection_tests.rs");
