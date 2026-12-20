//! Windows spawn checks that run on every platform.
//!
//! The Windows tests in `lib.rs` are all `cfg(not(unix))`, so none of them run
//! in this repo's Linux CI or on a Linux dev box. That blind spot is what let
//! the in-app spawn stub sit unnoticed off Unix (#715). Anything checkable
//! without a Windows host belongs here instead.

#[cfg(windows)]
use super::parse_hook_command;
use super::{
    TerminalCommand, build_spawn_command, expand_home_with_home, spawn_command_with_candidates,
    windows_command_line, windows_resume_terminal_candidates_with,
};
use std::path::{Path, PathBuf};

/// #715: the in-app resume spawn was a no-op off Unix, so the Windows
/// command line it *would* build was never exercised anywhere that runs.
///
/// The existing Windows coverage is `cfg(not(unix))`, so it never runs in
/// this repo's Linux CI or on a maintainer's Linux box. `windows_command_line`
/// is compiled under `test` on every platform, so pin the resume invocation
/// here where it will actually be checked.
#[test]
fn windows_command_line_quotes_a_resume_invocation_on_every_platform() {
    let line = windows_command_line(&[
        r"C:\Program Files\rayu\rayu.exe".to_string(),
        "--resume".to_string(),
        "session_penguin_123".to_string(),
    ]);

    // The exe path contains a space, so it must be quoted or cmd.exe would
    // treat "C:\Program" as the program.
    assert!(
        line.contains(r#""C:\Program Files\rayu\rayu.exe""#),
        "unquoted program path would break on a default Windows install: {line}"
    );
    assert!(line.contains("--resume"), "{line}");
    assert!(line.contains("session_penguin_123"), "{line}");
    // Session ids are safe, so they must not be needlessly quoted.
    assert!(
        !line.contains(r#""--resume""#),
        "quoting flags changes cmd.exe parsing: {line}"
    );
}

#[test]
fn configured_windows_terminal_precedes_shared_fallback_candidates() {
    let candidates = windows_resume_terminal_candidates_with(Some("cmd".into()), None);
    assert_eq!(candidates.first().map(String::as_str), Some("cmd"));
    assert!(candidates.contains(&"cmd".to_string()));
}

#[test]
fn cmd_only_fallback_builds_the_windows_start_command_with_runtime_identity() {
    let command = TerminalCommand::new(
        r"C:\Program Files\rayu\rayu.exe",
        vec!["--fresh-spawn".into(), "--resume".into(), "ses_cmd".into()],
    )
    .title("cmd fallback")
    .runtime_env(vec![("RAYU_SOCKET".into(), r"C:\connected.sock".into())]);
    let cmd = build_spawn_command("cmd", &command, Path::new(r"C:\work"))
        .expect("cmd fallback invocation");
    assert_eq!(cmd.get_program().to_string_lossy(), "cmd");
    let args = cmd
        .get_args()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    assert_eq!(&args[..5], ["/C", "start", "cmd fallback", "cmd.exe", "/K"]);
    assert!(args[5].contains(r#""C:\Program Files\rayu\rayu.exe""#));
    assert!(args[5].contains("--resume ses_cmd"));
    assert_eq!(
        cmd.get_envs()
            .find(|(key, _)| *key == "RAYU_SOCKET")
            .and_then(|(_, value)| value)
            .map(|value| value.to_string_lossy().into_owned())
            .as_deref(),
        Some(r"C:\connected.sock")
    );
}

#[test]
fn production_shared_launcher_honors_configured_terminal_before_cmd_fallback() {
    let candidates = windows_resume_terminal_candidates_with(Some("wt".into()), None);
    assert_eq!(candidates.first().map(String::as_str), Some("wt"));
    let expected_attempts = candidates.clone();
    let mut attempted = Vec::new();
    let command = TerminalCommand::new("rayu.exe", vec!["--resume".into()]);
    let result =
        spawn_command_with_candidates(&command, Path::new(r"C:\work"), candidates, |candidate| {
            attempted.push(candidate.get_program().to_string_lossy().into_owned());
            if candidate.get_program() == "cmd" {
                Ok(())
            } else {
                Err(std::io::Error::from(std::io::ErrorKind::NotFound))
            }
        })
        .unwrap();
    assert!(result);
    assert_eq!(attempted, expected_attempts);
}

#[test]
fn windows_tilde_backslash_home_expands_only_on_windows() {
    let home = Path::new(r"C:\Users\ExampleUser");
    let mut expected = home.to_path_buf();
    expected.push("bin");
    expected.push("rayu-hook.exe");
    assert_eq!(
        expand_home_with_home(r"~\bin\rayu-hook.exe", Some(home), true),
        expected
    );

    let mut mixed = home.to_path_buf();
    mixed.push("bin");
    mixed.push("rayu-hook.exe");
    assert_eq!(
        expand_home_with_home(r"~\bin/rayu-hook.exe", Some(home), true),
        mixed
    );

    assert_eq!(
        expand_home_with_home(r"~\bin\rayu-hook.exe", Some(home), false),
        PathBuf::from(r"~\bin\rayu-hook.exe")
    );
    assert_eq!(
        expand_home_with_home(r"~\bin\rayu-hook.exe", None, true),
        PathBuf::from(r"~\bin\rayu-hook.exe")
    );
    assert_eq!(
        expand_home_with_home("~/bin/rayu-hook", Some(Path::new("/home/cheng")), false),
        Path::new("/home/cheng").join("bin/rayu-hook")
    );
}

#[cfg(windows)]
#[test]
fn windows_hook_command_preserves_native_paths_quotes_and_unicode() {
    assert_eq!(
        parse_hook_command(r"C:\Users\ExampleUser\.rayu\hooks\router.exe --flag").unwrap(),
        vec![r"C:\Users\ExampleUser\.rayu\hooks\router.exe", "--flag"]
    );
    assert_eq!(
        parse_hook_command(
            r#""C:\Program Files\Rayu\hook.exe" --label "two words" --path C:\Users\ExampleUser\"#
        )
        .unwrap(),
        vec![
            r"C:\Program Files\Rayu\hook.exe",
            "--label",
            "two words",
            "--path",
            r"C:\Users\ExampleUser\",
        ]
    );
    assert_eq!(
        parse_hook_command(r#"hook "a \"b\" c""#).unwrap(),
        vec!["hook", r#"a "b" c"#]
    );
    assert_eq!(
        parse_hook_command(r#"C:\工具\hook.exe "参数 🧪" 日本語"#).unwrap(),
        vec![r"C:\工具\hook.exe", "参数 🧪", "日本語"]
    );
}

#[cfg(windows)]
#[test]
fn windows_hook_command_rejects_empty_nul_and_missing_program() {
    assert!(parse_hook_command("").is_err());
    assert!(parse_hook_command("   \t ").is_err());
    assert!(parse_hook_command("hook\0arg").is_err());
    assert!(parse_hook_command(r#""""#).is_err());
}
