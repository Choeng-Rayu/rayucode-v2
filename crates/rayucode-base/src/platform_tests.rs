use super::*;

#[cfg(target_os = "linux")]
#[test]
fn is_process_running_excludes_unreaped_zombies() {
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    assert!(is_process_running(std::process::id()));
    let mut child = Command::new("sh")
        .args(["-c", "exit 0"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn short-lived child");
    let pid = child.id();
    // Do not call try_wait: that would reap the zombie and miss the regression.
    let deadline = Instant::now() + Duration::from_secs(2);
    while is_process_running(pid) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    let reported_running = is_process_running(pid);
    let pid_still_exists = unsafe { libc::kill(pid as i32, 0) == 0 };
    let status = child.wait().expect("reap test child");
    assert!(status.success());
    assert!(
        pid_still_exists,
        "the assertion must exercise an unreaped PID"
    );
    assert!(!reported_running, "an exited zombie cannot serve requests");
}

#[test]
fn desired_nofile_soft_limit_only_raises_when_possible() {
    assert_eq!(desired_nofile_soft_limit(1024, 524_288, 8192), Some(8192));
    assert_eq!(desired_nofile_soft_limit(8192, 524_288, 8192), None);
    assert_eq!(desired_nofile_soft_limit(1024, 4096, 8192), Some(4096));
}

#[cfg(unix)]
#[test]
fn spawn_detached_creates_new_session() {
    use tempfile::NamedTempFile;

    let output = NamedTempFile::new().expect("temp file");
    let output_path = output.path().to_string_lossy().to_string();
    let parent_sid = unsafe { libc::getsid(0) };

    let mut cmd = std::process::Command::new("sh");
    cmd.arg("-c")
        .arg("ps -o sid= -p $$ > \"$RAYU_TEST_OUTPUT\"")
        .env("RAYU_TEST_OUTPUT", &output_path)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());

    let mut child = super::spawn_detached(&mut cmd).expect("spawn detached child");
    let status = child.wait().expect("wait for child");
    assert!(status.success(), "child should exit successfully");

    let child_sid = std::fs::read_to_string(&output_path)
        .expect("read child sid")
        .trim()
        .parse::<u32>()
        .expect("parse child sid");

    assert_eq!(
        child_sid,
        child.id(),
        "detached child should lead its own session"
    );
    assert_ne!(
        child_sid as i32, parent_sid,
        "detached child should not share parent session"
    );
}

#[cfg(windows)]
#[test]
fn is_process_running_reports_exited_children_as_stopped() {
    use std::process::{Command, Stdio};
    use std::time::Duration;

    let mut cmd = Command::new("cmd.exe");
    cmd.args(["/C", "ping -n 3 127.0.0.1 >NUL"])
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    let mut child = cmd.spawn().expect("spawn child");
    let pid = child.id();
    assert!(
        super::is_process_running(pid),
        "child should initially be running"
    );

    let status = child.wait().expect("wait for child");
    assert!(status.success(), "child should exit successfully");
    std::thread::sleep(Duration::from_millis(100));

    assert!(
        !super::is_process_running(pid),
        "exited child should not be reported as running"
    );
}

#[cfg(windows)]
#[test]
fn signal_detached_process_group_terminates_descendant_tree() {
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    let temp = tempfile::tempdir().expect("temp dir");
    let ready_path = temp.path().join("child-ready.txt");
    let survived_path = temp.path().join("child-survived.txt");
    let child_script_path = temp.path().join("child.cmd");
    let parent_script_path = temp.path().join("parent.cmd");
    let child_script = concat!(
        "@echo off\r\n",
        "echo ready>\"%~dp0child-ready.txt\"\r\n",
        "ping -n 6 127.0.0.1 >NUL\r\n",
        "echo survived>\"%~dp0child-survived.txt\"\r\n"
    );
    let parent_script = concat!(
        "@echo off\r\n",
        "start \"\" /B cmd.exe /D /C \"\"%~dp0child.cmd\"\"\r\n",
        "ping -n 30 127.0.0.1 >NUL\r\n"
    );
    std::fs::write(&child_script_path, child_script).expect("write child command script");
    std::fs::write(&parent_script_path, parent_script).expect("write parent command script");
    let mut cmd = Command::new("cmd.exe");
    cmd.args(["/D", "/C"])
        .arg(&parent_script_path)
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    let mut parent = super::spawn_detached(&mut cmd).expect("spawn detached process tree");
    let parent_pid = parent.id();
    let deadline = Instant::now() + Duration::from_secs(10);
    while !ready_path.exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(ready_path.exists(), "descendant should report ready");
    assert!(super::is_process_running(parent_pid));

    super::signal_detached_process_group(parent_pid, 0).expect("terminate process tree");
    let deadline = Instant::now() + Duration::from_secs(10);
    while super::is_process_running(parent_pid) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    let _ = parent.wait();

    assert!(!super::is_process_running(parent_pid), "parent should stop");
    std::thread::sleep(Duration::from_secs(6));
    assert!(
        !survived_path.exists(),
        "descendant should not survive termination of the detached process tree"
    );
}

#[cfg(windows)]
#[test]
fn spawn_background_replacement_process_returns_without_waiting_for_child_exit() {
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    let mut cmd = Command::new("cmd.exe");
    cmd.args(["/C", "ping -n 4 127.0.0.1 >NUL"])
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    let start = Instant::now();
    let mut child = super::spawn_background_replacement_process(&mut cmd)
        .expect("spawn background replacement process should succeed");
    let elapsed = start.elapsed();

    assert!(
        elapsed < Duration::from_secs(1),
        "background replacement spawn should not block, took {:?}",
        elapsed
    );
    assert!(
        child.try_wait().expect("poll child status").is_none(),
        "background replacement child should still be running immediately after spawn"
    );

    child.kill().ok();
    let _ = child.wait();
}

#[cfg(windows)]
#[test]
fn run_foreground_replacement_process_waits_for_child_and_propagates_exit_code() {
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    let mut cmd = Command::new("cmd.exe");
    cmd.args(["/C", "ping -n 2 127.0.0.1 >NUL & exit /B 42"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    let start = Instant::now();
    let status = super::run_foreground_replacement_process(&mut cmd)
        .expect("foreground replacement should run and wait for child");
    let elapsed = start.elapsed();

    assert!(
        elapsed >= Duration::from_millis(500),
        "foreground replacement must wait for child exit instead of returning immediately (took {:?})",
        elapsed
    );
    assert_eq!(
        status.code(),
        Some(42),
        "foreground replacement must propagate the replacement child's exit code"
    );
}

#[test]
fn windows_cmd_shell_raw_arg_wraps_command_preserving_inner_quotes() {
    assert_eq!(
        super::windows_cmd_shell_raw_arg(r#"gh issue create --title "hello world""#),
        r#""gh issue create --title "hello world"""#
    );
}

#[test]
fn env_value_case_insensitive_finds_mixed_case_and_prefers_exact() {
    let mut env = std::collections::HashMap::new();
    env.insert("Path".to_string(), r"C:\Windows\System32".to_string());
    assert_eq!(
        super::env_value_case_insensitive(&env, "PATH"),
        Some(r"C:\Windows\System32")
    );
    env.insert("PATH".to_string(), r"C:\Custom".to_string());
    assert_eq!(
        super::env_value_case_insensitive(&env, "PATH"),
        Some(r"C:\Custom")
    );
}

#[test]
fn split_windows_path_env_strips_quotes_and_empties() {
    let dirs = super::split_windows_path_env(
        r#" ; "C:\Program Files\nodejs" ; C:\Users\me\AppData\Roaming\npm ;; "#,
    );
    assert_eq!(
        dirs,
        vec![
            std::path::PathBuf::from(r"C:\Program Files\nodejs"),
            std::path::PathBuf::from(r"C:\Users\me\AppData\Roaming\npm"),
        ]
    );
}

#[test]
fn quote_windows_cmd_arg_escapes_spaces_backslashes_metachars_and_rejects_injection() {
    assert_eq!(super::quote_windows_cmd_arg("-y").unwrap(), "-y");
    assert_eq!(
        super::quote_windows_cmd_arg("@modelcontextprotocol/server-filesystem").unwrap(),
        "@modelcontextprotocol/server-filesystem"
    );
    assert_eq!(super::quote_windows_cmd_arg("").unwrap(), "\"\"");
    assert_eq!(
        super::quote_windows_cmd_arg(r"C:\Users\Alice Smith\repo").unwrap(),
        r#""C:\Users\Alice Smith\repo""#
    );
    assert_eq!(
        super::quote_windows_cmd_arg(r"C:\Users\Alice Smith\repo\").unwrap(),
        r#""C:\Users\Alice Smith\repo\\""#
    );
    assert_eq!(
        super::quote_windows_cmd_arg("a&b|c(d)").unwrap(),
        "\"a&b|c(d)\""
    );
    assert_eq!(
        super::quote_windows_cmd_arg(r"C:\foo\%USER%\bar").unwrap(),
        r#""C:\foo\\"^%"USER"^%"\bar""#
    );
    assert_eq!(
        super::quote_windows_cmd_arg("%PATH%").unwrap(),
        r#"^%"PATH"^%"#
    );
    assert_eq!(
        super::quote_windows_cmd_arg(r#"{"a":"b"}"#).unwrap(),
        r#""{\"a\":\"b\"}""#
    );

    // Reject control chars and unsafe quote/operator combinations (CVE-2024-24576 class).
    for bad in [
        "line1\nline2",
        "line1\rline2",
        "nul\0byte",
        "unbalanced\"quote",
        r#"foo" & calc.exe & "bar"#,
        r#"{"url":"https://x?a=1&b=2"}"#,
    ] {
        let err = super::quote_windows_cmd_arg(bad).expect_err(&format!("must reject {bad:?}"));
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
    }
}

#[test]
fn resolve_windows_stdio_launch_prefers_pathext_and_wraps_cmd_shims() {
    let dir1 = tempfile::tempdir().expect("dir1");
    let dir2 = tempfile::tempdir().expect("dir2");

    // Simulate Node.js install: extensionless POSIX bash shim `npx` next to `npx.cmd`.
    std::fs::write(dir1.path().join("npx"), "#!/usr/bin/env bash\n").expect("write posix shim");
    std::fs::write(dir1.path().join("npx.cmd"), "@echo off\r\n").expect("write npx.cmd");
    // Both `.exe` and `.cmd` in dir1: `.exe` wins under default PATHEXT order.
    std::fs::write(dir1.path().join("tool.exe"), "mz").expect("write tool.exe");
    std::fs::write(dir1.path().join("tool.cmd"), "@echo off\r\n").expect("write tool.cmd");
    // `.cmd` in earlier dir beats `.exe` in later dir.
    std::fs::write(dir1.path().join("shim.cmd"), "@echo off\r\n").expect("write shim.cmd");
    std::fs::write(dir2.path().join("shim.exe"), "mz").expect("write shim.exe");
    std::fs::write(dir2.path().join("node.exe"), "mz").expect("write node.exe");

    let path_dirs = vec![dir1.path().to_path_buf(), dir2.path().to_path_buf()];
    let pathext = Some(".COM;.EXE;.BAT;.CMD");

    let npx_launch = super::resolve_windows_stdio_launch_in_dirs(
        "npx",
        &[
            "-y".to_string(),
            "@mcp/server".to_string(),
            r"C:\My Folder\".to_string(),
        ],
        None,
        &path_dirs,
        pathext,
    )
    .expect("resolve npx");
    let expected_npx_path = dir1
        .path()
        .join("npx.cmd")
        .to_string_lossy()
        .replace('/', "\\");
    assert_eq!(
        npx_launch,
        super::WindowsStdioLaunch::CmdBatch {
            raw_command_line: format!(r#""{expected_npx_path}" -y @mcp/server "C:\My Folder\\""#),
        }
    );

    let node_launch = super::resolve_windows_stdio_launch_in_dirs(
        "node",
        &["server.js".to_string()],
        None,
        &path_dirs,
        pathext,
    )
    .expect("resolve node");
    assert_eq!(
        node_launch,
        super::WindowsStdioLaunch::Direct {
            program: dir2.path().join("node.exe"),
            args: vec!["server.js".to_string()],
        }
    );

    let tool_launch =
        super::resolve_windows_stdio_launch_in_dirs("tool", &[], None, &path_dirs, pathext)
            .expect("resolve tool");
    assert_eq!(
        tool_launch,
        super::WindowsStdioLaunch::Direct {
            program: dir1.path().join("tool.exe"),
            args: vec![],
        }
    );

    let shim_launch =
        super::resolve_windows_stdio_launch_in_dirs("shim", &[], None, &path_dirs, pathext)
            .expect("resolve shim");
    assert!(matches!(
        shim_launch,
        super::WindowsStdioLaunch::CmdBatch { .. }
    ));

    // Explicit forward-slash `.cmd` path is normalized to backslashes for cmd.exe.
    let explicit_cmd = super::resolve_windows_stdio_launch_in_dirs(
        "C:/Program Files/nodejs/npx.cmd",
        &["-y".to_string()],
        None,
        &[],
        pathext,
    )
    .expect("resolve explicit cmd");
    assert_eq!(
        explicit_cmd,
        super::WindowsStdioLaunch::CmdBatch {
            raw_command_line: r#""C:\Program Files\nodejs\npx.cmd" -y"#.to_string(),
        }
    );

    // Relative extensionless path resolves `.bat` against working_dir.
    let script_dir = dir1.path().join("scripts");
    std::fs::create_dir_all(&script_dir).expect("create scripts dir");
    std::fs::write(script_dir.join("mcp.bat"), "@echo off\r\n").expect("write mcp.bat");
    let rel_launch = super::resolve_windows_stdio_launch_in_dirs(
        "scripts/mcp",
        &["--stdio".to_string()],
        Some(dir1.path()),
        &[],
        pathext,
    )
    .expect("resolve relative bat");
    assert_eq!(
        rel_launch,
        super::WindowsStdioLaunch::CmdBatch {
            raw_command_line: r#""scripts\mcp.bat" --stdio"#.to_string(),
        }
    );
}

#[test]
fn build_windows_start_command_quotes_query_urls_safely() {
    assert_eq!(
        super::build_windows_start_command("chrome", None).unwrap(),
        r#"start "" chrome"#
    );
    assert_eq!(
        super::build_windows_start_command(
            "firefox",
            Some("https://rayucode.com/cli-login?port=1234&state=a%20b")
        )
        .unwrap(),
        r#"start "" firefox "https://rayucode.com/cli-login?port=1234&state=a"^%"20b""#
    );
}
