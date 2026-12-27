#[test]
fn test_working_tip_renders_under_working_status_and_hides_when_idle_or_tiny() {
    let _lock = scroll_render_test_lock();
    let mut app = create_test_app();
    app.diagram_mode = crate::config::DiagramDisplayMode::None;
    app.diagram_pane_enabled = false;
    app.visible_turn_started = Some(std::time::Instant::now() - std::time::Duration::from_secs(5));
    app.is_processing = true;
    app.status = ProcessingStatus::Thinking(std::time::Instant::now());
    app.display_messages = vec![DisplayMessage::user("build the feature")];
    app.bump_display_messages_version();

    for (width, height) in [(24u16, 12u16), (48, 16), (80, 24), (120, 32)] {
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, height)).unwrap();
        let snap = render_and_snap(&app, &mut terminal);
        let status = crate::tui::ui::last_status_area().expect("status area");
        assert_eq!(
            status.height, 1,
            "status row stays 1 line at {width}x{height}"
        );
        let lines: Vec<&str> = snap.lines().collect();
        let status_row = lines.get(usize::from(status.y)).copied().unwrap_or("");
        let tip_row = lines.get(usize::from(status.y + 1)).copied().unwrap_or("");
        assert!(
            status_row.contains("Rayu") || (width < 32 && status_row.contains("Ra ")),
            "expected Rayu working status on row {} at {width}x{height}:\n{snap}",
            status.y
        );
        assert!(
            tip_row.contains("└ Tip:"),
            "expected working tip directly below status on row {} at {width}x{height}:\n{snap}",
            status.y + 1
        );
        assert!(
            unicode_width::UnicodeWidthStr::width(tip_row.trim_end()) <= usize::from(width),
            "tip row must fit terminal width {width}: {tip_row:?}"
        );
    }

    // Tiny terminal omits the tip row so transcript and input remain usable.
    let mut tiny = ratatui::Terminal::new(ratatui::backend::TestBackend::new(20, 6)).unwrap();
    let tiny_snap = render_and_snap(&app, &mut tiny);
    assert!(
        !tiny_snap.contains("└ Tip:"),
        "tiny screen should suppress working tip:\n{tiny_snap}"
    );

    // Completing the turn removes the working tip row cleanly.
    app.finish_turn_footer(crate::tui::TurnFooterOutcome::Completed);
    app.is_processing = false;
    app.status = ProcessingStatus::Idle;
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
    let done_snap = render_and_snap(&app, &mut terminal);
    assert!(
        !done_snap.contains("└ Tip:"),
        "completed turn must hide working tip:\n{done_snap}"
    );
}

#[test]
fn test_tasks_display_and_status_chrome_are_drag_selectable_and_copyable() {
    let _env_guard = crate::storage::lock_test_env();
    let _lock = scroll_render_test_lock();
    let _pin = PinTodosEnvGuard::enable();

    let mut app = create_test_app();
    app.diagram_mode = crate::config::DiagramDisplayMode::None;
    app.diagram_pane_enabled = false;
    app.visible_turn_started = Some(std::time::Instant::now() - std::time::Duration::from_secs(8));
    app.is_processing = true;
    app.status = ProcessingStatus::Streaming;
    app.set_status_notice("Deploy check ready");
    app.pinned_todos_payload = Some(
        serde_json::json!({
            "todos": [
                {"id": "t1", "content": "Wire selectable task rows", "status": "in_progress", "priority": "high"},
                {"id": "t2", "content": "Verify status copy drag", "status": "pending", "priority": "medium"}
            ]
        })
        .to_string(),
    );
    app.display_messages = vec![
        DisplayMessage::user("run checks"),
        DisplayMessage::assistant("Working through the checklist."),
    ];
    app.bump_display_messages_version();

    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 30)).unwrap();
    let snap = render_and_snap(&app, &mut terminal);
    let buf = terminal.backend().buffer().clone();

    let find_text = |needle: &str| -> (u16, u16) {
        for y in 0..buf.area.height {
            let row_str: String = (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect();
            if let Some(byte_col) = row_str.find(needle) {
                let col = unicode_width::UnicodeWidthStr::width(&row_str[..byte_col]) as u16;
                return (col, y);
            }
        }
        panic!("expected {needle:?} in rendered frame:\n{snap}");
    };

    // 1. Drag-select inside the pinned task row -> copies exact task substring and highlights cells.
    let (task_col, task_row) = find_text("Wire selectable task rows");
    let end_col = task_col + "Wire selectable".len() as u16;
    let mut copied = String::new();
    app.handle_copy_selection_mouse_with(
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: task_col,
            row: task_row,
            modifiers: KeyModifiers::NONE,
        },
        |_| true,
    );
    app.handle_copy_selection_mouse_with(
        MouseEvent {
            kind: MouseEventKind::Drag(MouseButton::Left),
            column: end_col,
            row: task_row,
            modifiers: KeyModifiers::NONE,
        },
        |_| true,
    );
    app.handle_copy_selection_mouse_with(
        MouseEvent {
            kind: MouseEventKind::Up(MouseButton::Left),
            column: end_col,
            row: task_row,
            modifiers: KeyModifiers::NONE,
        },
        |text| {
            copied = text.to_string();
            true
        },
    );
    assert_eq!(
        copied, "Wire selectable",
        "task row drag must copy exact slice"
    );
    assert_eq!(
        app.current_copy_selection_pane(),
        Some(crate::tui::CopySelectionPane::Status)
    );

    // Re-render while preserved highlight is active and confirm selected task cells are tinted.
    render_and_snap(&app, &mut terminal);
    let highlighted_buf = terminal.backend().buffer().clone();
    assert!(
        matches!(
            highlighted_buf[(task_col, task_row)].bg,
            ratatui::style::Color::Rgb(..)
        ),
        "selected task cells must carry copy-selection highlight background"
    );

    // 2. Drag from working status row down through the tip row into the pinned task row.
    let status_area = crate::tui::ui::last_status_area().expect("status area");
    let (tip_col, tip_row) = find_text("Tip:");
    assert_eq!(tip_row, status_area.y + 1);

    let mut multi_copied = String::new();
    app.handle_copy_selection_mouse_with(
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: status_area.x,
            row: status_area.y,
            modifiers: KeyModifiers::NONE,
        },
        |_| true,
    );
    app.handle_copy_selection_mouse_with(
        MouseEvent {
            kind: MouseEventKind::Drag(MouseButton::Left),
            column: tip_col + 12,
            row: tip_row,
            modifiers: KeyModifiers::NONE,
        },
        |_| true,
    );
    app.handle_copy_selection_mouse_with(
        MouseEvent {
            kind: MouseEventKind::Up(MouseButton::Left),
            column: tip_col + 12,
            row: tip_row,
            modifiers: KeyModifiers::NONE,
        },
        |text| {
            multi_copied = text.to_string();
            true
        },
    );
    assert!(
        multi_copied.contains("Rayu") && multi_copied.contains("Tip:"),
        "dragging from status into tip must copy both rows, got: {multi_copied:?}"
    );

    // 3. Drag-select across the notification status row (re-set after step 2's
    //    "Copied selection" notice replaced it). A second that passed since the
    //    last frame ("1s ago") counts as flicker, and its warning would come first.
    crate::tui::ui::clear_test_render_state_for_tests();
    app.set_status_notice("Deploy check ready");
    let notice_snap = render_and_snap(&app, &mut terminal);
    let notice_buf = terminal.backend().buffer().clone();
    let mut notice_pos = None;
    for y in 0..notice_buf.area.height {
        let row_str: String = (0..notice_buf.area.width)
            .map(|x| notice_buf[(x, y)].symbol())
            .collect();
        if let Some(byte_col) = row_str.find("Deploy check ready") {
            let col = unicode_width::UnicodeWidthStr::width(&row_str[..byte_col]) as u16;
            notice_pos = Some((col, y));
            break;
        }
    }
    let (notice_col, notice_row) = notice_pos.unwrap_or_else(|| {
        panic!("expected Deploy check ready in frame:\n{notice_snap}");
    });
    let mut notice_copied = String::new();
    app.handle_copy_selection_mouse_with(
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: notice_col,
            row: notice_row,
            modifiers: KeyModifiers::NONE,
        },
        |_| true,
    );
    app.handle_copy_selection_mouse_with(
        MouseEvent {
            kind: MouseEventKind::Drag(MouseButton::Left),
            column: notice_col + "Deploy check".len() as u16,
            row: notice_row,
            modifiers: KeyModifiers::NONE,
        },
        |_| true,
    );
    app.handle_copy_selection_mouse_with(
        MouseEvent {
            kind: MouseEventKind::Up(MouseButton::Left),
            column: notice_col + "Deploy check".len() as u16,
            row: notice_row,
            modifiers: KeyModifiers::NONE,
        },
        |text| {
            notice_copied = text.to_string();
            true
        },
    );
    assert_eq!(notice_copied, "Deploy check");

    // 4. Plain click on the pinned todo "Task details" control still expands tasks.
    let more_area =
        crate::tui::ui::viewport::pinned_todo_more_area().expect("pinned todo toggle area");
    app.pinned_todos_expanded = false;
    app.handle_mouse_event(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: more_area.x + 2,
        row: more_area.y,
        modifiers: KeyModifiers::NONE,
    });
    assert!(
        app.pinned_todos_expanded,
        "clicking Task details control must still toggle expansion"
    );
}

#[test]
fn test_real_down_up_click_opens_wrapped_mentions_file_urls_session_names_and_transcript_links() {
    let _lock = scroll_render_test_lock();
    crate::tui::ui_file_links::clear_path_exists_cache();

    let tmp = tempfile::tempdir().expect("tempdir");
    let nested_dir = tmp
        .path()
        .join("crates/very_long_workspace_module_name/src/nested_handlers");
    std::fs::create_dir_all(&nested_dir).unwrap();
    let target_rel = "crates/very_long_workspace_module_name/src/nested_handlers/service_core.rs";
    let target_abs = tmp.path().join(target_rel);
    let mut body = String::new();
    for line_no in 1..=35 {
        body.push_str(&format!(
            "pub fn handler_step_{line_no}() -> usize {{ {line_no} }}\n"
        ));
    }
    std::fs::write(&target_abs, &body).unwrap();
    let file_url = format!("file://{}#L22-L26", target_abs.display());

    let mut app = create_test_app();
    app.diagram_mode = crate::config::DiagramDisplayMode::None;
    app.diagram_pane_enabled = false;
    // Start WITHOUT working_dir to also prove setting working_dir later busts caches.
    app.session.working_dir = None;
    app.display_messages = vec![
        DisplayMessage::user("locate the service handler"),
        DisplayMessage::tool(
            "read ok",
            crate::message::ToolCall {
                id: "read-svc".to_string(),
                name: "read".to_string(),
                input: serde_json::json!({"file_path": target_rel}),
                intent: None,
                thought_signature: None,
            },
        ),
        DisplayMessage::assistant(format!(
            "Wrapped long path: {target_rel}:19\n\
             Mention: @{target_rel}:14\n\
             Bare name: `service_core.rs` (line 11)\n\
             Parens: {target_rel}(9)\n\
             File URL: {file_url}\n\
             Markdown link: [`service_core.rs`]({target_rel}:16)"
        )),
    ];
    app.bump_display_messages_version();

    // Narrow 58-col terminal forces `target_rel:19` to wrap across two visual rows.
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(58, 36)).unwrap();
    let _before_wd = render_and_snap(&app, &mut terminal);

    // Now set working_dir WITHOUT bumping messages_version — cache must bust!
    app.session.working_dir = Some(tmp.path().to_string_lossy().into_owned());
    let snap = render_and_snap(&app, &mut terminal);

    let find_in_terminal =
        |term: &ratatui::Terminal<ratatui::backend::TestBackend>, needle: &str| -> (u16, u16) {
            let cur_buf = term.backend().buffer();
            for y in 0..cur_buf.area.height {
                let row_str: String = (0..cur_buf.area.width)
                    .map(|x| cur_buf[(x, y)].symbol())
                    .collect();
                if let Some(byte_col) = row_str.find(needle) {
                    let col = unicode_width::UnicodeWidthStr::width(&row_str[..byte_col]) as u16;
                    return (col, y);
                }
            }
            panic!(
                "expected {needle:?} in rendered frame:\n{}",
                buffer_to_text(term)
            );
        };

    let real_click = |app: &mut App, col: u16, row: u16, jitter: bool| {
        app.handle_mouse_event(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: col,
            row,
            modifiers: KeyModifiers::NONE,
        });
        if jitter {
            // Simulate Kitty pixel-granularity same-cell drag jitter during a plain click.
            app.handle_mouse_event(MouseEvent {
                kind: MouseEventKind::Drag(MouseButton::Left),
                column: col,
                row,
                modifiers: KeyModifiers::NONE,
            });
        }
        app.handle_mouse_event(MouseEvent {
            kind: MouseEventKind::Up(MouseButton::Left),
            column: col,
            row,
            modifiers: KeyModifiers::NONE,
        });
    };

    // 1. Wrapped long path: verify the path actually split across rows and clicking
    //    the SECOND wrapped half opens the file at line 19!
    let (wrap_tail_col, wrap_tail_row) = find_in_terminal(&terminal, "service_core.rs:19");
    let (_, wrap_head_row) = find_in_terminal(&terminal, "crates/very_long_workspace");
    assert!(
        wrap_tail_row > wrap_head_row,
        "expected long path to wrap onto a second line at width 58:\n{snap}"
    );
    real_click(&mut app, wrap_tail_col + 2, wrap_tail_row, true);
    let page = app
        .side_panel
        .focused_page()
        .expect("clicking wrapped tail must open Right Side Panel");
    assert_eq!(app.rich_display_ui.highlight_line(&page.id), Some(19));

    // Also clicking the FIRST wrapped half opens the same file at line 19.
    app.dismiss_side_panel();
    render_and_snap(&app, &mut terminal);
    let (wrap_head_col, wrap_head_row) = find_in_terminal(&terminal, "crates/very_long_workspace");
    real_click(&mut app, wrap_head_col + 2, wrap_head_row, false);
    let page_head = app
        .side_panel
        .focused_page()
        .expect("clicking wrapped head must open Right Side Panel");
    assert_eq!(app.rich_display_ui.highlight_line(&page_head.id), Some(19));

    // 2. `@path:14` mention.
    app.dismiss_side_panel();
    render_and_snap(&app, &mut terminal);
    let (at_col, at_row) = find_in_terminal(&terminal, "service_core.rs:14");
    real_click(&mut app, at_col + 2, at_row, false);
    let page_at = app
        .side_panel
        .focused_page()
        .expect("clicking @path:14 mention must open Right Side Panel");
    assert_eq!(app.rich_display_ui.highlight_line(&page_at.id), Some(14));

    // 3. Bare session filename with trailing `(line 11)` hint.
    app.dismiss_side_panel();
    render_and_snap(&app, &mut terminal);
    let (bare_col, bare_row) = find_in_terminal(&terminal, "Bare name: service_core.rs");
    real_click(
        &mut app,
        bare_col + "Bare name: ".len() as u16 + 2,
        bare_row,
        false,
    );
    let page_bare = app
        .side_panel
        .focused_page()
        .expect("clicking bare session filename must open Right Side Panel");
    assert_eq!(app.rich_display_ui.highlight_line(&page_bare.id), Some(11));

    // 4. Parenthesized line syntax `path(9)`.
    app.dismiss_side_panel();
    render_and_snap(&app, &mut terminal);
    let (paren_col, paren_row) = find_in_terminal(&terminal, "service_core.rs(9)");
    real_click(&mut app, paren_col + 2, paren_row, false);
    let page_paren = app
        .side_panel
        .focused_page()
        .expect("clicking path(9) must open Right Side Panel");
    assert_eq!(app.rich_display_ui.highlight_line(&page_paren.id), Some(9));

    // 5. `file://` URL with `#L22-L26`.
    app.dismiss_side_panel();
    render_and_snap(&app, &mut terminal);
    let (url_col, url_row) = find_in_terminal(&terminal, "service_core.rs#L22");
    real_click(&mut app, url_col + 2, url_row, false);
    let page_url = app
        .side_panel
        .focused_page()
        .expect("clicking file:// URL must open Right Side Panel");
    assert_eq!(app.rich_display_ui.highlight_line(&page_url.id), Some(22));

    // 6. Explicit Markdown link with inline-code label ``[`service_core.rs`](path:16)``.
    app.dismiss_side_panel();
    render_and_snap(&app, &mut terminal);
    let (md_col, md_row) = find_in_terminal(&terminal, "Markdown link: service_core.rs");
    real_click(
        &mut app,
        md_col + "Markdown link: ".len() as u16 + 2,
        md_row,
        false,
    );
    let page_md = app
        .side_panel
        .focused_page()
        .expect("clicking markdown file link must open Right Side Panel");
    assert_eq!(app.rich_display_ui.highlight_line(&page_md.id), Some(16));

    // 7. Transcript details mode (`Ctrl+O`): clicking a file link exits details view
    //    and opens the Right Side Panel.
    app.dismiss_side_panel();
    app.transcript_view = Some(crate::tui::transcript_view::TranscriptView::new(
        0, false, None,
    ));
    render_and_snap(&app, &mut terminal);
    let (d_col, d_row) = find_in_terminal(&terminal, "Bare name: service_core.rs");
    real_click(
        &mut app,
        d_col + "Bare name: ".len() as u16 + 2,
        d_row,
        false,
    );
    assert!(
        app.transcript_view.is_none(),
        "opening a file from Ctrl+O details mode must reveal the Right Side Panel"
    );
    let page_detail = app
        .side_panel
        .focused_page()
        .expect("clicking file link in Ctrl+O mode must open Right Side Panel");
    assert_eq!(
        app.rich_display_ui.highlight_line(&page_detail.id),
        Some(11)
    );
}
