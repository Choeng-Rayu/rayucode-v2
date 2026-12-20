#[cfg(any(windows, unix))]
use super::build_shell_command;
use super::format_command_output;

#[test]
fn format_command_output_truncates_on_utf8_boundary() {
    let input = format!("{}é{}", "a".repeat(11_999), "b".repeat(20_000));
    let output = format_command_output(input, None);
    assert!(output.contains("output truncated:"));
    assert!(output.starts_with(&"a".repeat(11_999)));
    assert!(output.ends_with(&"b".repeat(18_000)));
}

#[test]
fn format_command_output_preserves_head_and_tail_for_test_failures() {
    let input = format!(
        "SETUP_HEADER\n{}\nFAILED tests::important_assertion (exit 1)",
        "x".repeat(40_000)
    );
    let output = format_command_output(input, Some(1));
    assert!(output.starts_with("SETUP_HEADER\n"));
    assert!(output.contains("output truncated:"));
    assert!(output.contains("FAILED tests::important_assertion"));
    assert!(output.ends_with("Exit code: 1"));
}

#[cfg(windows)]
#[tokio::test]
async fn build_shell_command_uses_cmd_and_executes_command() {
    let output = build_shell_command("echo hello-from-cmd")
        .output()
        .await
        .expect("run cmd command");
    assert!(output.status.success(), "cmd command should succeed");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.to_ascii_lowercase().contains("hello-from-cmd"),
        "unexpected stdout: {}",
        stdout
    );

    let probe_path =
        std::env::temp_dir().join(format!("rayu-cmd-quoting-probe-{}.cmd", std::process::id()));
    std::fs::write(
        &probe_path,
        concat!(
            "@echo off\r\n",
            "if \"%~1\"==\"text with spaces\" if \"%~2\"==\"\" (\r\n",
            "  echo quoted-argument-ok\r\n",
            "  exit /b 0\r\n",
            ")\r\n",
            "echo first=[%~1] second=[%~2]\r\n",
            "exit /b 1\r\n",
        ),
    )
    .expect("write cmd quoting probe");

    let quoted_command = format!("call \"{}\" \"text with spaces\"", probe_path.display());
    let quoted_output = build_shell_command(&quoted_command)
        .output()
        .await
        .expect("run cmd quoting probe");
    let _ = std::fs::remove_file(&probe_path);
    let quoted_stdout = String::from_utf8_lossy(&quoted_output.stdout);
    let quoted_stderr = String::from_utf8_lossy(&quoted_output.stderr);
    assert!(
        quoted_output.status.success(),
        "quoted argument should remain one child-process argument; stdout={quoted_stdout:?} stderr={quoted_stderr:?}"
    );
    assert!(
        quoted_stdout.contains("quoted-argument-ok"),
        "unexpected quoted-command stdout: {quoted_stdout}"
    );
}

#[cfg(unix)]
#[test]
fn build_shell_command_uses_disk_backed_scratch_directory() {
    // Keep RAYU_HOME stable until the final directory assertion. Running
    // synchronously avoids holding the environment MutexGuard across await.
    let _env_lock = crate::storage::lock_test_env();
    let expected = super::tool_scratch_dir().expect("rayu scratch directory");
    let output = build_shell_command("printf '%s\\n%s\\n' \"$TMPDIR\" \"$RAYU_SCRATCH_DIR\"")
        .as_std_mut()
        .output()
        .expect("run bash command");
    assert!(output.status.success(), "bash command should succeed");
    let stdout = String::from_utf8(output.stdout).expect("utf-8 scratch paths");
    let paths = stdout.lines().collect::<Vec<_>>();
    let expected = expected.to_string_lossy().into_owned();
    assert_eq!(paths, vec![expected.as_str(), expected.as_str()]);
    assert!(std::path::Path::new(&expected).is_dir());
}

#[test]
fn non_interactive_env_excludes_posix_binaries_on_windows() {
    let win_env = super::non_interactive_env_entries(true);
    assert!(win_env.contains(&("GIT_TERMINAL_PROMPT", "0")));
    assert!(win_env.contains(&("GCM_INTERACTIVE", "never")));
    assert!(win_env.contains(&("SSH_ASKPASS_REQUIRE", "never")));
    assert!(win_env.contains(&("NPM_CONFIG_YES", "true")));
    assert!(win_env.contains(&("PIP_NO_INPUT", "1")));
    assert!(win_env.contains(&("PAGER", "")));
    assert!(win_env.contains(&("GIT_PAGER", "")));
    assert!(win_env.contains(&("GH_PAGER", "")));
    assert!(win_env.contains(&("AWS_PAGER", "")));
    assert!(
        !win_env.iter().any(|(key, _)| *key == "GIT_ASKPASS"),
        "Windows must not set GIT_ASKPASS=true (no POSIX true binary)"
    );
    assert!(
        !win_env.iter().any(|(_, value)| *value == "cat"),
        "Windows must not set PAGER/GIT_PAGER=cat (no POSIX cat binary in %PATH%)"
    );

    let unix_env = super::non_interactive_env_entries(false);
    assert!(unix_env.contains(&("GIT_ASKPASS", "true")));
    assert!(unix_env.contains(&("PAGER", "cat")));
    assert!(unix_env.contains(&("GIT_PAGER", "cat")));
}

#[cfg(windows)]
#[tokio::test]
async fn build_shell_command_sets_non_interactive_env_and_scratch_on_windows() {
    let output = build_shell_command(
        "echo prompt=%GIT_TERMINAL_PROMPT% gcm=%GCM_INTERACTIVE% askpass=%GIT_ASKPASS% scratch=%RAYU_SCRATCH_DIR% temp=%TEMP% tmp=%TMP%",
    )
    .output()
    .await
    .expect("run cmd env probe");
    assert!(output.status.success(), "cmd env probe should succeed");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("prompt=0"), "stdout={stdout:?}");
    assert!(stdout.contains("gcm=never"), "stdout={stdout:?}");
    assert!(
        !stdout.contains("askpass=true"),
        "GIT_ASKPASS=true must not be set on Windows; stdout={stdout:?}"
    );
    assert!(
        !stdout.contains("scratch=%RAYU_SCRATCH_DIR%"),
        "RAYU_SCRATCH_DIR should be populated on Windows; stdout={stdout:?}"
    );
    let expected = super::tool_scratch_dir().expect("rayu scratch directory");
    let expected = expected.to_string_lossy();
    assert!(
        stdout.contains(&format!("temp={expected}")),
        "TEMP should point at the scratch dir on Windows; stdout={stdout:?}"
    );
    assert!(
        stdout.contains(&format!("tmp={expected}")),
        "TMP should point at the scratch dir on Windows; stdout={stdout:?}"
    );
}

#[cfg(windows)]
#[tokio::test]
async fn build_shell_command_redirection_keeps_native_encoding() {
    let probe_path =
        std::env::temp_dir().join(format!("rayu-cmd-redirect-{}.txt", std::process::id()));
    let _ = std::fs::remove_file(&probe_path);
    let command = format!("echo plain-native>\"{}\"", probe_path.display());
    let output = build_shell_command(&command)
        .output()
        .await
        .expect("run cmd redirect");
    assert!(output.status.success(), "cmd redirect should succeed");
    let bytes = std::fs::read(&probe_path).expect("read redirected file");
    let _ = std::fs::remove_file(&probe_path);
    assert!(
        bytes.windows(12).any(|window| window == b"plain-native")
            && bytes.ends_with(b"\r\n")
            && !bytes.contains(&0),
        "cmd redirection must stay in native single-byte encoding, not implicit UTF-16LE: {bytes:?}"
    );
}
