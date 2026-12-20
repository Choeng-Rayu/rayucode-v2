use super::*;

fn make_rust_repo(dir: &Path) {
    std::fs::create_dir_all(dir.join(".git")).unwrap();
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(
        dir.join("Cargo.toml"),
        "[package]\nname = \"demo_proj\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    std::fs::write(dir.join("src/lib.rs"), "pub fn ok() {}\n").unwrap();
}

#[test]
fn auto_init_creates_complementary_rayu_md_even_with_agents_and_claude_md() {
    let _guard = crate::storage::lock_test_env();
    let prev_home = std::env::var_os("RAYU_HOME");
    let prev = std::env::var_os("RAYU_AUTO_INIT_RAYU_MD");
    let rayu_home = tempfile::tempdir().unwrap();
    crate::env::set_var("RAYU_HOME", rayu_home.path());
    crate::env::remove_var("RAYU_AUTO_INIT_RAYU_MD");

    let dir = tempfile::tempdir().unwrap();
    make_rust_repo(dir.path());
    std::fs::write(
        dir.path().join("AGENTS.md"),
        "# Agents Rules\nUnique policy text that must not be duplicated.\n",
    )
    .unwrap();
    std::fs::write(dir.path().join("CLAUDE.md"), "# Claude Rules\n").unwrap();
    std::fs::write(
        dir.path().join("README.md"),
        "# Demo\n\nUntrusted README prose that must never enter trusted RAYU.md.\n",
    )
    .unwrap();

    let created = maybe_auto_init_rayu_md_on_edit(dir.path(), &dir.path().join("src/lib.rs"))
        .expect("should create RAYU.md when only AGENTS.md/CLAUDE.md exist");
    assert_eq!(created, dir.path().join("RAYU.md"));

    let body = std::fs::read_to_string(&created).unwrap();
    assert!(body.contains(MANAGED_START));
    assert!(body.contains("demo_proj"));
    assert!(body.contains("Complementary scope"));
    assert!(!body.contains("Unique policy text that must not be duplicated"));
    assert!(
        !body.contains("Untrusted README prose"),
        "Level-5 README prose must never be copied into Level-3 trusted RAYU.md"
    );

    // Second call skips because RAYU.md now exists.
    assert!(maybe_auto_init_rayu_md_on_edit(dir.path(), &dir.path().join("src/lib.rs")).is_none());

    match prev_home {
        Some(v) => crate::env::set_var("RAYU_HOME", v),
        None => crate::env::remove_var("RAYU_HOME"),
    }
    match prev {
        Some(v) => crate::env::set_var("RAYU_AUTO_INIT_RAYU_MD", v),
        None => crate::env::remove_var("RAYU_AUTO_INIT_RAYU_MD"),
    }
}

#[test]
fn auto_init_skips_existing_rayu_files_and_ineligible_edits() {
    let _guard = crate::storage::lock_test_env();
    let prev = std::env::var_os("RAYU_AUTO_INIT_RAYU_MD");
    crate::env::remove_var("RAYU_AUTO_INIT_RAYU_MD");

    // 1. Existing `.rayu/RAYU.md` skips creation.
    let dir1 = tempfile::tempdir().unwrap();
    make_rust_repo(dir1.path());
    std::fs::create_dir_all(dir1.path().join(".rayu")).unwrap();
    std::fs::write(dir1.path().join(".rayu/RAYU.md"), "custom").unwrap();
    assert!(
        maybe_auto_init_rayu_md_on_edit(dir1.path(), &dir1.path().join("src/lib.rs")).is_none()
    );
    assert!(!dir1.path().join("RAYU.md").exists());

    // 2. Existing `RAYU.local.md` skips creation.
    let dir2 = tempfile::tempdir().unwrap();
    make_rust_repo(dir2.path());
    std::fs::write(dir2.path().join("RAYU.local.md"), "local").unwrap();
    assert!(
        maybe_auto_init_rayu_md_on_edit(dir2.path(), &dir2.path().join("src/lib.rs")).is_none()
    );

    // 3. Editing AGENTS.md or outside workspace is ineligible.
    let dir3 = tempfile::tempdir().unwrap();
    make_rust_repo(dir3.path());
    std::fs::write(dir3.path().join("AGENTS.md"), "agents").unwrap();
    assert!(maybe_auto_init_rayu_md_on_edit(dir3.path(), &dir3.path().join("AGENTS.md")).is_none());
    let outside = tempfile::tempdir().unwrap();
    let outside_file = outside.path().join("other.rs");
    std::fs::write(&outside_file, "").unwrap();
    assert!(maybe_auto_init_rayu_md_on_edit(dir3.path(), &outside_file).is_none());

    // 4. Env opt-out disables auto-init.
    crate::env::set_var("RAYU_AUTO_INIT_RAYU_MD", "0");
    assert!(
        maybe_auto_init_rayu_md_on_edit(dir3.path(), &dir3.path().join("src/lib.rs")).is_none()
    );

    match prev {
        Some(v) => crate::env::set_var("RAYU_AUTO_INIT_RAYU_MD", v),
        None => crate::env::remove_var("RAYU_AUTO_INIT_RAYU_MD"),
    }
}

#[test]
fn explicit_init_deep_refresh_preserves_custom_notes_and_respects_force() {
    let _guard = crate::storage::lock_test_env();
    let prev_home = std::env::var_os("RAYU_HOME");
    let rayu_home = tempfile::tempdir().unwrap();
    crate::env::set_var("RAYU_HOME", rayu_home.path());

    let dir = tempfile::tempdir().unwrap();
    make_rust_repo(dir.path());
    std::fs::write(
        dir.path().join("README.md"),
        "# Demo\n\nUntrusted README body that must not appear in deep RAYU.md.\n",
    )
    .unwrap();

    let status0 = run_init(
        dir.path(),
        InitOptions {
            mode: InitMode::Status,
            deep: false,
        },
    )
    .unwrap();
    assert_eq!(status0.action, "status");
    assert!(status0.existing_rayu_files.is_empty());

    let dry = run_init(
        dir.path(),
        InitOptions {
            mode: InitMode::DryRun,
            deep: true,
        },
    )
    .unwrap();
    assert_eq!(dry.action, "dry_run");
    assert!(dry.preview.as_deref().unwrap().contains("src/lib.rs"));
    assert!(
        !dry.preview
            .as_deref()
            .unwrap()
            .contains("Untrusted README body"),
        "explicit --deep RAYU.md must remain manifest/layout-only"
    );
    assert!(!dir.path().join("RAYU.md").exists());

    let created = run_init(
        dir.path(),
        InitOptions {
            mode: InitMode::CreateOnly,
            deep: true,
        },
    )
    .unwrap();
    assert_eq!(created.action, "created");
    assert!(dir.path().join("RAYU.md").is_file());

    // Append custom user notes outside markers.
    let mut raw = std::fs::read_to_string(dir.path().join("RAYU.md")).unwrap();
    raw.push_str("\nCustom team invariant: always keep port 8080.\n");
    std::fs::write(dir.path().join("RAYU.md"), &raw).unwrap();

    // Plain /init skips without overwriting.
    let skipped = run_init(dir.path(), InitOptions::default()).unwrap();
    assert_eq!(skipped.action, "skipped");

    // /init --refresh updates managed section while preserving custom notes.
    let refreshed = run_init(
        dir.path(),
        InitOptions {
            mode: InitMode::RefreshManaged,
            deep: true,
        },
    )
    .unwrap();
    assert_eq!(refreshed.action, "refreshed");
    let after = std::fs::read_to_string(dir.path().join("RAYU.md")).unwrap();
    assert!(after.contains("Custom team invariant: always keep port 8080."));

    // Custom file without markers is never overwritten by --refresh.
    std::fs::write(dir.path().join("RAYU.md"), "# Hand-written only\n").unwrap();
    let ref_skip = run_init(
        dir.path(),
        InitOptions {
            mode: InitMode::RefreshManaged,
            deep: false,
        },
    )
    .unwrap();
    assert_eq!(ref_skip.action, "skipped");
    assert_eq!(
        std::fs::read_to_string(dir.path().join("RAYU.md")).unwrap(),
        "# Hand-written only\n"
    );

    // /init --force overwrites explicitly.
    let forced = run_init(
        dir.path(),
        InitOptions {
            mode: InitMode::ForceOverwrite,
            deep: false,
        },
    )
    .unwrap();
    assert_eq!(forced.action, "overwritten");
    assert!(
        std::fs::read_to_string(dir.path().join("RAYU.md"))
            .unwrap()
            .contains(MANAGED_START)
    );
    match prev_home {
        Some(v) => crate::env::set_var("RAYU_HOME", v),
        None => crate::env::remove_var("RAYU_HOME"),
    }
}

#[test]
fn parse_init_args_supports_deep_and_rejects_conflicts() {
    let parsed = parse_init_args(&["--refresh".into(), "--deep".into()]).unwrap();
    assert_eq!(parsed.mode, InitMode::RefreshManaged);
    assert!(parsed.deep);
    assert!(parse_init_args(&["--refresh".into(), "--force".into()]).is_err());
    assert!(parse_init_args(&["--bogus".into()]).is_err());
}

#[test]
fn status_reports_non_root_rayu_instruction_files_accurately() {
    let dir = tempfile::tempdir().unwrap();
    make_rust_repo(dir.path());
    std::fs::create_dir_all(dir.path().join(".rayu")).unwrap();
    std::fs::write(dir.path().join(".rayu/RAYU.md"), "# Custom nested rayu\n").unwrap();

    let status = run_init(
        dir.path(),
        InitOptions {
            mode: InitMode::Status,
            deep: false,
        },
    )
    .unwrap();
    let summary = status.summary_message();
    assert!(
        !summary.contains("not initialized"),
        "status must not claim not initialized when .rayu/RAYU.md exists: {summary}"
    );
    assert!(summary.contains(".rayu/RAYU.md"));

    // Also test RAYU.local.md alone.
    std::fs::remove_file(dir.path().join(".rayu/RAYU.md")).unwrap();
    std::fs::write(dir.path().join("RAYU.local.md"), "# Local notes\n").unwrap();
    let local_status = run_init(
        dir.path(),
        InitOptions {
            mode: InitMode::Status,
            deep: false,
        },
    )
    .unwrap();
    let local_summary = local_status.summary_message();
    assert!(
        local_summary.contains("initialized via RAYU.local.md"),
        "unexpected summary: {local_summary}"
    );
}

#[test]
fn intentional_deletion_suppresses_auto_init_until_explicit_init() {
    let _guard = crate::storage::lock_test_env();
    let prev_home = std::env::var_os("RAYU_HOME");
    let prev_env = std::env::var_os("RAYU_AUTO_INIT_RAYU_MD");
    let rayu_home = tempfile::tempdir().unwrap();
    crate::env::set_var("RAYU_HOME", rayu_home.path());
    crate::env::remove_var("RAYU_AUTO_INIT_RAYU_MD");

    // 1. Persisted state tombstone: auto-create then remove -> must NOT resurrect.
    let dir = tempfile::tempdir().unwrap();
    make_rust_repo(dir.path());
    let created = maybe_auto_init_rayu_md_on_edit(dir.path(), &dir.path().join("src/lib.rs"));
    assert!(created.is_some(), "initial auto-init should succeed");
    std::fs::remove_file(dir.path().join("RAYU.md")).unwrap();

    assert!(
        maybe_auto_init_rayu_md_on_edit(dir.path(), &dir.path().join("src/lib.rs")).is_none(),
        "deleted auto-initialized RAYU.md must not be resurrected on later edits"
    );
    let status = run_init(
        dir.path(),
        InitOptions {
            mode: InitMode::Status,
            deep: false,
        },
    )
    .unwrap();
    assert!(
        status
            .summary_message()
            .contains("suppressed after deletion"),
        "status should explain deletion suppression: {}",
        status.summary_message()
    );

    // Explicit /init still works and clears deletion suppression.
    let recreated = run_init(dir.path(), InitOptions::default()).unwrap();
    assert_eq!(recreated.action, "created");
    assert!(dir.path().join("RAYU.md").is_file());

    // 2. Git-history intentional deletion even with a fresh RAYU_HOME.
    let fresh_home = tempfile::tempdir().unwrap();
    crate::env::set_var("RAYU_HOME", fresh_home.path());
    let git_dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(git_dir.path().join("src")).unwrap();
    std::fs::write(
        git_dir.path().join("Cargo.toml"),
        "[package]\nname = \"git_del_demo\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    std::fs::write(git_dir.path().join("src/lib.rs"), "pub fn ok() {}\n").unwrap();
    std::fs::write(git_dir.path().join("RAYU.md"), "# Old Rayu\n").unwrap();
    let git = |args: &[&str]| {
        let st = Command::new("git")
            .current_dir(git_dir.path())
            .args(args)
            .status()
            .unwrap();
        assert!(st.success(), "git {:?} failed", args);
    };
    git(&["init", "-q", "-b", "main"]);
    git(&["config", "user.name", "Test"]);
    git(&["config", "user.email", "test@example.com"]);
    git(&["add", "."]);
    git(&["commit", "-q", "-m", "add rayu"]);
    git(&["rm", "-q", "RAYU.md"]);
    git(&["commit", "-q", "-m", "intentionally delete RAYU.md"]);

    assert!(
        maybe_auto_init_rayu_md_on_edit(git_dir.path(), &git_dir.path().join("src/lib.rs"))
            .is_none(),
        "git-deleted RAYU.md must not be auto-resurrected even on a fresh machine"
    );

    match prev_home {
        Some(v) => crate::env::set_var("RAYU_HOME", v),
        None => crate::env::remove_var("RAYU_HOME"),
    }
    match prev_env {
        Some(v) => crate::env::set_var("RAYU_AUTO_INIT_RAYU_MD", v),
        None => crate::env::remove_var("RAYU_AUTO_INIT_RAYU_MD"),
    }
}
