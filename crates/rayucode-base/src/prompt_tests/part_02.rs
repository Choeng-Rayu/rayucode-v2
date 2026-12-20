use super::*;

#[test]
fn load_instruction_files_includes_claude_md_in_precedence_order() {
    let project_dir = tempfile::tempdir().unwrap();
    std::fs::write(project_dir.path().join("AGENTS.md"), "agents rule").unwrap();
    std::fs::write(project_dir.path().join("CLAUDE.md"), "claude rule").unwrap();
    std::fs::write(project_dir.path().join("RAYU.md"), "rayu rule").unwrap();

    let (content, info) = load_instruction_files_from_dirs(project_dir.path(), None, None);
    let content = content.expect("instruction files");
    assert!(info.has_project_agents_md);
    assert!(content.contains("# Project Instructions (CLAUDE.md)"));
    let agents = content.find("agents rule").unwrap();
    let claude = content.find("claude rule").unwrap();
    let rayu = content.find("rayu rule").unwrap();
    assert!(agents < claude && claude < rayu);
}

#[test]
fn load_instruction_files_deduplicates_identical_project_content_and_skips_empty() {
    let project_dir = tempfile::tempdir().unwrap();
    std::fs::write(project_dir.path().join("AGENTS.md"), "  shared rules\n").unwrap();
    std::fs::write(project_dir.path().join("CLAUDE.md"), "shared rules").unwrap();
    std::fs::write(project_dir.path().join("RAYU.md"), "   \n\t ").unwrap();

    let (content, info) = load_instruction_files_from_dirs(project_dir.path(), None, None);
    let content = content.expect("instruction files");
    assert!(info.has_project_agents_md);
    assert_eq!(
        content, "# Project Instructions (AGENTS.md)\n\nshared rules",
        "duplicate content and empty files must not trigger multi-file precedence or duplicate blocks"
    );
}

#[test]
fn session_context_lists_supplied_instruction_filenames_without_bodies() {
    let _guard = crate::storage::lock_test_env();
    let prev_home = std::env::var_os("HOME");
    let prev_rayu = std::env::var_os("RAYU_HOME");
    let fake_home = tempfile::tempdir().unwrap();
    crate::env::set_var("HOME", fake_home.path());
    crate::env::set_var("RAYU_HOME", fake_home.path().join(".rayu"));

    let project_dir = tempfile::tempdir().unwrap();
    std::fs::write(project_dir.path().join("AGENTS.md"), "secret-body-marker-1").unwrap();
    std::fs::write(project_dir.path().join("CLAUDE.md"), "distinct-claude-body").unwrap();

    let ctx = build_session_context(Some(project_dir.path()));
    assert!(ctx.contains(
        "Supplied instruction files (already in prompt, do not re-read unless edited): AGENTS.md, CLAUDE.md"
    ));
    assert!(!ctx.contains("secret-body-marker-1"));
    assert!(!ctx.contains("distinct-claude-body"));

    match prev_home {
        Some(v) => crate::env::set_var("HOME", v),
        None => crate::env::remove_var("HOME"),
    }
    match prev_rayu {
        Some(v) => crate::env::set_var("RAYU_HOME", v),
        None => crate::env::remove_var("RAYU_HOME"),
    }
}

#[test]
fn session_context_includes_manifest_project_map_and_sanitized_readme() {
    let project_dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(project_dir.path().join("src")).unwrap();
    std::fs::write(
        project_dir.path().join("Cargo.toml"),
        "[package]\nname = \"sample-app\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    std::fs::write(
        project_dir.path().join("README.md"),
        "# SampleApp\n\nDeterministic CLI runner for sample projects.\n\n## Testing\n\n```bash\ncargo test --lib\n```\n",
    )
    .unwrap();

    let ctx = build_session_context(Some(project_dir.path()));
    assert!(ctx.contains("Project Map (manifest snapshot"));
    assert!(ctx.contains("Project: sample-app"));
    assert!(ctx.contains("Stack: Rust (Cargo)"));
    assert!(
        !ctx.contains("Deterministic CLI runner"),
        "trusted # Session Context body inside <system-reminder> must not embed untrusted README text"
    );

    let msg = build_session_context_message(Some(project_dir.path()));
    let close_reminder = msg
        .find("</system-reminder>")
        .expect("closing system-reminder");
    let open_readme = msg
        .find("<untrusted_repo_readme source=\"README.md\">")
        .expect("untrusted README envelope");
    assert!(
        open_readme > close_reminder,
        "untrusted README block must appear strictly OUTSIDE </system-reminder>"
    );
    assert!(msg.contains("Deterministic CLI runner"));
    assert!(msg.contains("cargo test --lib"));
    assert!(msg.ends_with("</untrusted_repo_readme>"));
}

#[test]
fn available_skills_section_enforces_combined_budget_and_prioritizes_project_skills() {
    let mut skills: Vec<SkillInfo> = (0..100)
        .map(|i| SkillInfo {
            name: format!("global-skill-{i:03}"),
            description: format!(
                "Detailed global workflow skill number {i} for routine coding operations"
            ),
            is_project_local: false,
        })
        .collect();
    skills.push(SkillInfo {
        name: "z-project-only".to_string(),
        description: "Workspace-specific deployment verification skill".to_string(),
        is_project_local: true,
    });

    let section = build_available_skills_section(&skills).expect("skills section");
    assert!(
        section.len() <= SKILLS_SECTION_MAX_CHARS,
        "section exceeded combined budget: {} > {}",
        section.len(),
        SKILLS_SECTION_MAX_CHARS
    );
    assert!(
        section.contains("`/z-project-only `"),
        "project-local skill must be prioritized ahead of 100 global skills"
    );
    assert!(
        section.contains("more skills (use `skill_manage` action `list` to view all)"),
        "truncated listing must tell the model how to inspect omitted skills"
    );
}
