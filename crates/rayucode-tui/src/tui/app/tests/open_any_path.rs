// A click on any path in a chat opens something. The test binary may not open
// other programs, so a path that leaves Rayu ends in "Could not open ...".

fn app_in(project: &std::path::Path) -> App {
    crate::tui::ui_file_links::clear_path_exists_cache();
    let mut app = create_test_app();
    app.session.working_dir = Some(project.to_string_lossy().into_owned());
    app
}

fn write_file(path: std::path::PathBuf, content: &[u8]) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, content).unwrap();
}

#[test]
fn a_click_opens_text_in_the_panel_and_other_files_outside() {
    let dir = tempfile::tempdir().unwrap();
    write_file(dir.path().join("docs/My Plan.md"), b"# Plan\n");
    write_file(dir.path().join("src/main.rs"), b"fn main() {}\n");
    write_file(dir.path().join("logo.png"), b"\x89PNG\0\0");
    write_file(dir.path().join("app.zip"), b"PK\0\0");
    write_file(dir.path().join("big.log"), &vec![b'x'; 2 * 1024 * 1024 + 1]);
    let mut app = app_in(dir.path());

    for (target, title) in [
        ("docs/My%20Plan.md", "My Plan.md"),
        ("docs/My Plan.md", "My Plan.md"),
        ("src/main.rs:1", "main.rs"),
    ] {
        assert!(app.try_open_local_file_link(target), "{target}");
        assert_eq!(app.side_panel.focused_page().unwrap().title, title);
    }

    app.side_panel = Default::default();
    for (target, name) in [
        ("logo.png", "logo.png"),
        ("app.zip", "app.zip"),
        ("big.log", "big.log"),
        ("src/", "src"),
        ("docs", "docs"),
    ] {
        assert!(app.try_open_local_file_link(target), "{target}");
        let notice = app.status_notice().unwrap_or_default();
        assert!(
            notice.starts_with(&format!("Could not open {name}: ")),
            "{target}: {notice}"
        );
        assert!(app.side_panel.focused_page().is_none(), "{target}");
    }

    // A link to a heading is not a link to the project folder.
    assert!(!app.try_open_local_file_link("#setup"));
    assert!(!app.try_open_local_file_link("missing.md"));
}

#[test]
fn markdown_links_find_files_like_plain_paths_do() {
    let dir = tempfile::tempdir().unwrap();
    let repository = dir.path().join("repository");
    std::fs::create_dir_all(repository.join(".git")).unwrap();
    write_file(repository.join("docs/root.md"), b"root\n");
    write_file(repository.join("app/docs/My Plan.md"), b"plan\n");
    write_file(repository.join("app/web/docs/guide.md"), b"guide\n");
    write_file(dir.path().join("outside.md"), b"secret\n");
    let mut app = app_in(&repository.join("app"));

    for (target, title) in [
        ("docs/My%20Plan.md", "My Plan.md"),
        ("docs/guide.md#setup", "guide.md"),
        ("docs/root.md", "root.md"),
        ("../docs/root.md", "root.md"),
    ] {
        app.side_panel = Default::default();
        assert!(app.try_open_repository_markdown_link(target), "{target}");
        let page = app.side_panel.focused_page().expect(target);
        assert_eq!(page.title, title);
    }

    app.side_panel = Default::default();
    assert!(app.try_open_repository_markdown_link("../../outside.md"));
    assert!(app.side_panel.focused_page().is_none());
    assert!(app.status_notice().unwrap().starts_with("Refused to open"));
}

#[cfg(unix)]
#[test]
fn a_picture_name_cannot_hide_a_program() {
    let dir = tempfile::tempdir().unwrap();
    write_file(dir.path().join("tool"), b"\x7fELF\0\0");
    std::os::unix::fs::symlink(dir.path().join("tool"), dir.path().join("logo.png")).unwrap();
    let mut app = app_in(dir.path());

    assert!(app.open_file_in_side_panel("logo.png", None));
    let notice = app.status_notice().unwrap_or_default();
    assert!(notice.starts_with("Could not open tool: "), "{notice}");
}

#[test]
fn a_path_in_your_own_message_opens_like_one_in_an_answer() {
    let _lock = scroll_render_test_lock();
    let dir = tempfile::tempdir().unwrap();
    write_file(dir.path().join("src/main.rs"), b"fn main() {}\n");
    let mut app = app_in(dir.path());
    app.display_messages = vec![DisplayMessage::user(
        "First read src/missing.rs and @src/main.rs:1 please",
    )];
    app.bump_display_messages_version();
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(90, 20)).unwrap();
    let screen = render_and_snap(&app, &mut terminal);
    let (row, line) = screen
        .lines()
        .enumerate()
        .find(|(_, line)| line.contains("First read"))
        .expect("the message is on the screen");

    for (path, opens) in [("src/missing.rs", false), ("src/main.rs", true)] {
        let before = &line[..line.find(path).unwrap()];
        let column = unicode_width::UnicodeWidthStr::width(before) as u16 + 1;
        for kind in [
            MouseEventKind::Down(MouseButton::Left),
            MouseEventKind::Up(MouseButton::Left),
        ] {
            app.handle_mouse_event(MouseEvent {
                kind,
                column,
                row: row as u16,
                modifiers: KeyModifiers::NONE,
            });
        }
        let opened = app.side_panel.focused_page().map(|page| &page.title[..]);
        assert_eq!(opened == Some("main.rs"), opens, "{path}: {opened:?}");
    }
}
