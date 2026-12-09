use super::*;
use crate::tui::app::tests::create_test_app;

fn fixture() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let nested = dir.path().join("drop directory");
    std::fs::create_dir(&nested).unwrap();
    let file = nested.join("my notes.txt");
    std::fs::write(&file, b"readable notes").unwrap();
    (dir, file)
}

#[test]
fn issue_1206_complete_non_image_drop_resolves_to_openable_path() {
    let (_dir, file) = fixture();
    let path = file.to_str().unwrap();
    let mut dropped_forms = vec![
        format!("'{path}'"),
        format!("\"{path}\""),
        url::Url::from_file_path(&file).unwrap().to_string(),
    ];
    #[cfg(unix)]
    dropped_forms.insert(0, path.replace(' ', "\\ "));
    for dropped in dropped_forms {
        let mut app = create_test_app();
        app.set_input_for_test(dropped.clone());
        assert!(promote_dropped_images(&mut app), "{dropped}");
        assert!(std::path::Path::new(&app.input).is_file(), "{}", app.input);
        assert_eq!(std::fs::read(&app.input).unwrap(), b"readable notes");
        assert_eq!(app.cursor_pos, app.input.len());
        assert_eq!(app.input_undo_stack.last().unwrap().0, dropped);
        assert!(app.pending_images.is_empty());
    }
}

#[test]
fn issue_1206_clean_paths_and_prose_do_not_change_or_add_undo() {
    let (_dir, file) = fixture();
    for input in [
        file.display().to_string(),
        format!("Review {}", file.display().to_string().replace(' ', "\\ ")),
        format!("'{}' missing-file.txt", file.display()),
    ] {
        let mut app = create_test_app();
        app.set_input_for_test(input.clone());
        let undo = app.input_undo_stack.clone();
        assert!(!promote_dropped_images(&mut app));
        assert_eq!(app.input, input);
        assert_eq!(app.input_undo_stack, undo);
    }
}

#[test]
fn issue_1206_multi_drop_stays_separable_and_idempotent() {
    let (dir, first) = fixture();
    let second = dir.path().join("second notes.rs");
    std::fs::write(&second, b"code").unwrap();
    let mut app = create_test_app();
    app.set_input_for_test(format!("'{}' '{}'", first.display(), second.display()));
    assert!(promote_dropped_images(&mut app));
    assert_eq!(
        parse_dropped_paths(&app.input).unwrap(),
        vec![first, second]
    );
    let undo = app.input_undo_stack.clone();
    assert!(!promote_dropped_images(&mut app));
    assert_eq!(app.input_undo_stack, undo);
}

#[cfg(unix)]
#[test]
fn issue_1206_multi_drop_preserves_literal_shell_punctuation() {
    let dir = tempfile::tempdir().unwrap();
    let first = dir.path().join("first's.txt");
    let second = dir.path().join("second\\file.txt");
    for file in [&first, &second] {
        std::fs::write(file, b"notes").unwrap();
    }
    let mut app = create_test_app();
    app.set_input_for_test(format!("\"{}\" '{}'", first.display(), second.display()));
    promote_dropped_images(&mut app);
    assert_eq!(
        parse_dropped_paths(&app.input).unwrap(),
        vec![first, second]
    );
}

#[cfg(unix)]
#[test]
fn issue_1206_key_stream_preserves_escaped_prefix_until_submission() {
    let (dir, first) = fixture();
    let second = dir.path().join("second notes.txt");
    std::fs::write(&second, b"second").unwrap();
    let stream = format!("{} {}", first.display(), second.display()).replace(' ', "\\ ");
    // A literal separator, unlike each escaped space within the two paths.
    let stream = stream.replacen(".txt\\ ", ".txt ", 1);
    let mut app = create_test_app();
    for ch in stream.chars() {
        handle_text_input(&mut app, &ch.to_string());
    }
    assert_eq!(
        app.input, stream,
        "do not rewrite partially received key streams"
    );
    let prepared = take_prepared_input(&mut app);
    assert_eq!(
        parse_dropped_paths(&prepared.expanded).unwrap(),
        vec![first, second]
    );
    assert!(!prepared.expanded.contains("\\ "));
}

#[test]
fn issue_1206_local_submit_and_bracketed_paste_both_resolve_paths() {
    let (_dir, file) = fixture();
    #[cfg(unix)]
    let dropped = file.display().to_string().replace(' ', "\\ ");
    #[cfg(not(unix))]
    let dropped = format!("\"{}\"", file.display());
    let mut app = create_test_app();
    handle_paste(&mut app, dropped.clone());
    assert!(std::path::Path::new(&app.input).is_file());
    app.set_input_for_test(dropped);
    app.submit_input();
    let message = app.session.messages.last().unwrap();
    assert!(
        matches!(message.content.as_slice(), [ContentBlock::Text { text, .. }] if std::path::Path::new(text).is_file())
    );
}

#[test]
fn issue_1206_image_drop_still_attaches_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let image = dir.path().join("sample image.png");
    let payload = crate::tui::app::input::tiny_png_bytes_for_test();
    std::fs::write(&image, &payload).unwrap();
    let mut app = create_test_app();
    #[cfg(unix)]
    let dropped = image.display().to_string().replace(' ', "\\ ");
    #[cfg(not(unix))]
    let dropped = format!("\"{}\"", image.display());
    app.set_input_for_test(dropped);
    assert!(promote_dropped_images(&mut app));
    assert_eq!(app.input, "[image 1]");
    assert_eq!(
        app.pending_images,
        vec![(
            "image/png".into(),
            base64::engine::general_purpose::STANDARD.encode(&payload)
        )]
    );
}

#[test]
fn dropped_folder_resolves_across_escaping_quotes_and_file_urls() {
    let (dir, _file) = fixture();
    let folder = dir.path().join("drop directory");
    let path = folder.to_str().unwrap();
    let mut dropped_forms = vec![
        format!("'{path}'"),
        format!("\"{path}\""),
        url::Url::from_file_path(&folder).unwrap().to_string(),
    ];
    #[cfg(unix)]
    dropped_forms.insert(0, path.replace(' ', "\\ "));
    for dropped in dropped_forms {
        let mut app = create_test_app();
        handle_paste(&mut app, dropped.clone());
        assert!(std::path::Path::new(&app.input).is_dir(), "{}", app.input);
        assert_eq!(std::path::PathBuf::from(&app.input), folder);
        assert_eq!(
            app.status_notice.as_ref().map(|(msg, _)| msg.as_str()),
            Some("Dropped 1 folder")
        );

        let mut promoted = create_test_app();
        promoted.set_input_for_test(dropped.clone());
        assert!(promote_dropped_images(&mut promoted), "{dropped}");
        assert_eq!(std::path::PathBuf::from(&promoted.input), folder);
    }
}

#[test]
fn dropped_folder_and_file_and_image_mix_and_preserve_existing_prompt_spacing() {
    let (dir, file) = fixture();
    let folder = dir.path().join("drop directory");
    let image = dir.path().join("sample.png");
    let payload = crate::tui::app::input::tiny_png_bytes_for_test();
    std::fs::write(&image, &payload).unwrap();

    // Mixed image + file + folder drop reports accurate counts and keeps paths separable.
    let mut app = create_test_app();
    handle_paste(
        &mut app,
        format!(
            "'{}' '{}' '{}'",
            image.display(),
            file.display(),
            folder.display()
        ),
    );
    assert_eq!(app.pending_images.len(), 1);
    assert!(app.input.contains("[image 1]"));
    assert!(app.input.contains(&format!("\"{}\"", file.display())));
    assert!(app.input.contains(&format!("\"{}\"", folder.display())));
    assert_eq!(
        app.status_notice.as_ref().map(|(msg, _)| msg.as_str()),
        Some("Dropped 1 image, 1 file, and 1 folder")
    );

    // Dropping a folder onto non-empty prompt text inserts a leading space and quotes spaces.
    let mut existing = create_test_app();
    existing.set_input_for_test("Review".to_string());
    handle_paste(&mut existing, format!("'{}'", folder.display()));
    assert_eq!(existing.input, format!("Review \"{}\"", folder.display()));
}

#[test]
fn root_and_relative_directory_words_are_not_treated_as_dropped_folders() {
    assert!(parse_dropped_paths("/").is_none());
    assert!(parse_dropped_paths(".").is_none());
    assert!(parse_dropped_paths("..").is_none());
    assert!(parse_dropped_paths("crates").is_none());
}

#[test]
fn mid_sentence_drop_adds_trailing_space_and_accepts_uppercase_file_url() {
    let (dir, _file) = fixture();
    let folder = dir.path().join("drop directory");
    let upper_url = url::Url::from_file_path(&folder)
        .unwrap()
        .to_string()
        .replacen("file://", "FILE://", 1);
    assert_eq!(
        parse_dropped_paths(&upper_url).unwrap(),
        vec![folder.clone()]
    );

    let mut app = create_test_app();
    app.set_input_for_test("Reviewplease".to_string());
    app.cursor_pos = "Review".len();
    handle_paste(&mut app, format!("'{}'", folder.display()));
    assert_eq!(app.input, format!("Review \"{}\" please", folder.display()));
}

#[cfg(unix)]
#[test]
fn double_quoted_path_preserves_non_escape_backslash() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join(r"win\style.txt");
    std::fs::write(&file, b"ok").unwrap();
    let quoted = format!("\"{}\"", file.display());
    assert_eq!(parse_dropped_paths(&quoted).unwrap(), vec![file]);
}

#[test]
fn windows_drop_tokenizer_preserves_backslashes_and_trailing_folder_backslash() {
    // Unquoted multi-file drop must keep every backslash literal.
    assert_eq!(
        tokenize_dropped_paths(r"C:\Users\USER\a.txt C:\Users\USER\b.txt", true),
        Some(vec![
            r"C:\Users\USER\a.txt".to_string(),
            r"C:\Users\USER\b.txt".to_string(),
        ])
    );

    // Quoted folder ending with `\` must NOT treat `\"` as an escaped quote.
    assert_eq!(
        tokenize_dropped_paths(r#""C:\Users\My Folder\""#, true),
        Some(vec![r"C:\Users\My Folder\".to_string()])
    );

    // Multi-drop mixing quoted folders with trailing `\` and unquoted files.
    assert_eq!(
        tokenize_dropped_paths(
            r#""C:\Users\My Folder\" C:\Users\me\notes.txt "C:\Users\Other Dir\a.rs""#,
            true
        ),
        Some(vec![
            r"C:\Users\My Folder\".to_string(),
            r"C:\Users\me\notes.txt".to_string(),
            r"C:\Users\Other Dir\a.rs".to_string(),
        ])
    );

    // PowerShell single-quoted drop with escaped apostrophe (`''`).
    assert_eq!(
        tokenize_dropped_paths(r"'C:\Users\Alice''s Folder\notes.txt'", true),
        Some(vec![r"C:\Users\Alice's Folder\notes.txt".to_string()])
    );
}

#[test]
fn windows_drop_formatter_never_doubles_backslashes_and_stays_idempotent() {
    let simple = std::path::Path::new(r"C:\Users\USER\a.txt");
    assert_eq!(
        format_dropped_path_for_platform(simple, true, true),
        r"C:\Users\USER\a.txt"
    );

    let spaced = std::path::Path::new(r"C:\Users\My Folder\notes.txt");
    assert_eq!(
        format_dropped_path_for_platform(spaced, true, true),
        r#""C:\Users\My Folder\notes.txt""#
    );
    assert_eq!(
        format_dropped_path_for_platform(spaced, false, true),
        r"C:\Users\My Folder\notes.txt"
    );

    // Redundant trailing backslash on a non-root folder is trimmed so quoting
    // stays clean and round-trips identically through `tokenize_dropped_paths`.
    let trailing_folder = std::path::Path::new(r"C:\Users\My Folder\");
    let formatted_batch = format!(
        "{} {}",
        format_dropped_path_for_platform(trailing_folder, true, true),
        format_dropped_path_for_platform(simple, true, true),
    );
    assert_eq!(
        formatted_batch,
        r#""C:\Users\My Folder" C:\Users\USER\a.txt"#
    );
    assert_eq!(
        tokenize_dropped_paths(&formatted_batch, true),
        Some(vec![
            r"C:\Users\My Folder".to_string(),
            r"C:\Users\USER\a.txt".to_string(),
        ])
    );

    // Drive root keeps its trailing backslash.
    assert_eq!(
        format_dropped_path_for_platform(std::path::Path::new(r"C:\"), false, true),
        r"C:\"
    );
}
