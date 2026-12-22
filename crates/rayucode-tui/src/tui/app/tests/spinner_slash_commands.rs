#[test]
fn slash_palette_remains_navigable_while_streaming_spinner_is_active() {
    let mut app = create_test_app();
    app.is_processing = true;
    app.status = ProcessingStatus::Streaming;
    app.processing_started = Some(Instant::now());
    app.input = "/".to_string();
    app.cursor_pos = app.input.len();

    let suggestions = app.command_suggestions();
    assert!(suggestions.len() > 1, "slash palette should be open");
    assert!(
        super::run_shell::status_spinner_only_symbol(&app).is_none(),
        "the one-cell spinner fast path must yield to the slash palette overlay"
    );

    app.handle_key(KeyCode::Down, KeyModifiers::empty())
        .expect("navigate slash suggestions");
    assert_eq!(app.command_suggestion_selected, 1);

    app.handle_key(KeyCode::Enter, KeyModifiers::empty())
        .expect("accept slash suggestion");
    assert_ne!(app.input, "/");
    assert!(app.input.starts_with('/'));
    assert!(!app.cancel_requested, "palette input must not interrupt the turn");
}

/// Clicking a row of the `/` palette picks that command, exactly like moving
/// the selection to it and pressing Enter; clicks outside the palette (and
/// after it closes) do nothing to the composer.
#[test]
fn slash_palette_rows_are_clickable_with_the_mouse() {
    let mut app = create_test_app();
    app.input = "/".to_string();
    app.cursor_pos = app.input.len();
    let suggestions = app.command_suggestions();
    assert!(suggestions.len() > 2, "slash palette should be open");

    let mut terminal =
        ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 30)).unwrap();
    terminal
        .draw(|frame| crate::tui::ui::draw(frame, &app))
        .unwrap();

    // Find the screen row showing the third suggestion.
    let target = 2usize;
    let (column, row) = (0..30u16)
        .flat_map(|row| (0..100u16).map(move |column| (column, row)))
        .find(|&(column, row)| {
            crate::tui::ui::command_suggestion_index_at(column, row) == Some(target)
        })
        .expect("third palette row is on screen and clickable");

    app.handle_mouse_event(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column,
        row,
        modifiers: KeyModifiers::NONE,
    });
    assert_eq!(app.input, suggestions[target].0, "click picks the clicked command");

    // Once the composer no longer shows the palette, a new frame clears the
    // clickable area.
    app.input = "hello".to_string();
    app.cursor_pos = app.input.len();
    terminal
        .draw(|frame| crate::tui::ui::draw(frame, &app))
        .unwrap();
    assert_eq!(crate::tui::ui::command_suggestion_index_at(column, row), None);
}

/// `/peers` lists connected sessions and workers (marking this one) and says
/// how messages from unrelated sessions are handled.
#[test]
fn peers_command_lists_connected_sessions_and_incoming_policy() {
    let mut app = create_test_app();
    let me = super::commands::active_session_id(&app);
    app.remote_swarm_members = serde_json::from_value(serde_json::json!([
        {"session_id": me, "friendly_name": "lobster", "status": "running", "role": "coordinator"},
        {"session_id": "session_worker_1", "friendly_name": "otter", "status": "ready",
         "role": "agent", "is_headless": true, "task_label": "write tests"}
    ]))
    .expect("members");
    super::commands::show_peers(&mut app);
    let text = &app.display_messages().last().expect("peers message").content;
    assert!(text.contains("**lobster** (you)"), "{text}");
    assert!(text.contains("**otter** · worker · agent · ready · write tests"), "{text}");
    assert!(text.contains("Messages from unrelated sessions: **allow**"), "{text}");
}
