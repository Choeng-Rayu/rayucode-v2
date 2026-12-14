//! Tests for the Claude Desktop launch/restart flow.
//!
//! The OS is faked through [`Host`], so the sequencing runs identically on any
//! host that can compile this crate. Real app behavior (does macOS actually quit
//! Claude, does Windows see its window) is only verifiable by hand.

use super::desktop_detect::{
    app_candidates, is_claude_desktop_executable_path, parse_mdfind_output,
    parse_windows_appx_output, quote_powershell_path, windows_app_candidates_at,
    windows_open_script,
};
use super::*;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

/// Fake OS plus an ordered log of what the flow asked it to do.
struct FakeOs {
    trace: Mutex<Vec<String>>,
    running: Mutex<bool>,
    /// When false, the pause hook leaves the app running so the exit poll times out.
    pauses_exit_app: bool,
}

impl FakeOs {
    fn new(running: bool) -> Arc<Self> {
        Self::with_exit(running, true)
    }

    fn with_exit(running: bool, pauses_exit_app: bool) -> Arc<Self> {
        Arc::new(Self {
            trace: Mutex::new(Vec::new()),
            running: Mutex::new(running),
            pauses_exit_app,
        })
    }

    fn trace(&self) -> Vec<String> {
        self.trace
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    fn record(&self, entry: impl Into<String>) {
        self.trace
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(entry.into());
    }

    fn set_running(&self, running: bool) {
        *self
            .running
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = running;
    }

    fn is_running(&self) -> bool {
        *self
            .running
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn host(self: &Arc<Self>) -> Host {
        let running = Arc::clone(self);
        let quit = Arc::clone(self);
        let open = Arc::clone(self);
        let consent = Arc::clone(self);
        let pause = Arc::clone(self);
        let exits = self.pauses_exit_app;
        Host {
            is_running: Box::new(move || Ok(running.is_running())),
            quit: Box::new(move || {
                quit.record("quit");
                Ok(())
            }),
            open: Box::new(move |app: &DetectedApp| {
                open.record(format!("open {}", app.display_target()));
                Ok(())
            }),
            consent: Box::new(move |prompt: &str, yes: bool, interactive: bool| {
                consent.record(format!(
                    "confirm {prompt} yes={yes} interactive={interactive}"
                ));
                // Mirror `common::confirm`: headless callers must opt in.
                if yes {
                    return Ok(true);
                }
                if !interactive {
                    anyhow::bail!("{prompt} (non-interactive: re-run with --yes to confirm)");
                }
                Ok(false)
            }),
            pause: Box::new(move |_: Duration| {
                pause.record("pause");
                if exits {
                    pause.set_running(false);
                }
            }),
        }
    }
}

fn app() -> DetectedApp {
    DetectedApp::Executable(PathBuf::from("/Applications/Claude.app"))
}

fn allowed() -> Consent {
    Consent {
        yes: true,
        interactive: true,
    }
}

#[test]
fn stopped_app_is_opened_once_without_reapplying() {
    let os = FakeOs::new(false);
    let applied = Mutex::new(0);
    let apply = || {
        *applied.lock().unwrap() += 1;
        Ok(())
    };

    launch_or_restart(&os.host(), Some(&app()), LAUNCH_PROMPT, allowed(), &apply).expect("launch");

    assert_eq!(
        os.trace(),
        vec!["open /Applications/Claude.app".to_string()]
    );
    assert_eq!(
        *applied.lock().unwrap(),
        0,
        "a stopped app needs no profile reapply"
    );
}

#[test]
fn running_and_confirmed_quits_waits_reapplies_then_reopens() {
    let os = FakeOs::new(true);
    let applied = Mutex::new(0);
    let apply = || {
        *applied.lock().unwrap() += 1;
        Ok(())
    };

    launch_or_restart(&os.host(), Some(&app()), LAUNCH_PROMPT, allowed(), &apply).expect("launch");

    let trace = os.trace();
    assert!(
        trace.iter().any(|entry| entry
            == "confirm Restart Claude Desktop to use Rayu? yes=true interactive=true"),
        "prompt missing from {trace:?}"
    );
    let quit = trace
        .iter()
        .position(|entry| entry == "quit")
        .expect("quit");
    let pause = trace
        .iter()
        .position(|entry| entry == "pause")
        .expect("pause");
    let open = trace
        .iter()
        .position(|entry| entry.starts_with("open "))
        .expect("open");
    assert!(quit < pause && pause < open, "order: {trace:?}");
    assert_eq!(
        *applied.lock().unwrap(),
        1,
        "profile must be reapplied after shutdown"
    );
}

#[test]
fn running_and_declined_leaves_the_app_alone() {
    let os = FakeOs::new(true);
    let apply = || -> Result<()> { panic!("declined restart must not reapply") };

    launch_or_restart(
        &os.host(),
        Some(&app()),
        LAUNCH_PROMPT,
        Consent {
            yes: false,
            interactive: true,
        },
        &apply,
    )
    .expect("declining is not an error");

    let trace = os.trace();
    assert!(
        !trace.iter().any(|entry| entry == "quit"),
        "trace: {trace:?}"
    );
    assert!(
        !trace.iter().any(|entry| entry.starts_with("open ")),
        "trace: {trace:?}"
    );
    assert!(os.is_running(), "the app must keep running");
}

#[test]
fn headless_without_yes_refuses_to_restart() {
    let os = FakeOs::new(true);
    let apply = || -> Result<()> { panic!("must not reapply") };

    let error = launch_or_restart(
        &os.host(),
        Some(&app()),
        LAUNCH_PROMPT,
        Consent {
            yes: false,
            interactive: false,
        },
        &apply,
    )
    .unwrap_err();

    assert!(
        error.to_string().contains("non-interactive"),
        "unexpected error: {error}"
    );
    assert!(!os.trace().iter().any(|entry| entry == "quit"));
}

#[test]
fn reapply_failure_still_reopens_and_reports_the_failure() {
    let os = FakeOs::new(true);
    let apply = || -> Result<()> { Err(anyhow!("disk full")) };

    let error =
        launch_or_restart(&os.host(), Some(&app()), LAUNCH_PROMPT, allowed(), &apply).unwrap_err();

    assert!(
        format!("{error:#}").contains("disk full"),
        "error: {error:#}"
    );
    let trace = os.trace();
    assert!(
        trace.iter().any(|entry| entry.starts_with("open ")),
        "app must reopen even when the reapply failed: {trace:?}"
    );
}

#[test]
fn restart_gives_up_when_the_app_never_exits() {
    let os = FakeOs::with_exit(true, false);
    let apply = || Ok(());

    let error =
        restart_desktop(&os.host(), Some(&app()), &apply, Duration::from_millis(50)).unwrap_err();

    assert!(
        error.to_string().contains("did not quit"),
        "unexpected error: {error}"
    );
    assert!(
        !os.trace().iter().any(|entry| entry.starts_with("open ")),
        "a hung app must not be reopened"
    );
}

#[test]
fn missing_app_errors_with_the_download_url() {
    let os = FakeOs::new(false);
    let error = open_desktop(&os.host(), None).unwrap_err();
    assert!(
        error.to_string().contains(DOWNLOAD_URL),
        "unexpected error: {error}"
    );
}

#[test]
fn macos_app_candidates_cover_system_and_user_applications() {
    let home = PathBuf::from("/Users/rayu");
    assert_eq!(
        app_candidates(Os::Mac, &home),
        vec![
            PathBuf::from("/Applications/Claude.app"),
            PathBuf::from("/Users/rayu/Applications/Claude.app"),
        ]
    );
}

#[test]
fn windows_app_candidates_include_squirrel_newest_first_windowsapps_and_program_files() {
    let dir = tempfile::tempdir().expect("temp dir");
    let local = dir.path().join("LocalAppData");
    let prog_files = dir.path().join("ProgramFiles");
    let prog_files_versioned = prog_files.join("Claude").join("app-2.0.1");
    let old_squirrel = local.join("AnthropicClaude").join("app-1.2.3");
    let new_squirrel = local.join("AnthropicClaude").join("app-1.10.0");
    std::fs::create_dir_all(&prog_files_versioned).expect("prog files versioned dir");
    std::fs::create_dir_all(&old_squirrel).expect("old squirrel dir");
    std::fs::create_dir_all(&new_squirrel).expect("new squirrel dir");
    std::fs::write(prog_files_versioned.join("Claude.exe"), b"").expect("prog files exe");
    std::fs::write(old_squirrel.join("Claude.exe"), b"").expect("old exe");
    std::fs::write(new_squirrel.join("Claude.exe"), b"").expect("new exe");

    let candidates = windows_app_candidates_at(&local, &[prog_files.as_path()]);
    let new_pos = candidates
        .iter()
        .position(|p| p == &new_squirrel.join("Claude.exe"))
        .expect("missing newer app-* install");
    let old_pos = candidates
        .iter()
        .position(|p| p == &old_squirrel.join("Claude.exe"))
        .expect("missing older app-* install");
    assert!(
        new_pos < old_pos,
        "newer Squirrel build must rank ahead of older: {candidates:?}"
    );
    assert!(
        candidates.contains(&local.join("Programs").join("Claude").join("Claude.exe")),
        "missing fixed install path: {candidates:?}"
    );
    assert!(
        candidates.contains(
            &local
                .join("Microsoft")
                .join("WindowsApps")
                .join("Claude.exe")
        ),
        "missing WindowsApps execution alias: {candidates:?}"
    );
    assert!(
        candidates.contains(&prog_files.join("Claude").join("Claude.exe")),
        "missing Program Files install path: {candidates:?}"
    );
    assert!(
        candidates.contains(&prog_files_versioned.join("Claude.exe")),
        "missing Program Files versioned app-* path: {candidates:?}"
    );
}

#[test]
fn windows_msix_appx_output_parses_safely_and_formats_shell_apps_folder_launch() {
    let parsed = parse_windows_appx_output(
        "Claude_pzs8sxrjxfjjc!Claude\tC:\\Program Files\\WindowsApps\\Claude_1.1.0_x64__pzs8sxrjxfjjc\n",
    )
    .expect("valid MSIX output");
    assert_eq!(
        parsed,
        DetectedApp::WindowsAppx {
            app_user_model_id: "Claude_pzs8sxrjxfjjc!Claude".to_string(),
            install_location: Some(PathBuf::from(
                r"C:\Program Files\WindowsApps\Claude_1.1.0_x64__pzs8sxrjxfjjc"
            )),
        }
    );
    assert_eq!(
        parsed.display_target(),
        r"shell:AppsFolder\Claude_pzs8sxrjxfjjc!Claude"
    );
    assert_eq!(
        windows_open_script(&parsed),
        r"Start-Process -FilePath 'explorer.exe' -ArgumentList 'shell:AppsFolder\Claude_pzs8sxrjxfjjc!Claude'"
    );
    assert!(parse_windows_appx_output("ClaudeNest_abc123!Claude").is_some());
    assert!(parse_windows_appx_output("Anthropic.Claude_abc123!App").is_some());

    // Reject shell-injection characters and unrelated packages.
    assert!(parse_windows_appx_output("Claude_abc!App; calc.exe").is_none());
    assert!(parse_windows_appx_output("Microsoft.WindowsNotepad_8wekyb3d8bbwe!App").is_none());
    assert!(parse_windows_appx_output("").is_none());
}

#[test]
fn windows_desktop_path_filter_excludes_claude_code_cli() {
    for desktop in [
        r"C:\Program Files\WindowsApps\Claude_1.1.0_x64__pzs8sxrjxfjjc\app\Claude.exe",
        r"C:\Users\rayu\AppData\Local\AnthropicClaude\app-1.10.0\Claude.exe",
        r"C:\Users\rayu\AppData\Local\Programs\Claude\Claude.exe",
        r"C:\Program Files\Claude\Claude.exe",
        r"C:\Program Files\Claude\app-2.0.1\Claude.exe",
        r"C:\Users\rayu\AppData\Local\Claude Nest\Claude.exe",
    ] {
        assert!(
            is_claude_desktop_executable_path(Path::new(desktop)),
            "expected Claude Desktop path to match: {desktop}"
        );
    }
    for cli in [
        r"C:\Users\rayu\.local\bin\claude.exe",
        r"C:\Users\rayu\.claude\local\claude.exe",
        r"C:\Users\rayu\AppData\Roaming\npm\claude.exe",
        r"C:\Users\rayu\scoop\shims\claude.exe",
        r"C:\Users\rayu\.cargo\bin\claude.exe",
    ] {
        assert!(
            !is_claude_desktop_executable_path(Path::new(cli)),
            "expected Claude Code CLI path to be rejected: {cli}"
        );
    }
}

#[test]
fn macos_spotlight_parser_selects_app_bundle() {
    assert_eq!(
        parse_mdfind_output("\n/Users/rayu/Apps/Claude.app\n/Applications/Claude.app\n"),
        Some(PathBuf::from("/Users/rayu/Apps/Claude.app"))
    );
    assert!(parse_mdfind_output("not-an-app\n").is_none());
}

#[test]
fn powershell_quotes_are_escaped() {
    assert_eq!(
        quote_powershell_path(Path::new(r"C:\Users\O'Brien\Claude.exe")),
        r"'C:\Users\O''Brien\Claude.exe'"
    );
}

#[test]
fn catalog_parser_keeps_slot_rows_from_an_older_bridge() {
    let body = r#"{"data":[
        {"id":"claude-haiku-4-5-20251001"},
        {"id":"claude-sonnet-5","type":"model","display_name":"Sonnet 5 (Rayu)"},
        {"id":"  "}
    ]}"#;
    let rows = parse_desktop_catalog(body).expect("parse");

    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].id, "claude-sonnet-5");
    assert_eq!(rows[0].label, "Sonnet 5 (Rayu)");
    assert_eq!(rows[0].family_tier, "sonnet");
    assert!(rows[0].is_family_default);

    assert_eq!(rows[1].id, "claude-haiku-4-5-20251001");
    assert_eq!(rows[1].label, "Haiku 4.5");
    assert_eq!(rows[1].family_tier, "haiku");
    assert!(rows[1].is_family_default);
}

#[test]
fn catalog_parser_maps_the_new_bridge_slots_and_claude_models() {
    let body = r#"{"data":[
        {"id":"claude-sonnet-5","display_name":"DeepSeek Flash","anthropic_family_tier":"sonnet","is_family_default":true,"rayu_model":"deepseek-flash"},
        {"id":"claude-fable-5","display_name":"Mini Max M4","anthropic_family_tier":"fable","is_family_default":true,"rayu_model":"minimax-m4"},
        {"id":"claude-opus-5","display_name":"GLM 5.4","anthropic_family_tier":"opus","is_family_default":true,"rayu_model":"glm-5.4"},
        {"id":"claude-haiku-4-5-20251001","display_name":"GLM5.3 flash","anthropic_family_tier":"haiku","is_family_default":true,"rayu_model":"glm-5.3-flash-cloud"},
        {"id":"claude-sonnet-4-6","display_name":"qwen4-max","anthropic_family_tier":"sonnet","is_family_default":false,"rayu_model":"qwen4-max"},
        {"id":"claude-sonnet-5.5","display_name":"claude-sonnet-5-5"},
        {"id":"us.anthropic.claude-sonnet-4-6","display_name":"Sonnet 4.6"}
    ]}"#;
    let rows = parse_desktop_catalog(body).expect("parse");

    let ids: Vec<&str> = rows.iter().map(|row| row.id.as_str()).collect();
    assert_eq!(
        ids,
        [
            "claude-sonnet-5",
            "claude-fable-5",
            "claude-opus-5",
            "claude-haiku-4-5-20251001",
            "claude-sonnet-4-6",
            "claude-sonnet-5.5",
            "us.anthropic.claude-sonnet-4-6",
        ]
    );
    assert_eq!(rows[0].label, "DeepSeek Flash");
    assert_eq!(rows[0].family_tier, "sonnet");
    assert!(rows[0].is_family_default);

    assert_eq!(rows[1].label, "Mini Max M4");
    assert_eq!(rows[1].family_tier, "fable");
    assert!(rows[1].is_family_default);

    assert_eq!(rows[4].label, "qwen4-max");
    assert_eq!(rows[4].family_tier, "sonnet");
    assert!(!rows[4].is_family_default);

    assert_eq!(rows[5].label, "claude-sonnet-5-5");
    assert!(rows[5].family_tier.is_empty());
    assert!(!rows[5].is_family_default);

    assert_eq!(rows[6].label, "Sonnet 4.6");
    assert!(rows[6].family_tier.is_empty());
}

/// A v3.0.73/v3.0.74 daemon still advertises non-Claude real ids after the
/// slots. Drop them so Desktop's validator never flags the profile.
#[test]
fn catalog_parser_drops_non_claude_real_ids_from_v3074_bridges() {
    let body = r#"{"data":[
        {"id":"claude-opus-5","display_name":"DeepSeek Flash","anthropic_family_tier":"opus","is_family_default":true,"rayu_model":"deepseek-flash"},
        {"id":"claude-sonnet-5","display_name":"DeepSeek Flash","anthropic_family_tier":"sonnet","is_family_default":true,"rayu_model":"deepseek-flash"},
        {"id":"claude-haiku-4-5-20251001","display_name":"DeepSeek Flash","anthropic_family_tier":"haiku","is_family_default":true,"rayu_model":"deepseek-flash"},
        {"id":"deepseek-flash","display_name":"DeepSeek Flash"},
        {"id":"glm-5.4","display_name":"GLM 5.4"},
        {"id":"rayu-future-model-9"},
        {"id":"claude-opus-5.5","display_name":"claude-opus-5.5"},
        {"id":"claude-opus-5.5","display_name":"duplicate"}
    ]}"#;
    let rows = parse_desktop_catalog(body).expect("parse");

    let ids: Vec<&str> = rows.iter().map(|row| row.id.as_str()).collect();
    assert_eq!(
        ids,
        [
            "claude-sonnet-5",
            "claude-opus-5",
            "claude-haiku-4-5-20251001",
            "claude-opus-5.5",
        ]
    );
    assert_eq!(rows[0].label, "DeepSeek Flash");
    assert_eq!(rows[0].family_tier, "sonnet");
    assert!(rows[0].is_family_default);
    assert_eq!(rows[3].label, "claude-opus-5.5");
    assert!(rows[3].family_tier.is_empty());
}

#[test]
fn catalog_parser_returns_empty_when_only_non_claude_ids_are_present() {
    let body = r#"{"data":[{"id":"glm-5.4"},{"id":"qwen4-max"}]}"#;
    let rows = parse_desktop_catalog(body).expect("parse");
    assert!(rows.is_empty());
}

#[test]
fn catalog_parser_rejects_a_non_catalog_body() {
    let error = parse_desktop_catalog("not json").unwrap_err();
    assert!(
        format!("{error:#}").contains("decode the Desktop route catalog"),
        "unexpected error: {error:#}"
    );
}

#[test]
fn linux_guard_rejects_before_touching_the_daemon() {
    let error = ensure_supported(Os::Linux).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("only available on macOS and Windows"),
        "unexpected error: {error}"
    );
    assert!(ensure_supported(Os::Mac).is_ok());
    assert!(ensure_supported(Os::Windows).is_ok());
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn run_and_restore_fail_fast_on_linux() {
    let opts = LaunchOptions {
        model: None,
        yes: true,
        extra_args: Vec::new(),
        interactive: false,
    };
    for error in [
        run(&opts).await.unwrap_err(),
        restore(&opts).await.unwrap_err(),
    ] {
        assert!(
            error
                .to_string()
                .contains("only available on macOS and Windows"),
            "unexpected error: {error}"
        );
    }
}

#[test]
fn auto_mode_defaults_on_and_can_be_disabled() {
    assert!(auto_mode_from(None));
    for value in ["0", "false", "no", "off", " FALSE "] {
        assert!(
            !auto_mode_from(Some(value)),
            "{value} should disable auto mode"
        );
    }
    for value in ["1", "true", "yes", "on"] {
        assert!(auto_mode_from(Some(value)), "{value} should keep auto mode");
    }
}
