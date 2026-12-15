#[test]
fn test_bash_main_chat_preview_click_expand_and_collapse() {
    let _lock = scroll_render_test_lock();
    let mut app = create_test_app();
    let mut msg = DisplayMessage::tool(
        "line-1\nline-2\nline-3\nline-4\nline-5\nline-6\nline-7",
        crate::message::ToolCall {
            id: "bash-click-expand".to_string(),
            name: "bash".to_string(),
            input: serde_json::json!({"command": "cargo test -p rayucode-tui"}),
            intent: None,
            thought_signature: None,
        },
    );
    msg.duration_secs = Some(1.8);
    app.display_messages = vec![DisplayMessage::user("run tests"), msg];
    app.bump_display_messages_version();

    let mut terminal =
        ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 30)).unwrap();
    let initial = render_and_snap(&app, &mut terminal);
    assert!(
        initial.contains("Bash(cargo test -p rayucode-tui)") && initial.contains("1.8s"),
        "expected command and duration in header:\n{initial}"
    );
    assert!(
        initial.contains("line-1") && initial.contains("line-3") && !initial.contains("line-7"),
        "expected 3-line folded preview:\n{initial}"
    );
    assert!(
        initial.contains("+4 lines"),
        "expected fold toggle hint:\n{initial}"
    );

    // Find the exact cell of "+4 lines" in the rendered TestBackend buffer and click it.
    let buf = terminal.backend().buffer().clone();
    let mut click_pos = None;
    for y in 0..buf.area.height {
        let row_str: String = (0..buf.area.width)
            .map(|x| buf[(x, y)].symbol())
            .collect();
        if let Some(col) = row_str.find("+4 lines") {
            click_pos = Some((col as u16 + 1, y));
            break;
        }
    }
    let (col, row) = click_pos.expect("rendered +4 lines toggle position");
    app.handle_mouse_event(MouseEvent {
        kind: MouseEventKind::Up(MouseButton::Left),
        column: col,
        row,
        modifiers: KeyModifiers::NONE,
    });

    let expanded = render_and_snap(&app, &mut terminal);
    assert!(
        expanded.contains("line-7") && expanded.contains("▾ collapse"),
        "clicking +4 lines must expand Bash output inline:\n{expanded}"
    );

    // Click "▾ collapse" to fold it back cleanly.
    let buf2 = terminal.backend().buffer().clone();
    let mut collapse_pos = None;
    for y in 0..buf2.area.height {
        let row_str: String = (0..buf2.area.width)
            .map(|x| buf2[(x, y)].symbol())
            .collect();
        if let Some(col) = row_str.find("collapse") {
            collapse_pos = Some((col as u16 + 1, y));
            break;
        }
    }
    let (c_col, c_row) = collapse_pos.expect("rendered collapse toggle position");
    app.handle_mouse_event(MouseEvent {
        kind: MouseEventKind::Up(MouseButton::Left),
        column: c_col,
        row: c_row,
        modifiers: KeyModifiers::NONE,
    });

    let collapsed_again = render_and_snap(&app, &mut terminal);
    assert!(
        !collapsed_again.contains("line-7") && collapsed_again.contains("+4 lines"),
        "clicking collapse must fold Bash output back to 3 lines:\n{collapsed_again}"
    );
}

#[test]
fn test_inline_structured_diff_renders_theme_bgs_word_diff_and_click_expand() {
    let _lock = scroll_render_test_lock();
    let mut app = create_test_app();
    app.diff_mode = crate::config::DiffDisplayMode::Inline;

    let mut old_lines = vec![
        "fn helper() {".to_string(),
        "    let enabled = compute_flag(items, false);".to_string(),
        "    let keep_context = true;".to_string(),
    ];
    let mut new_lines = vec![
        "fn helper() {".to_string(),
        "    let enabled = compute_flag(items, true);".to_string(),
        "    let keep_context = true;".to_string(),
    ];
    for i in 1..=16 {
        old_lines.push(format!("    let old_step_{i} = {i};"));
        new_lines.push(format!("    let new_step_{i} = {};", i + 10));
    }
    old_lines.push("}".to_string());
    new_lines.push("}".to_string());

    app.display_messages = vec![
        DisplayMessage::user("update helper"),
        DisplayMessage::tool(
            "Edited src/helper.rs",
            crate::message::ToolCall {
                id: "edit-click-expand".to_string(),
                name: "edit".to_string(),
                input: serde_json::json!({
                    "file_path": "src/helper.rs",
                    "old_string": old_lines.join("\n"),
                    "new_string": new_lines.join("\n"),
                }),
                intent: None,
                thought_signature: None,
            },
        ),
    ];
    app.bump_display_messages_version();

    let mut terminal =
        ratatui::Terminal::new(ratatui::backend::TestBackend::new(110, 45)).unwrap();
    let rendered = render_and_snap(&app, &mut terminal);
    assert!(
        rendered.contains("Edit(src/helper.rs)")
            && rendered.contains("╭─ src/helper.rs")
            && rendered.contains("fn helper()")
            && rendered.contains("more lines"),
        "expected structured inline diff with context and fold row:\n{rendered}"
    );
    assert!(
        !rendered.contains("new_step_16"),
        "large inline diff must start folded:\n{rendered}"
    );

    // Verify theme diff backgrounds (row + word-level) are actually painted in buffer cells.
    let buf = terminal.backend().buffer().clone();
    let add_bg = rayucode_tui_style::theme::diff_added_bg();
    let del_bg = rayucode_tui_style::theme::diff_removed_bg();
    let add_word_bg = rayucode_tui_style::theme::diff_added_word_bg();
    let del_word_bg = rayucode_tui_style::theme::diff_removed_word_bg();
    assert!(
        buf.content.iter().any(|c| c.bg == add_bg),
        "expected diff_added_bg cells in rendered buffer"
    );
    assert!(
        buf.content.iter().any(|c| c.bg == del_bg),
        "expected diff_removed_bg cells in rendered buffer"
    );
    assert!(
        buf.content.iter().any(|c| c.bg == add_word_bg)
            && buf.content.iter().any(|c| c.bg == del_word_bg),
        "expected word-level diff highlight cells for localized false->true change"
    );

    // Click the inline "more lines" toggle and confirm the full diff opens inline.
    let mut toggle_pos = None;
    for y in 0..buf.area.height {
        let row_str: String = (0..buf.area.width)
            .map(|x| buf[(x, y)].symbol())
            .collect();
        if let Some(col) = row_str.find("more lines") {
            toggle_pos = Some((col as u16 + 1, y));
            break;
        }
    }
    let (col, row) = toggle_pos.expect("rendered diff fold toggle");
    app.handle_mouse_event(MouseEvent {
        kind: MouseEventKind::Up(MouseButton::Left),
        column: col,
        row,
        modifiers: KeyModifiers::NONE,
    });
    let expanded = render_and_snap(&app, &mut terminal);
    assert!(
        expanded.contains("new_step_16") && expanded.contains("▾ collapse diff"),
        "clicking more lines must expand inline diff:\n{expanded}"
    );
}

#[test]
fn test_clicking_file_paths_opens_side_panel_code_viewer_at_target_line() {
    let _lock = scroll_render_test_lock();
    crate::tui::ui_file_links::clear_path_exists_cache();

    let tmp = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir_all(tmp.path().join("src")).unwrap();
    let mut file_body = String::new();
    for line_no in 1..=40 {
        file_body.push_str(&format!(
            "pub fn line_fn_{line_no}() -> usize {{ /* note */ {line_no} }}\n"
        ));
    }
    std::fs::write(tmp.path().join("src/demo.rs"), &file_body).unwrap();

    let saved_centered = crate::tui::markdown::center_code_blocks();
    for centered in [false, true] {
        let mut app = create_test_app();
        app.set_centered(centered);
        app.diagram_mode = crate::config::DiagramDisplayMode::None;
        app.diagram_pane_enabled = false;
        app.session.working_dir = Some(tmp.path().to_string_lossy().into_owned());
        app.display_messages = vec![
            DisplayMessage::user("where is line 25?"),
            DisplayMessage::tool(
                "read ok",
                crate::message::ToolCall {
                    id: "read-demo".to_string(),
                    name: "read".to_string(),
                    input: serde_json::json!({"file_path": "src/demo.rs", "offset": 10}),
                    intent: None,
                    thought_signature: None,
                },
            ),
            DisplayMessage::assistant(
                "Check `src/demo.rs:25` for the implementation (ignore v1.2/missing.rs).",
            ),
        ];
        app.bump_display_messages_version();

        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(110, 32)).unwrap();
        let frame_text = render_and_snap(&app, &mut terminal);
        assert!(
            frame_text.contains("src/demo.rs:25") && frame_text.contains("Read(src/demo.rs)"),
            "centered={centered}:\n{frame_text}"
        );

        let buf = terminal.backend().buffer().clone();
        // Verify existing workspace path is underlined with file_link_color while fake path is NOT.
        let mut link_click = None;
        let mut fake_underlined = false;
        for y in 0..buf.area.height {
            let row_str: String = (0..buf.area.width)
                .map(|x| buf[(x, y)].symbol())
                .collect();
            if let Some(col) = row_str.find("src/demo.rs:25") {
                let cell = &buf[(col as u16 + 2, y)];
                assert_eq!(
                    cell.fg,
                    rayucode_tui_style::theme::file_link_color(),
                    "centered={centered}: verified file link should use file_link_color"
                );
                assert!(
                    cell.modifier.contains(ratatui::style::Modifier::UNDERLINED),
                    "centered={centered}: verified file link should be underlined"
                );
                link_click = Some((col as u16 + 2, y));
            }
            if let Some(col) = row_str.find("v1.2/missing.rs") {
                let cell = &buf[(col as u16 + 2, y)];
                if cell.modifier.contains(ratatui::style::Modifier::UNDERLINED) {
                    fake_underlined = true;
                }
            }
        }
        assert!(
            !fake_underlined,
            "non-existent path v1.2/missing.rs must not be underlined"
        );
        let (col, row) = link_click.expect("rendered src/demo.rs:25 link");

        // Click the file link -> opens Right Side Panel code viewer scrolled to line 25.
        app.handle_mouse_event(MouseEvent {
            kind: MouseEventKind::Up(MouseButton::Left),
            column: col,
            row,
            modifiers: KeyModifiers::NONE,
        });

        let focused = app
            .side_panel
            .focused_page()
            .expect("clicking file path must open Right Side Panel");
        assert!(
            focused.id.starts_with("linked-code:"),
            "source file must open as linked-code page: {}",
            focused.id
        );
        assert_eq!(app.rich_display_ui.highlight_line(&focused.id), Some(25));
        assert!(app.diff_pane_focus);

        let panel_frame = render_and_snap(&app, &mut terminal);
        assert!(
            panel_frame.contains("▶")
                && panel_frame.contains("line_fn_25")
                && panel_frame.contains("[o] editor")
                && panel_frame.contains("[close]"),
            "centered={centered}: side panel must highlight line 25 and show [o] editor:\n{panel_frame}"
        );

        // Dismiss the side panel, re-render, and verify clicking the Read(src/demo.rs) tool
        // header ALSO opens the Right Side Panel scrolled to its offset (line 10).
        app.dismiss_side_panel();
        render_and_snap(&app, &mut terminal);
        let buf_after = terminal.backend().buffer().clone();
        let mut tool_click = None;
        for y in 0..buf_after.area.height {
            let row_str: String = (0..buf_after.area.width)
                .map(|x| buf_after[(x, y)].symbol())
                .collect();
            if let Some(col) = row_str.find("Read(src/demo.rs)") {
                tool_click = Some((col as u16 + "Read(".len() as u16 + 1, y));
                break;
            }
        }
        let (t_col, t_row) = tool_click.expect("rendered Read(src/demo.rs) tool header");
        app.handle_mouse_event(MouseEvent {
            kind: MouseEventKind::Up(MouseButton::Left),
            column: t_col,
            row: t_row,
            modifiers: KeyModifiers::NONE,
        });
        let focused_from_tool = app
            .side_panel
            .focused_page()
            .expect("clicking Read(...) tool header must open Right Side Panel");
        assert_eq!(
            app.rich_display_ui.highlight_line(&focused_from_tool.id),
            Some(10),
            "centered={centered}: Read tool header click must jump to offset line 10"
        );
    }
    crate::tui::markdown::set_center_code_blocks(saved_centered);
}

#[test]
fn test_build_editor_command_at_line_formats_line_jump_args() {
    let path = std::path::Path::new("/repo/src/lib.rs");

    let nvim =
        navigation::file_links::build_editor_command_at_line("nvim", path, Some(42)).unwrap();
    let nvim_args: Vec<_> = nvim
        .get_args()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    assert_eq!(nvim_args, vec!["+42", "/repo/src/lib.rs"]);

    let code =
        navigation::file_links::build_editor_command_at_line("code --wait", path, Some(42))
            .unwrap();
    let code_args: Vec<_> = code
        .get_args()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    assert_eq!(code_args, vec!["--wait", "--goto", "/repo/src/lib.rs:42"]);

    let zed =
        navigation::file_links::build_editor_command_at_line("zed", path, Some(17)).unwrap();
    let zed_args: Vec<_> = zed
        .get_args()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    assert_eq!(zed_args, vec!["/repo/src/lib.rs:17"]);

    let unknown =
        navigation::file_links::build_editor_command_at_line("my-custom-ed", path, Some(9))
            .unwrap();
    let unknown_args: Vec<_> = unknown
        .get_args()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    assert_eq!(unknown_args, vec!["/repo/src/lib.rs"]);
}

#[test]
fn test_narrow_widths_keep_side_panel_editor_button_and_tool_chrome_bounded() {
    assert!(crate::tui::ui::side_panel_open_editor_area(Rect::new(0, 0, 25, 10)).is_none());
    let editor_rect =
        crate::tui::ui::side_panel_open_editor_area(Rect::new(50, 0, 40, 10)).unwrap();
    let close_rect = crate::tui::ui::side_panel_dismiss_area(Rect::new(50, 0, 40, 10)).unwrap();
    assert_eq!(editor_rect.right(), close_rect.left());
    assert_eq!(editor_rect.width, 11);

    let _lock = scroll_render_test_lock();
    let mut app = create_test_app();
    app.display_messages = vec![
        DisplayMessage::tool(
            "a\nb\nc\nd\ne",
            crate::message::ToolCall {
                id: "bash-narrow".to_string(),
                name: "bash".to_string(),
                input: serde_json::json!({
                    "command": "cargo test --workspace --all-targets -- --nocapture"
                }),
                intent: None,
                thought_signature: None,
            },
        ),
        DisplayMessage::tool(
            "Edited src/very/long/path/module.rs",
            crate::message::ToolCall {
                id: "edit-narrow".to_string(),
                name: "edit".to_string(),
                input: serde_json::json!({
                    "file_path": "src/very/long/path/module.rs",
                    "old_string": "let x = old_very_long_identifier_name_for_narrow_check();\n",
                    "new_string": "let x = new_very_long_identifier_name_for_narrow_check();\n",
                }),
                intent: None,
                thought_signature: None,
            },
        ),
    ];
    app.bump_display_messages_version();

    for width in [48u16, 60, 80, 120] {
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, 28)).unwrap();
        let snap = render_and_snap(&app, &mut terminal);
        assert!(snap.contains("Bash("), "width={width}:\n{snap}");
        assert!(snap.contains("Edit("), "width={width}:\n{snap}");
    }
}

#[test]
fn test_side_panel_code_viewer_wraps_long_lines_scrolls_to_target_and_reuses_tab() {
    let _env_guard = crate::storage::lock_test_env();
    let _lock = scroll_render_test_lock();
    crate::tui::ui_file_links::clear_path_exists_cache();

    let tmp = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir_all(tmp.path().join("src")).unwrap();
    let mut body = String::new();
    for i in 1..=30 {
        body.push_str(&format!(
            "pub fn long_line_number_{i}() {{ let very_long_variable_name_{i} = \"this line deliberately wraps across multiple narrow side panel rows ({i})\"; }}\n"
        ));
    }
    std::fs::write(tmp.path().join("src/wide.rs"), &body).unwrap();

    let mut app = create_test_app();
    app.diagram_mode = crate::config::DiagramDisplayMode::None;
    app.diagram_pane_enabled = false;
    app.session.working_dir = Some(tmp.path().to_string_lossy().into_owned());
    app.display_messages = vec![
        DisplayMessage::user("inspect wide file"),
        DisplayMessage::assistant("See src/wide.rs:24-26 and src/wide.rs:5."),
    ];
    app.bump_display_messages_version();

    let mut terminal =
        ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 26)).unwrap();
    let _ = render_and_snap(&app, &mut terminal);

    assert!(app.open_file_in_side_panel("src/wide.rs", Some(24)));
    let snap24 = render_and_snap(&app, &mut terminal);
    assert!(
        snap24.contains("▶  24 │") && snap24.contains("↪"),
        "expected wrapped continuation glyph and scrolled target line 24 in side panel:\n{snap24}"
    );
    assert_eq!(app.side_panel.pages.len(), 1);

    // Re-opening the same file at line 5 must reuse the single tab and scroll to line 5.
    assert!(app.open_file_in_side_panel("src/wide.rs", Some(5)));
    let snap5 = render_and_snap(&app, &mut terminal);
    assert!(
        snap5.contains("▶   5 │"),
        "expected target line 5 highlighted after re-opening same file:\n{snap5}"
    );
    assert_eq!(app.side_panel.pages.len(), 1);
}

#[test]
fn test_light_theme_full_frame_inline_diff_and_links_adapt_cleanly() {
    let _env_guard = crate::storage::lock_test_env();
    let _lock = scroll_render_test_lock();
    let prev_preset = rayucode_tui_style::theme_preset();
    let prev_mode = rayucode_tui_style::theme_mode();

    rayucode_tui_style::set_theme_preset(rayucode_tui_style::ThemePreset::Light);

    let mut app = create_test_app();
    app.diff_mode = crate::config::DiffDisplayMode::Inline;
    app.display_messages = vec![
        DisplayMessage::user("edit in light mode"),
        DisplayMessage::tool(
            "Edited src/light.rs",
            crate::message::ToolCall {
                id: "edit-light".to_string(),
                name: "edit".to_string(),
                input: serde_json::json!({
                    "file_path": "src/light.rs",
                    "old_string": "let status = \"old\";\n",
                    "new_string": "let status = \"new\";\n",
                }),
                intent: None,
                thought_signature: None,
            },
        ),
    ];
    app.bump_display_messages_version();

    let mut terminal =
        ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 26)).unwrap();
    let snap = render_and_snap(&app, &mut terminal);
    let buf = terminal.backend().buffer().clone();

    // Restore preset/mode before asserting so a failure can never pollute other tests.
    rayucode_tui_style::set_theme_preset(prev_preset);
    rayucode_tui_style::set_theme_mode(prev_mode);

    assert!(
        snap.contains("Edit(src/light.rs)") && snap.contains("╭─ src/light.rs"),
        "light theme inline diff missing:\n{snap}"
    );
    // After light-mode adaptation, every tinted diff cell with text must meet
    // WCAG AA readability (>= 4.5:1 contrast) against its adapted background.
    let luminance = |(r, g, b): (u8, u8, u8)| -> f32 {
        let lin = |c: u8| {
            let v = c as f32 / 255.0;
            if v <= 0.04045 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * lin(r) + 0.7152 * lin(g) + 0.0722 * lin(b)
    };
    let contrast = |a: (u8, u8, u8), b: (u8, u8, u8)| -> f32 {
        let la = luminance(a);
        let lb = luminance(b);
        (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
    };
    let adapted_tinted_cells: Vec<_> = buf
        .content
        .iter()
        .filter(|c| matches!(c.bg, ratatui::style::Color::Rgb(..)))
        .filter(|c| !c.symbol().trim().is_empty())
        .collect();
    assert!(
        !adapted_tinted_cells.is_empty(),
        "expected light-adapted diff background cells"
    );
    for cell in adapted_tinted_cells {
        if let (
            ratatui::style::Color::Rgb(fr, fg, fb),
            ratatui::style::Color::Rgb(br, bg, bb),
        ) = (cell.fg, cell.bg)
        {
            let ratio = contrast((fr, fg, fb), (br, bg, bb));
            assert!(
                ratio >= 4.5,
                "light-mode diff cell {:?} has low contrast {ratio:.2} (fg={:?} on bg={:?})",
                cell.symbol(),
                cell.fg,
                cell.bg
            );
        }
    }
}
