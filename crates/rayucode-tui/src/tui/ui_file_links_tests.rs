use super::*;
use std::fs;

#[test]
fn parse_file_path_with_line_supports_colon_col_hash_parens_and_file_urls() {
    assert_eq!(
        parse_file_path_with_line("src/lib.rs:42"),
        ("src/lib.rs", Some(42))
    );
    assert_eq!(
        parse_file_path_with_line("src/lib.rs:42:10"),
        ("src/lib.rs", Some(42))
    );
    assert_eq!(
        parse_file_path_with_line("src/lib.rs:42:10-45:20"),
        ("src/lib.rs", Some(42))
    );
    assert_eq!(
        parse_file_path_with_line("src/lib.rs:42-58"),
        ("src/lib.rs", Some(42))
    );
    assert_eq!(
        parse_file_path_with_line("src/lib.rs:42–58"),
        ("src/lib.rs", Some(42))
    );
    assert_eq!(
        parse_file_path_with_line("src/lib.rs#L17"),
        ("src/lib.rs", Some(17))
    );
    assert_eq!(
        parse_file_path_with_line("src/lib.rs#L17-L29"),
        ("src/lib.rs", Some(17))
    );
    assert_eq!(
        parse_file_path_with_line("src/lib.rs(33)"),
        ("src/lib.rs", Some(33))
    );
    assert_eq!(
        parse_file_path_with_line("src/lib.rs(33,8)"),
        ("src/lib.rs", Some(33))
    );
    assert_eq!(
        parse_file_path_with_line("file:///tmp/demo.rs#L12-L20"),
        ("/tmp/demo.rs", Some(12))
    );
    assert_eq!(
        parse_file_path_with_line("src/lib.rs"),
        ("src/lib.rs", None)
    );
    assert_eq!(
        parse_file_path_with_line("https://example.com:443/a"),
        ("https://example.com:443/a", None)
    );
}

#[test]
fn linkify_styles_only_existing_workspace_files_and_skips_code_blocks() {
    clear_path_exists_cache();
    let tmp = tempfile::tempdir().expect("tempdir");
    fs::create_dir_all(tmp.path().join("src")).unwrap();
    fs::write(tmp.path().join("src/foo.rs"), "fn main() {}\n").unwrap();

    let mut lines = vec![
        Line::from(vec![
            Span::raw("Updated "),
            Span::styled("src/foo.rs:42", Style::default().bg(Color::Rgb(45, 45, 45))),
            Span::raw(" and ignored v1.2/bar.rs and application/json."),
        ]),
        Line::from("┌─ rust "),
        Line::from("│ // see src/foo.rs:10 inside code block"),
        Line::from("└─"),
        Line::from("│ ┌─ rust "),
        Line::from("│ │ // see src/foo.rs:11 inside blockquoted code block"),
        Line::from("│ └─"),
        Line::from("See (src/foo.rs#L5) and src/foo.rs:12-20 │ notes."),
    ];

    let links = linkify_rendered_lines(&mut lines, tmp.path());
    assert_eq!(links.len(), 3, "links={links:?}");
    assert_eq!(links[0].abs_line, 0);
    assert_eq!(links[0].col_start, 8);
    assert_eq!(links[0].col_width, "src/foo.rs:42".len());
    assert_eq!(links[0].path, "src/foo.rs");
    assert_eq!(links[0].line_number, Some(42));
    assert_eq!(lines[0].spans[1].style.fg, Some(file_link_color()));
    assert!(
        lines[0].spans[1]
            .style
            .add_modifier
            .contains(Modifier::UNDERLINED)
    );
    assert_eq!(lines[0].spans[1].style.bg, Some(Color::Rgb(45, 45, 45)));

    assert_eq!(lines[2].spans.len(), 1);
    assert_eq!(lines[2].spans[0].style.fg, None);
    assert_eq!(lines[5].spans.len(), 1);
    assert_eq!(lines[5].spans[0].style.fg, None);

    assert_eq!(links[1].abs_line, 7);
    assert_eq!(links[1].path, "src/foo.rs");
    assert_eq!(links[1].line_number, Some(5));
    assert_eq!(links[1].col_start, 5);
    assert_eq!(links[2].abs_line, 7);
    assert_eq!(links[2].path, "src/foo.rs");
    assert_eq!(links[2].line_number, Some(12));
}

#[test]
fn linkify_supports_at_mentions_file_urls_parens_trailing_line_and_session_bare_names() {
    clear_path_exists_cache();
    let tmp = tempfile::tempdir().expect("tempdir");
    fs::create_dir_all(tmp.path().join("crates/app/src")).unwrap();
    let target = tmp.path().join("crates/app/src/handler.rs");
    fs::write(&target, "pub fn handle() {}\n").unwrap();
    let file_url = format!("file://{}#L7", target.display());
    let session_paths = vec!["crates/app/src/handler.rs".to_string()];

    let mut lines = vec![Line::from(vec![
        Span::raw("See @crates/app/src/handler.rs:14 and "),
        Span::styled("handler.rs", Style::default().bg(Color::Rgb(45, 45, 45))),
        Span::raw(" (line 21), plus crates/app/src/handler.rs(9) and "),
        Span::raw(file_url.clone()),
    ])];

    let links = linkify_rendered_lines_with_context(&mut lines, tmp.path(), &session_paths);
    assert_eq!(links.len(), 4, "links={links:?}");
    assert_eq!(links[0].path, "crates/app/src/handler.rs");
    assert_eq!(links[0].line_number, Some(14));
    assert_eq!(links[1].path, "crates/app/src/handler.rs");
    assert_eq!(links[1].line_number, Some(21));
    assert_eq!(links[2].path, "crates/app/src/handler.rs");
    assert_eq!(links[2].line_number, Some(9));
    assert_eq!(links[3].path, "crates/app/src/handler.rs");
    assert_eq!(links[3].line_number, Some(7));
}

fn project(files: &[&str]) -> tempfile::TempDir {
    clear_path_exists_cache();
    let dir = tempfile::tempdir().expect("tempdir");
    for file in files {
        let path = dir.path().join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "content\n").unwrap();
    }
    dir
}

/// Every link in `spans`, as the text on the screen and the path behind it.
fn links_in(spans: Vec<Span<'static>>, project: &Path) -> Vec<(String, String)> {
    let mut lines = vec![Line::from(spans)];
    let links = linkify_rendered_lines(&mut lines, project);
    let text = lines[0].to_string();
    links
        .into_iter()
        .map(|link| {
            let shown = text.chars().skip(link.col_start).take(link.col_width);
            (shown.collect(), link.path)
        })
        .collect()
}

fn pairs(links: &[(&str, &str)]) -> Vec<(String, String)> {
    links
        .iter()
        .map(|(shown, path)| (shown.to_string(), path.to_string()))
        .collect()
}

#[test]
fn every_kind_of_existing_file_is_a_link() {
    let names = [
        "movie.mp4",
        "app.zip",
        "rules.mk",
        "go.mod",
        "Gemfile",
        ".eslintrc",
        "site.code-workspace",
        "pics/logo.png",
    ];
    let dir = project(&names);
    for name in names {
        let links = links_in(vec![format!("see {name}, please").into()], dir.path());
        assert_eq!(links, pairs(&[(name, name)]));
    }
}

#[test]
fn words_versions_and_missing_files_stay_text() {
    let dir = project(&["docs/plan.md"]);
    for text in [
        "docs and/or /help",
        "v1.2 is not 3.5, e.g. Node.js",
        "missing.md and application/json",
        "docs/My other words",
        "/tmp",
    ] {
        assert_eq!(links_in(vec![text.into()], dir.path()), [], "{text}");
    }
}

#[test]
fn a_folder_is_a_link_when_it_has_a_slash() {
    let dir = project(&["src/api/routes.rs"]);
    let links = links_in(vec!["see src/ and src/api, not src".into()], dir.path());
    assert_eq!(links, pairs(&[("src/", "src"), ("src/api", "src/api")]));
}

#[test]
fn a_name_can_contain_spaces() {
    let dir = project(&[
        "docs/My Plan.md",
        "Rayu Code - before.pdf",
        "Rayu Code/a.md",
        "Rayu/b.md",
    ]);
    let plan = [
        ("docs/My", "docs/My Plan.md"),
        ("Plan.md", "docs/My Plan.md"),
    ];
    let links = links_in(vec!["see docs/My Plan.md, please".into()], dir.path());
    assert_eq!(links, pairs(&plan));

    // A name without a folder is only clear when it stands alone, as inline code.
    let pdf = "Rayu Code - before.pdf";
    let words = [
        ("Rayu", pdf),
        ("Code", pdf),
        ("-", pdf),
        ("before.pdf", pdf),
    ];
    let links = links_in(vec!["see ".into(), pdf.into(), " now".into()], dir.path());
    assert_eq!(links, pairs(&words));

    // The folder `Rayu` exists, too, but it is not what the text names.
    let full = format!("see {}/Rayu Code/a.md now", dir.path().display());
    let links = links_in(vec![full.into()], dir.path());
    assert_eq!(links.len(), 2);
    assert!(links.iter().all(|(_, path)| path == "Rayu Code/a.md"));
}

#[test]
fn a_name_with_a_space_stays_a_link_when_the_line_breaks_there() {
    let dir = project(&["docs/My Plan.md", "docs/other.md"]);
    let mut lines = vec![Line::from("see docs/My Plan.md:7 and docs/other.md")];
    let links = linkify_rendered_lines(&mut lines, dir.path());
    let wrapped = crate::tui::markdown::wrap_line(lines.remove(0), 13);
    let shown: Vec<_> = remap_wrapped_links_for_line(&links, &wrapped, 0)
        .into_iter()
        .map(|link| {
            let row = wrapped[link.abs_line].to_string();
            let text: String = row
                .chars()
                .skip(link.col_start)
                .take(link.col_width)
                .collect();
            (text, link.path, link.line_number)
        })
        .collect();
    let plan = || "docs/My Plan.md".to_string();
    assert_eq!(
        shown,
        [
            ("docs/My".to_string(), plan(), Some(7)),
            ("Plan.md:7".to_string(), plan(), Some(7)),
            ("docs/other.md".to_string(), "docs/other.md".into(), None),
        ]
    );
}

#[test]
fn a_code_block_without_a_language_has_links() {
    let dir = project(&["docs/plan.md", "src/app.ts"]);
    let mut lines: Vec<Line<'static>> = [
        "┌─  ",
        "│ docs/plan.md",
        "│ ├── src/app.ts",
        "└─",
        "┌─ typescript ",
        "│ // see docs/plan.md",
        "└─",
        "┌─  (streaming...)",
        "│ docs/plan.md",
    ]
    .map(Line::from)
    .to_vec();
    let links = linkify_rendered_lines(&mut lines, dir.path());
    let found: Vec<_> = links
        .iter()
        .map(|link| (link.abs_line, link.path.as_str()))
        .collect();
    assert_eq!(
        found,
        [(1, "docs/plan.md"), (2, "src/app.ts"), (8, "docs/plan.md")]
    );
}
