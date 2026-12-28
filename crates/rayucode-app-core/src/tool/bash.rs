use super::{BACKGROUND_SERVER_GUIDANCE, BACKGROUND_WAIT_GUIDANCE, Tool, ToolContext, ToolOutput};
use crate::background::TaskResult;
use crate::bus::{
    BackgroundTaskProgress, BackgroundTaskProgressKind, BackgroundTaskProgressSource,
};
use crate::util::truncate_str;
use anyhow::Result;
use async_trait::async_trait;
use chrono::Utc;
use serde::Deserialize;
use serde_json::{Value, json};
#[cfg(unix)]
use std::fs::OpenOptions;
use std::path::Path;
#[cfg(unix)]
use std::process::Command as StdCommand;
use std::process::Stdio;
use std::sync::LazyLock;
use std::time::Duration;
#[cfg(unix)]
use std::time::Instant;
#[cfg(unix)]
use tokio::io::AsyncReadExt;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command as TokioCommand;

const MAX_OUTPUT_LEN: usize = 30000;
const DEFAULT_TIMEOUT_MS: u64 = 120000;
const PROGRESS_MARKER_PREFIX: &str = "RAYU_PROGRESS ";
const CHECKPOINT_MARKER_PREFIX: &str = "RAYU_CHECKPOINT ";
const BASH_TOOL_DESCRIPTION: &str = "Run non-interactive bash (120s default, 600s max). Prefer agentgrep/rg: use `agentgrep` first. Use `rg --hidden --no-ignore` for hidden/ignored files. Use `read` for files and `edit`/`apply_patch`/`write` for edits. Quote spaced paths and use `$RAYU_SCRATCH_DIR` for temp files. Set `run_in_background: true` and wait with `bg` for long commands. Get authorization for destructive shortcuts and `--no-verify`.";
const WINDOWS_SHELL_TOOL_DESCRIPTION: &str = "Run a non-interactive Windows cmd.exe command (compatibility name `bash`; default timeout 120s, max 600s). Use cmd.exe syntax, not Bash. Prefer dedicated tools (`read`, `agentgrep`, `edit`, `apply_patch`, `write`) over shell file manipulation, and use `run_in_background: true` with `bg action=\"wait\"` instead of sleep loops.";

#[cfg(windows)]
#[path = "bash_windows_decode.rs"]
mod windows_decode;

#[cfg(unix)]
fn shell_single_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\"'\"'"))
}

/// Route ordinary `cargo` invocations (including those inside child scripts)
/// through the repository wrapper. Besides applying the project's build policy,
/// that wrapper appends real action timings to rust-actions.jsonl.
#[cfg(unix)]
fn wrap_repo_cargo_commands(command: &str, working_dir: Option<&Path>) -> Option<String> {
    let working_dir = working_dir?;
    let repo = crate::build::find_repo_in_ancestors(working_dir)?;
    let wrapper = repo.join("scripts").join("dev_cargo.sh");
    if !wrapper.is_file() {
        return None;
    }

    Some(format!(
        r#"export RAYU_DEV_CARGO_SCRIPT={wrapper}
cargo() {{
  if [[ "${{RAYU_IN_DEV_CARGO:-0}}" == "1" ]]; then
    command cargo "$@"
  else
    RAYU_IN_DEV_CARGO=1 "$RAYU_DEV_CARGO_SCRIPT" "$@"
  fi
}}
export -f cargo
{command}"#,
        wrapper = shell_single_quote(&wrapper.to_string_lossy()),
    ))
}

/// Build a clear timeout message. The `timeout` param is in milliseconds, which
/// agents frequently mistake for seconds (e.g. passing 1000 thinking it means
/// 1000s when it is 1s). Spell out the seconds equivalent and, for suspiciously
/// short timeouts, hint that the unit is milliseconds so the next attempt uses a
/// sane value instead of repeating the same mistake.
fn timeout_message(timeout_ms: u64) -> String {
    let secs = timeout_ms as f64 / 1000.0;
    let mut msg = format!("Command timed out after {}ms ({:.1}s)", timeout_ms, secs);
    if timeout_ms <= 5000 {
        msg.push_str(
            ". Note: the `timeout` parameter is in MILLISECONDS, not seconds. \
             If you meant a longer limit, pass a larger value (e.g. 600000 = 10min) or omit `timeout`.",
        );
    }
    msg
}

fn progress_ratio_regex() -> Result<&'static regex::Regex> {
    static REGEX: LazyLock<Result<regex::Regex, regex::Error>> = LazyLock::new(|| {
        regex::Regex::new(
            r"(?i)\b(?P<current>\d{1,6})\s*/\s*(?P<total>\d{1,6})\b(?:\s*(?P<unit>tests?|steps?|files?|items?|cases?|tasks?|targets?|chunks?|batches?|examples?|crates?|modules?|packages?|workers?))?",
        )
    });
    REGEX
        .as_ref()
        .map_err(|err| anyhow::anyhow!("invalid progress ratio regex: {err}"))
}

fn progress_of_regex() -> Result<&'static regex::Regex> {
    static REGEX: LazyLock<Result<regex::Regex, regex::Error>> = LazyLock::new(|| {
        regex::Regex::new(
            r"(?i)\b(?P<current>\d{1,6})\s+of\s+(?P<total>\d{1,6})\b(?:\s+(?P<unit>tests?|steps?|files?|items?|cases?|tasks?|targets?|chunks?|batches?|examples?|crates?|modules?|packages?|workers?))?",
        )
    });
    REGEX
        .as_ref()
        .map_err(|err| anyhow::anyhow!("invalid progress-of regex: {err}"))
}

fn progress_byte_ratio_regex() -> Result<&'static regex::Regex> {
    static REGEX: LazyLock<Result<regex::Regex, regex::Error>> = LazyLock::new(|| {
        regex::Regex::new(
            r"(?i)\b(?P<current>\d+(?:\.\d+)?)\s*/\s*(?P<total>\d+(?:\.\d+)?)\s*(?P<unit>bytes?|[kmgt]i?b)\b",
        )
    });
    REGEX
        .as_ref()
        .map_err(|err| anyhow::anyhow!("invalid progress byte-ratio regex: {err}"))
}

fn progress_percent_regex() -> Result<&'static regex::Regex> {
    static REGEX: LazyLock<Result<regex::Regex, regex::Error>> =
        LazyLock::new(|| regex::Regex::new(r"(?i)\b(?P<percent>100|[1-9]?\d)\s*%"));
    REGEX
        .as_ref()
        .map_err(|err| anyhow::anyhow!("invalid progress percent regex: {err}"))
}

#[derive(Deserialize)]
struct ProgressMarker {
    #[serde(default)]
    percent: Option<f32>,
    #[serde(default)]
    message: Option<String>,
    #[serde(default)]
    current: Option<u64>,
    #[serde(default)]
    total: Option<u64>,
    #[serde(default)]
    unit: Option<String>,
    #[serde(default)]
    eta_seconds: Option<u64>,
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    checkpoint: Option<bool>,
}

fn task_id_from_output_path(path: &Path) -> Option<&str> {
    path.file_stem()?.to_str()
}

fn parse_progress_kind(kind: Option<&str>) -> BackgroundTaskProgressKind {
    match kind {
        Some("indeterminate") => BackgroundTaskProgressKind::Indeterminate,
        _ => BackgroundTaskProgressKind::Determinate,
    }
}

fn summarize_background_command(description: Option<&str>, command: &str) -> String {
    if let Some(description) = description
        .map(str::trim)
        .filter(|description| !description.is_empty())
    {
        // Narrow panels shorten it further.
        const MAX: usize = 48;
        if description.len() <= MAX {
            return description.to_string();
        }
        return format!("{}…", truncate_str(description, MAX).trim_end());
    }

    let trimmed = command.trim();
    if trimmed.is_empty() {
        return "bash".to_string();
    }

    let tokens: Vec<&str> = trimmed.split_whitespace().collect();
    let start = tokens
        .iter()
        .position(|token| !token.contains('='))
        .unwrap_or(0);
    let tokens = &tokens[start..];
    if tokens.is_empty() {
        return truncate_str(trimmed, 28).to_string();
    }

    let label = match tokens {
        ["python" | "python3" | "bash" | "sh" | "node", script, ..] => std::path::Path::new(script)
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or(script)
            .to_string(),
        ["cargo", subcommand, ..] => format!("cargo {}", subcommand),
        ["npm" | "pnpm" | "yarn", command, script, ..] if *command == "run" => {
            format!("{} {} {}", tokens[0], command, script)
        }
        [first, second, ..] => format!("{} {}", first, second),
        [first] => first.to_string(),
        [] => "bash".to_string(),
    };

    truncate_str(&label, 28).to_string()
}

fn parse_progress_marker_with_checkpoint(line: &str) -> Option<(BackgroundTaskProgress, bool)> {
    let payload = line.trim().strip_prefix(PROGRESS_MARKER_PREFIX)?.trim();
    let marker: ProgressMarker = serde_json::from_str(payload).ok()?;
    let is_checkpoint =
        marker.checkpoint.unwrap_or(false) || matches!(marker.kind.as_deref(), Some("checkpoint"));
    let kind = if marker.percent.is_some()
        || matches!((marker.current, marker.total), (_, Some(total)) if total > 0)
    {
        BackgroundTaskProgressKind::Determinate
    } else {
        parse_progress_kind(marker.kind.as_deref())
    };

    Some((
        BackgroundTaskProgress {
            kind,
            percent: marker.percent,
            message: marker.message,
            current: marker.current,
            total: marker.total,
            unit: marker.unit,
            eta_seconds: marker.eta_seconds,
            updated_at: Utc::now().to_rfc3339(),
            source: BackgroundTaskProgressSource::Reported,
        }
        .normalize(),
        is_checkpoint,
    ))
}

#[cfg(all(test, unix))]
fn parse_progress_marker(line: &str) -> Option<BackgroundTaskProgress> {
    parse_progress_marker_with_checkpoint(line).map(|(progress, _)| progress)
}

fn parse_checkpoint_marker(line: &str) -> Option<BackgroundTaskProgress> {
    let payload = line.trim().strip_prefix(CHECKPOINT_MARKER_PREFIX)?.trim();
    let marker: ProgressMarker = serde_json::from_str(payload).unwrap_or_else(|_| ProgressMarker {
        percent: None,
        message: Some(payload.to_string()),
        current: None,
        total: None,
        unit: None,
        eta_seconds: None,
        kind: Some("checkpoint".to_string()),
        checkpoint: Some(true),
    });

    Some(
        BackgroundTaskProgress {
            kind: BackgroundTaskProgressKind::Indeterminate,
            percent: marker.percent,
            message: marker.message,
            current: marker.current,
            total: marker.total,
            unit: marker.unit,
            eta_seconds: marker.eta_seconds,
            updated_at: Utc::now().to_rfc3339(),
            source: BackgroundTaskProgressSource::Reported,
        }
        .normalize(),
    )
}

fn progress_message_from_line(line: &str, matched_fragment: &str) -> Option<String> {
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case(matched_fragment.trim()) {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn progress_from_counts(
    trimmed: &str,
    matched: &str,
    current: u64,
    total: u64,
    unit: Option<String>,
) -> Option<BackgroundTaskProgress> {
    if total < 2 || current > total {
        return None;
    }

    Some(
        BackgroundTaskProgress {
            kind: BackgroundTaskProgressKind::Determinate,
            percent: None,
            message: progress_message_from_line(trimmed, matched),
            current: Some(current),
            total: Some(total),
            unit,
            eta_seconds: None,
            updated_at: Utc::now().to_rfc3339(),
            source: BackgroundTaskProgressSource::ParsedOutput,
        }
        .normalize(),
    )
}

pub(super) fn parse_heuristic_progress(line: &str) -> Result<Option<BackgroundTaskProgress>> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }

    if let Some(captures) = progress_byte_ratio_regex()?.captures(trimmed) {
        let current = captures
            .name("current")
            .and_then(|m| m.as_str().parse::<f64>().ok());
        let total = captures
            .name("total")
            .and_then(|m| m.as_str().parse::<f64>().ok());
        if let (Some(current), Some(total), Some(matched)) = (current, total, captures.get(0))
            && total > 0.0
            && current <= total
        {
            return Ok(Some(
                BackgroundTaskProgress {
                    kind: BackgroundTaskProgressKind::Determinate,
                    percent: Some(((current / total) * 100.0) as f32),
                    message: progress_message_from_line(trimmed, matched.as_str()),
                    current: None,
                    total: None,
                    unit: captures
                        .name("unit")
                        .map(|unit| unit.as_str().to_ascii_lowercase()),
                    eta_seconds: None,
                    updated_at: Utc::now().to_rfc3339(),
                    source: BackgroundTaskProgressSource::ParsedOutput,
                }
                .normalize(),
            ));
        }
    }

    if let Some(captures) = progress_ratio_regex()?.captures(trimmed) {
        let current = captures
            .name("current")
            .and_then(|m| m.as_str().parse::<u64>().ok());
        let total = captures
            .name("total")
            .and_then(|m| m.as_str().parse::<u64>().ok());
        if let (Some(current), Some(total), Some(matched)) = (current, total, captures.get(0)) {
            return Ok(progress_from_counts(
                trimmed,
                matched.as_str(),
                current,
                total,
                captures
                    .name("unit")
                    .map(|unit| unit.as_str().to_ascii_lowercase()),
            ));
        }
    }

    if let Some(captures) = progress_of_regex()?.captures(trimmed) {
        let current = captures
            .name("current")
            .and_then(|m| m.as_str().parse::<u64>().ok());
        let total = captures
            .name("total")
            .and_then(|m| m.as_str().parse::<u64>().ok());
        if let (Some(current), Some(total), Some(matched)) = (current, total, captures.get(0)) {
            return Ok(progress_from_counts(
                trimmed,
                matched.as_str(),
                current,
                total,
                captures
                    .name("unit")
                    .map(|unit| unit.as_str().to_ascii_lowercase()),
            ));
        }
    }

    if let Some(captures) = progress_percent_regex()?.captures(trimmed)
        && let (Some(percent), Some(matched)) = (
            captures
                .name("percent")
                .and_then(|m| m.as_str().parse::<f32>().ok()),
            captures.get(0),
        )
    {
        return Ok(Some(
            BackgroundTaskProgress {
                kind: BackgroundTaskProgressKind::Determinate,
                percent: Some(percent),
                message: progress_message_from_line(trimmed, matched.as_str()),
                current: None,
                total: None,
                unit: None,
                eta_seconds: None,
                updated_at: Utc::now().to_rfc3339(),
                source: BackgroundTaskProgressSource::ParsedOutput,
            }
            .normalize(),
        ));
    }

    const PHASE_PREFIXES: &[&str] = &[
        "Compiling ",
        "Downloading ",
        "Running ",
        "Building ",
        "Linking ",
        "Resolving ",
        "Fetching ",
        "Installing ",
    ];
    if PHASE_PREFIXES
        .iter()
        .any(|prefix| trimmed.starts_with(prefix))
    {
        return Ok(Some(
            BackgroundTaskProgress {
                kind: BackgroundTaskProgressKind::Indeterminate,
                percent: None,
                message: Some(trimmed.to_string()),
                current: None,
                total: None,
                unit: None,
                eta_seconds: None,
                updated_at: Utc::now().to_rfc3339(),
                source: BackgroundTaskProgressSource::ParsedOutput,
            }
            .normalize(),
        ));
    }

    Ok(None)
}

async fn handle_background_output_line(
    output_path: &Path,
    file: &mut tokio::fs::File,
    raw_line: &str,
    stderr: bool,
) {
    match parse_progress_line(raw_line) {
        Ok(Some(update)) => {
            if let Some(task_id) = task_id_from_output_path(output_path) {
                apply_progress_update(task_id, update).await;
            }
            return;
        }
        Ok(None) => {}
        Err(err) => {
            let warning = format!("[rayu warning] failed to parse background progress: {err}\n");
            file.write_all(warning.as_bytes()).await.ok();
            file.flush().await.ok();
        }
    }

    let rendered = if stderr {
        format!("[stderr] {}\n", raw_line)
    } else {
        format!("{}\n", raw_line)
    };
    file.write_all(rendered.as_bytes()).await.ok();
    file.flush().await.ok();
}

/// A progress or checkpoint update parsed from one line of command output.
#[derive(Debug)]
pub(super) enum ProgressLineUpdate {
    Progress(BackgroundTaskProgress),
    Checkpoint(BackgroundTaskProgress),
}

/// Parse one output line for any supported progress signal: explicit
/// `RAYU_CHECKPOINT`/`RAYU_PROGRESS` markers first, then heuristic patterns
/// (ratios, percentages, byte ratios, phase prefixes).
pub(super) fn parse_progress_line(line: &str) -> Result<Option<ProgressLineUpdate>> {
    if let Some(progress) = parse_checkpoint_marker(line) {
        return Ok(Some(ProgressLineUpdate::Checkpoint(progress)));
    }

    if let Some((progress, is_checkpoint)) = parse_progress_marker_with_checkpoint(line) {
        return Ok(Some(if is_checkpoint {
            ProgressLineUpdate::Checkpoint(progress)
        } else {
            ProgressLineUpdate::Progress(progress)
        }));
    }

    Ok(parse_heuristic_progress(line)?.map(ProgressLineUpdate::Progress))
}

async fn apply_progress_update(task_id: &str, update: ProgressLineUpdate) {
    let manager = crate::background::global();
    let _ = match update {
        ProgressLineUpdate::Progress(progress) => manager.update_progress(task_id, progress).await,
        ProgressLineUpdate::Checkpoint(progress) => {
            manager.update_checkpoint(task_id, progress).await
        }
    };
}

/// Progress state for a foreground command that may be promoted to a
/// background task if it exceeds the foreground timeout.
///
/// Before promotion there is no task to attach progress to, so only the most
/// recent update is kept. When the command is promoted, `attach_task` flushes
/// that pending update so the task row starts at the real percentage instead
/// of 0%, and later updates stream directly to the background manager.
#[derive(Default)]
struct PromotedCommandProgress {
    task_id: std::sync::OnceLock<String>,
    pending: std::sync::Mutex<Option<ProgressLineUpdate>>,
}

impl PromotedCommandProgress {
    async fn record(&self, update: ProgressLineUpdate) {
        let direct = {
            let mut pending = self.pending.lock().expect("progress mutex poisoned");
            if self.task_id.get().is_none() {
                *pending = Some(update);
                None
            } else {
                Some(update)
            }
        };
        if let Some(update) = direct
            && let Some(task_id) = self.task_id.get()
        {
            apply_progress_update(task_id, update).await;
        }
    }

    async fn attach_task(&self, task_id: &str) {
        let _ = self.task_id.set(task_id.to_string());
        let pending = self.pending.lock().expect("progress mutex poisoned").take();
        if let Some(update) = pending {
            apply_progress_update(task_id, update).await;
        }
    }
}

/// Collect a command's output stream line by line, reporting any parsed
/// progress so a later background promotion has live progress instead of
/// sitting at 0% until completion.
async fn collect_output_reporting_progress<R>(
    reader: Option<R>,
    progress: std::sync::Arc<PromotedCommandProgress>,
) -> String
where
    R: tokio::io::AsyncRead + Unpin,
{
    let mut buf = String::new();
    let Some(reader) = reader else {
        return buf;
    };
    let mut lines = BufReader::new(reader).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        if let Ok(Some(update)) = parse_progress_line(&line) {
            progress.record(update).await;
        }
        buf.push_str(&line);
        buf.push('\n');
    }
    buf
}

/// Tail a detached background task's output file and translate progress lines
/// into background-manager progress updates.
///
/// Detached commands write directly to their output file, so nothing in-process
/// sees their output as it streams. This follower polls the file while the task
/// is `Running`, parsing complete lines from where it left off. It performs one
/// final drain after the task leaves `Running` and then exits.
#[cfg(unix)]
fn spawn_detached_progress_follower(task_id: String, output_file: std::path::PathBuf) {
    tokio::spawn(async move {
        let manager = crate::background::global();
        let mut pos: u64 = 0;
        let mut partial: Vec<u8> = Vec::new();
        loop {
            let running = manager
                .status(&task_id)
                .await
                .map(|status| status.status == crate::bus::BackgroundTaskStatus::Running)
                .unwrap_or(false);

            if let Ok(mut file) = tokio::fs::File::open(&output_file).await {
                use tokio::io::AsyncSeekExt;
                if file.seek(std::io::SeekFrom::Start(pos)).await.is_ok() {
                    let mut chunk = Vec::new();
                    if file.read_to_end(&mut chunk).await.is_ok() && !chunk.is_empty() {
                        pos += chunk.len() as u64;
                        partial.extend_from_slice(&chunk);
                        while let Some(newline) = partial.iter().position(|byte| *byte == b'\n') {
                            let line: Vec<u8> = partial.drain(..=newline).collect();
                            let line = String::from_utf8_lossy(&line);
                            if let Ok(Some(update)) = parse_progress_line(line.trim_end()) {
                                apply_progress_update(&task_id, update).await;
                            }
                        }
                    }
                }
            }

            if !running {
                break;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    });
}

fn tool_scratch_dir() -> Option<std::path::PathBuf> {
    let dir = std::env::var_os("RAYU_SCRATCH_DIR")
        .filter(|value| !value.is_empty())
        .map(std::path::PathBuf::from)
        .or_else(|| {
            crate::storage::rayu_dir()
                .ok()
                .map(|dir| dir.join("scratch"))
        })?;
    crate::storage::ensure_dir(&dir).ok()?;
    Some(dir)
}

/// Every bash command is non-interactive: stdin is null (callers that pipe
/// stdin drop it immediately), common tools are told not to prompt, and on
/// unix the command runs in its own session with no controlling terminal so
/// prompts that open /dev/tty directly (sudo, ssh, git credentials) fail fast
/// instead of hanging. The agent sees the failure and reruns non-interactively.
const NON_INTERACTIVE_ENV_COMMON: &[(&str, &str)] = &[
    ("GIT_TERMINAL_PROMPT", "0"),
    ("SSH_ASKPASS_REQUIRE", "never"),
    ("GCM_INTERACTIVE", "never"),
    ("NPM_CONFIG_YES", "true"),
    ("PIP_NO_INPUT", "1"),
];

/// Unix-only non-interactive env vars (`true` and `cat` are POSIX binaries
/// absent on stock Windows `cmd.exe`, and `DEBIAN_FRONTEND`/`SYSTEMD_PAGER`
/// are Unix-specific).
const NON_INTERACTIVE_ENV_UNIX: &[(&str, &str)] = &[
    ("GIT_ASKPASS", "true"),
    ("DEBIAN_FRONTEND", "noninteractive"),
    ("PAGER", "cat"),
    ("GIT_PAGER", "cat"),
    ("SYSTEMD_PAGER", ""),
];

/// Windows-only pager suppression: empty strings disable paging in Git, `gh`,
/// `aws`, and similar CLIs without attempting to spawn a POSIX `cat` binary.
const NON_INTERACTIVE_ENV_WINDOWS: &[(&str, &str)] = &[
    ("PAGER", ""),
    ("GIT_PAGER", ""),
    ("GH_PAGER", ""),
    ("AWS_PAGER", ""),
];

fn non_interactive_env_entries(is_windows: bool) -> Vec<(&'static str, &'static str)> {
    let mut entries = NON_INTERACTIVE_ENV_COMMON.to_vec();
    if is_windows {
        entries.extend_from_slice(NON_INTERACTIVE_ENV_WINDOWS);
    } else {
        entries.extend_from_slice(NON_INTERACTIVE_ENV_UNIX);
    }
    entries
}

fn configure_non_interactive(command: &mut TokioCommand) {
    command.stdin(Stdio::null());
    command.envs(non_interactive_env_entries(cfg!(windows)));
    command.env_remove("SSH_ASKPASS");
    #[cfg(unix)]
    unsafe {
        command.pre_exec(|| {
            // New session: no controlling tty, own process group (so group
            // kills still work). Ignore failure if already a group leader.
            libc::setsid();
            Ok(())
        });
    }
}

fn configure_tool_scratch(command: &mut TokioCommand) {
    if let Some(dir) = tool_scratch_dir() {
        #[cfg(not(windows))]
        command.env("TMPDIR", &dir);
        #[cfg(windows)]
        {
            command.env("TEMP", &dir);
            command.env("TMP", &dir);
        }
        command.env("RAYU_SCRATCH_DIR", dir);
    }
}

#[cfg(unix)]
fn kill_process_group_pid(pid: u32) {
    let _ = crate::platform::signal_detached_process_group(pid, libc::SIGKILL);
}

/// Kill an entire child process tree without blocking the Tokio runtime.
async fn kill_process_group_pid_async(pid: u32) {
    #[cfg(unix)]
    {
        kill_process_group_pid(pid);
    }
    #[cfg(windows)]
    {
        let _ = tokio::task::spawn_blocking(move || {
            let _ = crate::platform::signal_detached_process_group(pid, 0);
        })
        .await;
    }
}

/// Synchronous drop-path tree kill. On Windows, `signal_detached_process_group`
/// runs `taskkill.exe /T /F` and may poll briefly, so offload it to a short OS
/// thread rather than stalling a Tokio worker thread.
fn kill_process_group_pid_on_drop(pid: u32) {
    #[cfg(unix)]
    {
        kill_process_group_pid(pid);
    }
    #[cfg(windows)]
    {
        if std::thread::Builder::new()
            .name("rayu-bash-kill-tree".to_string())
            .spawn(move || {
                let _ = crate::platform::signal_detached_process_group(pid, 0);
            })
            .is_err()
        {
            let _ = crate::platform::signal_detached_process_group(pid, 0);
        }
    }
}

/// Kill a tokio child and its entire descendant tree (process group via
/// `setsid` on Unix; `taskkill /PID <pid> /T /F` on Windows) so descendants
/// cannot survive timeouts or cancellations.
async fn kill_tokio_child_async(child: &mut tokio::process::Child) {
    if let Some(pid) = child.id() {
        kill_process_group_pid_async(pid).await;
    }
    let _ = child.start_kill();
}

struct ProcessGroupKillGuard {
    pid: Option<u32>,
}

impl ProcessGroupKillGuard {
    fn new(pid: Option<u32>) -> Self {
        Self { pid }
    }

    fn disarm(&mut self) {
        self.pid = None;
    }
}

impl Drop for ProcessGroupKillGuard {
    fn drop(&mut self) {
        if let Some(pid) = self.pid {
            kill_process_group_pid_on_drop(pid);
        }
    }
}

struct AbortOnDropGuard {
    abort_handle: Option<tokio::task::AbortHandle>,
}

impl AbortOnDropGuard {
    fn new(abort_handle: tokio::task::AbortHandle) -> Self {
        Self {
            abort_handle: Some(abort_handle),
        }
    }

    fn disarm(&mut self) {
        self.abort_handle = None;
    }
}

impl Drop for AbortOnDropGuard {
    fn drop(&mut self) {
        if let Some(handle) = self.abort_handle.take() {
            handle.abort();
        }
    }
}

fn decode_lossy_line(buf: &mut Vec<u8>) -> String {
    if buf.last() == Some(&b'\n') {
        buf.pop();
        if buf.last() == Some(&b'\r') {
            buf.pop();
        }
    }
    let line = String::from_utf8_lossy(buf).into_owned();
    buf.clear();
    line
}

fn build_shell_command(cmd_str: &str) -> TokioCommand {
    #[cfg(windows)]
    let mut cmd = crate::platform::build_windows_cmd_shell_tokio(cmd_str);
    #[cfg(not(windows))]
    let mut cmd = {
        let mut cmd = TokioCommand::new("bash");
        cmd.arg("-c").arg(cmd_str);
        cmd
    };
    configure_tool_scratch(&mut cmd);
    configure_non_interactive(&mut cmd);
    crate::platform::step_back(cmd.as_std_mut());
    cmd
}

fn configure_background_command_stdio(command: &mut TokioCommand) {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
}

/// Keep cloud environment values out of tool arguments and transcript output.
/// Read on each spawn so a just-completed opaque transfer is available to the
/// next command without changing the long-lived daemon's global environment.
fn cloud_command_environment(
    working_dir: Option<&Path>,
) -> Result<std::collections::BTreeMap<String, String>> {
    let root = match working_dir {
        Some(path) => path.to_path_buf(),
        None => std::env::current_dir()?,
    };
    crate::cloud_environment::load_environment(&root)
        .map_err(|_| anyhow::anyhow!("could not load saved cloud environment"))
}

#[cfg(unix)]
fn build_detached_shell_wrapper(command: &str) -> StdCommand {
    let mut cmd = StdCommand::new("bash");
    cmd.arg("-lc")
        .arg(
            r#"eval "$RAYU_RELOAD_DETACH_COMMAND"; status=$?; printf '\n--- Command finished with exit code: %s ---\n' "$status"; exit "$status""#,
        )
        .env("RAYU_RELOAD_DETACH_COMMAND", command)
        .envs(non_interactive_env_entries(false))
        .env_remove("SSH_ASKPASS");
    if let Some(dir) = tool_scratch_dir() {
        cmd.env("TMPDIR", &dir).env("RAYU_SCRATCH_DIR", dir);
    }
    crate::platform::step_back(&mut cmd);
    cmd
}

fn truncate_tail_utf8(value: &str, max_bytes: usize) -> &str {
    if value.len() <= max_bytes {
        return value;
    }
    let mut start = value.len() - max_bytes;
    while start < value.len() && !value.is_char_boundary(start) {
        start += 1;
    }
    &value[start..]
}

fn format_command_output(mut output: String, exit_code: Option<i32>) -> String {
    if output.len() > MAX_OUTPUT_LEN {
        // Preserve head + tail so test summaries and final diagnostics at the
        // end of stdout/stderr survive truncation instead of getting cut off.
        const HEAD_BYTES: usize = 12_000;
        const TAIL_BYTES: usize = MAX_OUTPUT_LEN - HEAD_BYTES;
        let head = truncate_str(&output, HEAD_BYTES);
        let tail = truncate_tail_utf8(&output, TAIL_BYTES);
        let omitted = output.len().saturating_sub(head.len() + tail.len());
        output = format!(
            "{}\n\n... (output truncated: {} bytes omitted from middle) ...\n\n{}",
            head, omitted, tail
        );
    }

    if let Some(code) = exit_code.filter(|code| *code != 0) {
        output.push_str(&format!("\n\nExit code: {}", code));
    }

    if output.trim().is_empty() {
        "Command completed successfully (no output)".to_string()
    } else {
        output
    }
}

#[cfg(test)]
#[path = "bash_utf8_truncation_tests.rs"]
mod utf8_truncation_tests;

pub struct BashTool;

impl BashTool {
    pub fn new() -> Self {
        Self
    }
}

#[derive(Deserialize)]
struct BashInput {
    command: String,
    #[serde(default)]
    intent: Option<String>,
    #[serde(default)]
    timeout: Option<u64>,
    #[serde(default, deserialize_with = "deserialize_bool_or_default::<_, false>")]
    kill_on_timeout: bool,
    #[serde(default)]
    run_in_background: Option<bool>,
    #[serde(
        default = "default_true",
        deserialize_with = "deserialize_bool_or_default::<_, true>"
    )]
    notify: bool,
    #[serde(default, deserialize_with = "deserialize_bool_or_default::<_, false>")]
    wake: bool,
    /// For background runs: wake the agent after this many seconds with no
    /// new output and no progress events. Resets on activity.
    #[serde(default)]
    stall_wake_seconds: Option<u64>,
    /// Set only when re-issuing a call the gate refused (#604).
    #[serde(default)]
    justification: Option<String>,
}

fn default_true() -> bool {
    true
}

// OpenAI strict schemas represent omitted optional arguments as explicit null.
// Serde's `default` only handles missing keys, so accept null separately while
// retaining the same defaults and rejecting non-boolean values.
fn deserialize_bool_or_default<'de, D, const DEFAULT: bool>(
    deserializer: D,
) -> Result<bool, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(Option::<bool>::deserialize(deserializer)?.unwrap_or(DEFAULT))
}

#[path = "bash_destructive_gate.rs"]
mod destructive_gate;
use destructive_gate::destructive_command_refusal;
#[async_trait]
impl Tool for BashTool {
    fn name(&self) -> &str {
        "bash"
    }

    fn description(&self) -> &str {
        if cfg!(windows) {
            WINDOWS_SHELL_TOOL_DESCRIPTION
        } else {
            BASH_TOOL_DESCRIPTION
        }
    }

    fn parameters_schema(&self) -> Value {
        destructive_gate::bash_parameters_schema()
    }

    async fn execute(&self, input: Value, ctx: ToolContext) -> Result<ToolOutput> {
        let mut params: BashInput = serde_json::from_value(input)?;
        let run_in_background = params.run_in_background.unwrap_or(false);

        // Destructive-command gate (#604), before background dispatch.
        if let Some(refusal) = destructive_command_refusal(
            &params.command,
            params.justification.as_deref(),
            ctx.working_dir.clone(),
        ) {
            return Err(anyhow::anyhow!(refusal));
        }

        #[cfg(unix)]
        if let Some(wrapped) = wrap_repo_cargo_commands(&params.command, ctx.working_dir.as_deref())
        {
            params.command = wrapped;
        }

        if run_in_background {
            return self.execute_background(params, ctx).await;
        }

        // Auto-detect browser bridge commands and rewrite them to the installed
        // binary when available, but do not run setup automatically. Browser
        // setup should stay an explicit status/setup flow rather than a default
        // side effect of trying to use the browser.
        if crate::browser::is_browser_command(&params.command) {
            params.command = crate::browser::rewrite_command_with_full_path(&params.command);

            // Give each agent its own browser session without blocking async workers.
            if !cfg!(windows)
                && std::env::var("BROWSER_SESSION").is_err()
                && let Some(session_name) =
                    crate::browser::ensure_browser_session_for_async(&ctx.session_id, None).await
            {
                params.command = format!("BROWSER_SESSION={} {}", session_name, params.command);
            }
        }

        // Foreground execution with stdin detection
        let hint = file_edit_hint(&params.command);
        let mut output = self.execute_foreground(&params, &ctx).await?;
        if let Some(hint) = hint {
            output.output.push_str("\n\n");
            output.output.push_str(hint);
        }
        Ok(output)
    }
}

const FILE_EDIT_HINT: &str = "Note: this command edits files in place. Next time use `edit` \
(exact replacements, all-or-nothing, pass `edits` for several) or `apply_patch` \
(multi-file patches). They fail loudly on a missed match \
instead of silently writing nothing, and show a reviewable diff.";

/// Detect shell commands that rewrite source files in place, where a missed
/// match silently does nothing. The command still runs, the agent is nudged.
fn file_edit_hint(command: &str) -> Option<&'static str> {
    let compact: String = command.split_whitespace().collect::<Vec<_>>().join(" ");
    let sed_in_place = compact.split(['|', ';', '&']).any(|segment| {
        let mut words = segment.split_whitespace();
        words.next() == Some("sed")
            && words.any(|word| {
                word == "--in-place"
                    || word.starts_with("--in-place=")
                    || (word.starts_with('-') && !word.starts_with("--") && word[1..].contains('i'))
            })
    });
    let perl_in_place = compact
        .split_whitespace()
        .collect::<Vec<_>>()
        .windows(2)
        .any(|pair| pair[0] == "perl" && pair[1].starts_with('-') && pair[1].contains('i'));
    let script_rewrite = (compact.contains("python") || compact.contains("node "))
        && (compact.contains(".replace(") || compact.contains("re.sub("))
        && (compact.contains(",'w')")
            || compact.contains(",\"w\")")
            || compact.contains(", 'w')")
            || compact.contains(", \"w\")")
            || compact.contains("write_text(")
            || compact.contains("writeFileSync("));
    (sed_in_place || perl_in_place || script_rewrite).then_some(FILE_EDIT_HINT)
}

#[cfg(test)]
#[path = "bash_file_edit_hint_tests.rs"]
mod file_edit_hint_tests;

impl BashTool {
    async fn execute_foreground(
        &self,
        params: &BashInput,
        ctx: &ToolContext,
    ) -> Result<ToolOutput> {
        #[cfg(unix)]
        if self.supports_reload_persistence(ctx) {
            return self
                .execute_reload_persistable_foreground(params, ctx)
                .await;
        }

        let timeout_ms = params.timeout.unwrap_or(DEFAULT_TIMEOUT_MS).min(600000);
        let timeout_duration = Duration::from_millis(timeout_ms);

        let mut command = build_shell_command(&params.command);
        command.envs(cloud_command_environment(ctx.working_dir.as_deref())?);
        command.envs(crate::session_env::session_env(&ctx.session_id));
        command
            .env("RAYU_SESSION_ID", &ctx.session_id)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        // On Windows, leave `kill_on_drop` off so `ProcessGroupKillGuard` can
        // run `taskkill /PID <pid> /T /F` while `cmd.exe` is still alive;
        // terminating `cmd.exe` first would orphan its descendants.
        #[cfg(not(windows))]
        command.kill_on_drop(true);

        if let Some(ref dir) = ctx.working_dir {
            command.current_dir(dir);
        }
        let mut child = command.spawn()?;
        let child_pid = child.id();
        let mut process_group_guard = ProcessGroupKillGuard::new(child_pid);

        let stdin_handle = child.stdin.take();
        use super::bash_progress::{BashPreview, PreviewReader};
        let preview = BashPreview::new(&ctx.tool_call_id);
        #[cfg(windows)]
        let child_stdout = child
            .stdout
            .take()
            .map(windows_decode::WindowsDecodingReader::new);
        #[cfg(not(windows))]
        let child_stdout = child.stdout.take();
        #[cfg(windows)]
        let child_stderr = child
            .stderr
            .take()
            .map(windows_decode::WindowsDecodingReader::new);
        #[cfg(not(windows))]
        let child_stderr = child.stderr.take();
        let stdout_handle = child_stdout.map(|reader| PreviewReader::new(reader, preview.as_ref()));
        let stderr_handle = child_stderr.map(|reader| PreviewReader::new(reader, preview.as_ref()));

        // Owned copies so the work can outlive this call if it is promoted to a
        // background task on timeout.
        let title = params
            .intent
            .clone()
            .unwrap_or_else(|| params.command.clone());
        let title_for_work = title.clone();
        // Track progress parsed from output so a timeout promotion starts the
        // background task at the real percentage instead of 0%.
        let promoted_progress = std::sync::Arc::new(PromotedCommandProgress::default());
        let stdout_progress = std::sync::Arc::clone(&promoted_progress);
        let stderr_progress = std::sync::Arc::clone(&promoted_progress);

        // Run the command (read stdout/stderr, service stdin, wait for exit) in a
        // dedicated task so that, if it exceeds the foreground timeout, we can hand
        // the still-running task off to the background manager instead of killing it.
        let mut work_handle: tokio::task::JoinHandle<Result<ToolOutput>> =
            tokio::spawn(async move {
                let stdout_task = tokio::spawn(collect_output_reporting_progress(
                    stdout_handle,
                    stdout_progress,
                ));

                let stderr_task = tokio::spawn(collect_output_reporting_progress(
                    stderr_handle,
                    stderr_progress,
                ));

                // Commands are always non-interactive: stdin is /dev/null, so
                // anything that reads it gets EOF immediately.
                drop(stdin_handle);

                let status = child.wait().await?;
                process_group_guard.disarm();

                let stdout = stdout_task.await.unwrap_or_default();
                let stderr = stderr_task.await.unwrap_or_default();

                let mut output = String::new();
                if !stdout.is_empty() {
                    output.push_str(&stdout);
                }
                if !stderr.is_empty() {
                    if !output.is_empty() {
                        output.push('\n');
                    }
                    output.push_str(&stderr);
                }
                let output = format_command_output(output, status.code());
                Ok(ToolOutput::new(output).with_title(title_for_work))
            });
        // If `execute_foreground` is cancelled/dropped before handing off to
        // background adoption, abort `work_handle` so its `ProcessGroupKillGuard`
        // terminates the entire process group instead of detaching an orphan.
        let mut work_abort_guard = AbortOnDropGuard::new(work_handle.abort_handle());

        match tokio::time::timeout(timeout_duration, &mut work_handle).await {
            Ok(join_result) => {
                work_abort_guard.disarm();
                match join_result {
                    Ok(Ok(output)) => Ok(output),
                    Ok(Err(e)) => Err(anyhow::anyhow!("Command failed: {}", e)),
                    Err(join_err) => Err(anyhow::anyhow!("Command task panicked: {}", join_err)),
                }
            }
            Err(_) if params.kill_on_timeout => {
                // Hard kill requested: terminate the entire process tree so
                // child processes (e.g. `sleep` inside `bash -c`, or `cargo`
                // under `cmd.exe`) cannot continue writing after timeout,
                // briefly allow `child.wait()` to reap the killed child
                // cleanly, then return exit code 124.
                if let Some(pid) = child_pid {
                    kill_process_group_pid_async(pid).await;
                }
                if tokio::time::timeout(Duration::from_millis(200), &mut work_handle)
                    .await
                    .is_err()
                {
                    work_handle.abort();
                    let _ = work_handle.await;
                }
                work_abort_guard.disarm();
                let msg = timeout_message(timeout_ms);
                Ok(ToolOutput::new(format_command_output(msg, Some(124)))
                    .with_title(title)
                    .with_metadata(json!({
                        "timed_out": true,
                        "exit_code": 124,
                        "timeout_ms": timeout_ms,
                    })))
            }
            Err(_) => {
                // Timed out, but the command is still running. Instead of killing
                // it, promote it to a background task so it keeps running, renders
                // as a background-task card, and the agent is told where to find it.
                let display_name =
                    summarize_background_command(params.intent.as_deref(), &params.command);
                work_abort_guard.disarm();
                let info = crate::background::global()
                    .adopt_with_options(
                        "bash",
                        Some(display_name.clone()),
                        &ctx.session_id,
                        params.notify,
                        params.wake,
                        work_handle,
                    )
                    .await;
                if let Some(dir) = ctx.working_dir.as_ref() {
                    let _ = crate::background::global()
                        .set_working_dir(&info.task_id, dir.display().to_string())
                        .await;
                }
                // Route progress parsed from the still-running command's output
                // to the new background task, including any update seen before
                // promotion, so the task row shows real progress from the start.
                promoted_progress.attach_task(&info.task_id).await;

                let output = format!(
                    "Command exceeded the foreground timeout after {:.1}s and is continuing in background (not killed).\n\n\
                     Task ID: {}\n\
                     Name: {}\n\
                     Output file: {}\n\
                     Status file: {}\n\n\
                     {BACKGROUND_WAIT_GUIDANCE}\n\n\
                     The command is still running; do not rerun it unless you intentionally want a second copy.\n\
                     If you expected it to finish quickly and it did not, the `timeout` parameter is in MILLISECONDS; pass a larger value or omit it.",
                    timeout_ms as f64 / 1000.0,
                    info.task_id,
                    display_name,
                    info.output_file.display(),
                    info.status_file.display(),
                );

                Ok(ToolOutput::new(output)
                    .with_title(title)
                    .with_metadata(json!({
                        "background": true,
                        "task_id": info.task_id,
                        "display_name": display_name,
                        "output_file": info.output_file.to_string_lossy(),
                        "status_file": info.status_file.to_string_lossy(),
                        "timeout_promoted": true,
                        "foreground_timeout_ms": timeout_ms,
                    })))
            }
        }
    }

    #[cfg(unix)]
    fn supports_reload_persistence(&self, ctx: &ToolContext) -> bool {
        matches!(
            ctx.execution_mode,
            crate::tool::ToolExecutionMode::AgentTurn
        ) && ctx.stdin_request_tx.is_none()
            && ctx.graceful_shutdown_signal.is_some()
    }

    #[cfg(unix)]
    async fn execute_reload_persistable_foreground(
        &self,
        params: &BashInput,
        ctx: &ToolContext,
    ) -> Result<ToolOutput> {
        let timeout_ms = params.timeout.unwrap_or(DEFAULT_TIMEOUT_MS).min(600000);
        let timeout_duration = Duration::from_millis(timeout_ms);
        let started_at = Utc::now().to_rfc3339();
        let started = Instant::now();
        let manager = crate::background::global();
        let info = manager.reserve_task_info();
        let display_name = summarize_background_command(params.intent.as_deref(), &params.command);

        let mut cmd = build_detached_shell_wrapper(&params.command);
        cmd.envs(cloud_command_environment(ctx.working_dir.as_deref())?);
        cmd.envs(crate::session_env::session_env(&ctx.session_id));
        cmd.env("RAYU_SESSION_ID", &ctx.session_id);
        let stdout = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&info.output_file)?;
        let stderr = stdout.try_clone()?;
        cmd.stdin(Stdio::null()).stdout(stdout).stderr(stderr);
        if let Some(ref dir) = ctx.working_dir {
            cmd.current_dir(dir);
        }

        let mut child = crate::platform::spawn_detached(&mut cmd)?;
        let pid = child.id();
        // Ensure a dropped/aborted tool future kills the detached process group
        // unless ownership was explicitly handed off to the background manager
        // or the child has already exited.
        let mut process_group_guard = ProcessGroupKillGuard::new(Some(pid));
        let shutdown_signal = ctx.graceful_shutdown_signal.clone();
        let preview = super::bash_progress::BashPreview::new(&ctx.tool_call_id);

        loop {
            if let Some(status) = child.try_wait()? {
                process_group_guard.disarm();
                let output = tokio::fs::read(&info.output_file)
                    .await
                    .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
                    .unwrap_or_default();
                let _ = tokio::fs::remove_file(&info.output_file).await;
                let _ = tokio::fs::remove_file(&info.status_file).await;
                return Ok(
                    ToolOutput::new(format_command_output(output, status.code())).with_title(
                        params
                            .intent
                            .clone()
                            .unwrap_or_else(|| params.command.clone()),
                    ),
                );
            }

            if started.elapsed() >= timeout_duration {
                if params.kill_on_timeout {
                    kill_process_group_pid(pid);
                    let _ = child.wait();
                    process_group_guard.disarm();
                    let mut output = tokio::fs::read(&info.output_file)
                        .await
                        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
                        .unwrap_or_default();
                    let _ = tokio::fs::remove_file(&info.output_file).await;
                    let _ = tokio::fs::remove_file(&info.status_file).await;
                    if !output.is_empty() && !output.ends_with('\n') {
                        output.push('\n');
                    }
                    output.push_str(&timeout_message(timeout_ms));
                    return Ok(ToolOutput::new(format_command_output(output, Some(124)))
                        .with_title(
                            params
                                .intent
                                .clone()
                                .unwrap_or_else(|| params.command.clone()),
                        )
                        .with_metadata(json!({
                            "timed_out": true,
                            "exit_code": 124,
                            "timeout_ms": timeout_ms,
                            "pid": pid,
                        })));
                }

                let elapsed = started.elapsed();
                manager
                    .register_detached_task(
                        &info,
                        "bash",
                        Some(display_name.clone()),
                        &ctx.session_id,
                        pid,
                        &started_at,
                        params.notify,
                        params.wake,
                    )
                    .await;
                process_group_guard.disarm();
                if let Some(dir) = ctx.working_dir.as_ref() {
                    let _ = manager
                        .set_working_dir(&info.task_id, dir.display().to_string())
                        .await;
                }
                // Detached commands write straight to the output file, so no
                // in-process reader sees their output. Follow the file to keep
                // the task's progress bar live.
                spawn_detached_progress_follower(info.task_id.clone(), info.output_file.clone());

                let elapsed_ms = u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX);
                let output = format!(
                    "Command exceeded the foreground timeout after {:.1}s and is continuing in background.\n\n\
                     Task ID: {}\n\
                     Name: {}\n\
                     Foreground time used: {:.1}s\n\
                     Output file: {}\n\
                     Status file: {}\n\n\
                     {BACKGROUND_WAIT_GUIDANCE}\n\n\
                     The command is still running; do not rerun it unless you intentionally want a second copy.",
                    timeout_ms as f64 / 1000.0,
                    info.task_id,
                    display_name,
                    elapsed.as_secs_f64(),
                    info.output_file.display(),
                    info.status_file.display(),
                );
                return Ok(ToolOutput::new(output)
                    .with_title(
                        params
                            .intent
                            .clone()
                            .unwrap_or_else(|| params.command.clone()),
                    )
                    .with_metadata(json!({
                        "background": true,
                        "task_id": info.task_id,
                        "output_file": info.output_file.to_string_lossy(),
                        "status_file": info.status_file.to_string_lossy(),
                        "timeout_promoted": true,
                        "foreground_timeout_ms": timeout_ms,
                        "foreground_elapsed_ms": elapsed_ms,
                        "pid": pid,
                    })));
            }

            if let Some(signal) = shutdown_signal.as_ref() {
                if signal.is_user_cancel() {
                    kill_process_group_pid(pid);
                    let _ = child.wait();
                    process_group_guard.disarm();
                    let _ = tokio::fs::remove_file(&info.output_file).await;
                    let _ = tokio::fs::remove_file(&info.status_file).await;
                    anyhow::bail!("Command interrupted by user");
                }
                if signal.is_reload() {
                    manager
                        .register_detached_task(
                            &info,
                            "bash",
                            Some(display_name.clone()),
                            &ctx.session_id,
                            pid,
                            &started_at,
                            params.notify,
                            params.wake,
                        )
                        .await;
                    process_group_guard.disarm();
                    if let Some(dir) = ctx.working_dir.as_ref() {
                        let _ = manager
                            .set_working_dir(&info.task_id, dir.display().to_string())
                            .await;
                    }
                    spawn_detached_progress_follower(
                        info.task_id.clone(),
                        info.output_file.clone(),
                    );
                    let output = format!(
                        "Command continued in background due to reload.\n\nTask ID: {}\nOutput file: {}\nStatus file: {}\n\n{BACKGROUND_WAIT_GUIDANCE}",
                        info.task_id,
                        info.output_file.display(),
                        info.status_file.display(),
                    );
                    return Ok(ToolOutput::new(output)
                        .with_title(
                            params
                                .intent
                                .clone()
                                .unwrap_or_else(|| params.command.clone()),
                        )
                        .with_metadata(json!({
                            "background": true,
                            "task_id": info.task_id,
                            "output_file": info.output_file.to_string_lossy(),
                            "status_file": info.status_file.to_string_lossy(),
                            "reload_persisted": true,
                            "pid": pid,
                        })));
                }
            }

            if let Some(preview) = &preview {
                // This advisory read never changes the command's final output.
                let _ = preview.sample_file(&info.output_file).await;
            }
            if let Some(signal) = shutdown_signal.as_ref() {
                tokio::select! {
                    _ = tokio::time::sleep(Duration::from_millis(100)) => {}
                    _ = signal.notified() => {}
                }
            } else {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
    }

    /// Execute a command in the background
    async fn execute_background(&self, params: BashInput, ctx: ToolContext) -> Result<ToolOutput> {
        let command = params.command.clone();
        let description = params.intent.clone();
        let display_name = summarize_background_command(description.as_deref(), &command);
        let working_dir = ctx.working_dir.clone();
        let task_working_dir = working_dir.as_ref().map(|dir| dir.display().to_string());
        let cloud_environment = cloud_command_environment(working_dir.as_deref())?;
        let session_id_env = ctx.session_id.clone();
        // Capture before handing work to the manager. Its closure can start
        // after a caller has already replaced or cleared these overrides.
        let session_environment = crate::session_env::session_env(&ctx.session_id);
        let timeout_ms = params.timeout.map(|timeout| timeout.min(600000));
        let timeout_duration = timeout_ms.map(Duration::from_millis);

        let wake = params.wake;
        let notify = params.notify || wake;
        // Same command, same folder, same session, still running: a second
        // `npm run dev` either fails with "address in use" or silently moves
        // to another port, and the agent ends up with two "running" servers.
        let command_signature = format!(
            "{}\n{}",
            task_working_dir.as_deref().unwrap_or_default(),
            command.trim()
        );
        let duplicate_of = crate::background::global()
            .running_task_with_command(&ctx.session_id, &command_signature)
            .await;
        let signature_for_task = command_signature.clone();
        let info = crate::background::global()
            .spawn_with_notify(
                "bash",
                Some(display_name.clone()),
                &ctx.session_id,
                notify,
                wake,
				move |output_path| async move {
                    #[cfg(all(test, not(windows)))]
                    tests::wait_for_session_env_launch_gate(&session_id_env).await;
					let mut cmd = build_shell_command(&command);
					cmd.envs(cloud_environment);
					cmd.envs(session_environment);
					cmd.env("RAYU_SESSION_ID", &session_id_env);
					// On Windows, leave `kill_on_drop` off so
					// `ProcessGroupKillGuard` can walk `cmd.exe`'s live child
					// tree with `taskkill /T /F` before the shell exits.
                    #[cfg(not(windows))]
                    cmd.kill_on_drop(true);
                    configure_background_command_stdio(&mut cmd);
                    if let Some(ref dir) = working_dir {
                        cmd.current_dir(dir);
                    }
                    let mut child = cmd
                        .spawn()
                        .map_err(|e| anyhow::anyhow!("Failed to spawn command: {}", e))?;
                    let mut process_group_guard = ProcessGroupKillGuard::new(child.id());
                    crate::background::global()
                        .record_task_command(&output_path, &signature_for_task);
                    // The command runs in its own session/process group
                    // (setsid), led by this child: record it for graceful stop
                    // and for adoption if this process dies first.
                    #[cfg(unix)]
                    if let Some(pgid) = child.id() {
                        crate::background::global().record_process_group(&output_path, pgid);
                    }

                    // Stream output to file
                    let mut file = tokio::fs::File::create(&output_path)
                        .await
                        .map_err(|e| anyhow::anyhow!("Failed to create output file: {}", e))?;

                    // Read stdout and stderr truly concurrently using select!
                    // Sequential reads can deadlock if the unread pipe fills up.
                    // Use `read_until(b'\n', ...)` with persistent byte buffers
                    // instead of `BufReader::lines()` so invalid UTF-8 bytes
                    // never stop draining the pipe (which would truncate output
                    // or deadlock a noisy child) and `select!` remains cancel-safe.
                    let stdout = child.stdout.take();
                    let stderr = child.stderr.take();
                    #[cfg(windows)]
                    let stdout = stdout.map(windows_decode::WindowsDecodingReader::new);
                    #[cfg(windows)]
                    let stderr = stderr.map(windows_decode::WindowsDecodingReader::new);

                    let mut stdout_reader = stdout.map(BufReader::new);
                    let mut stderr_reader = stderr.map(BufReader::new);
                    let mut stdout_buf = Vec::new();
                    let mut stderr_buf = Vec::new();
                    let mut stdout_done = stdout_reader.is_none();
                    let mut stderr_done = stderr_reader.is_none();
                    let timeout_sleep = timeout_duration.map(tokio::time::sleep);
                    tokio::pin!(timeout_sleep);
                    let mut timed_out = false;

                    while !stdout_done || !stderr_done {
                        tokio::select! {
                            _ = async {
                                match timeout_sleep.as_mut().as_pin_mut() {
                                    Some(sleep) => sleep.await,
                                    None => std::future::pending().await,
                                }
                            }, if timeout_duration.is_some() => {
                                timed_out = true;
                                kill_tokio_child_async(&mut child).await;
                                break;
                            }
                            res = async {
                                match stdout_reader.as_mut() {
                                    Some(r) => r.read_until(b'\n', &mut stdout_buf).await,
                                    None => std::future::pending().await,
                                }
                            }, if !stdout_done => {
                                match res {
                                    Ok(0) => {
                                        if !stdout_buf.is_empty() {
                                            let line = decode_lossy_line(&mut stdout_buf);
                                            handle_background_output_line(&output_path, &mut file, &line, false).await;
                                        }
                                        stdout_done = true;
                                    }
                                    Ok(_) => {
                                        let line = decode_lossy_line(&mut stdout_buf);
                                        handle_background_output_line(&output_path, &mut file, &line, false).await;
                                    }
                                    Err(_) => {
                                        if !stdout_buf.is_empty() {
                                            let line = decode_lossy_line(&mut stdout_buf);
                                            handle_background_output_line(&output_path, &mut file, &line, false).await;
                                        }
                                        stdout_done = true;
                                    }
                                }
                            }
                            res = async {
                                match stderr_reader.as_mut() {
                                    Some(r) => r.read_until(b'\n', &mut stderr_buf).await,
                                    None => std::future::pending().await,
                                }
                            }, if !stderr_done => {
                                match res {
                                    Ok(0) => {
                                        if !stderr_buf.is_empty() {
                                            let line = decode_lossy_line(&mut stderr_buf);
                                            handle_background_output_line(&output_path, &mut file, &line, true).await;
                                        }
                                        stderr_done = true;
                                    }
                                    Ok(_) => {
                                        let line = decode_lossy_line(&mut stderr_buf);
                                        handle_background_output_line(&output_path, &mut file, &line, true).await;
                                    }
                                    Err(_) => {
                                        if !stderr_buf.is_empty() {
                                            let line = decode_lossy_line(&mut stderr_buf);
                                            handle_background_output_line(&output_path, &mut file, &line, true).await;
                                        }
                                        stderr_done = true;
                                    }
                                }
                            }
                        }
                    }

                    if timed_out {
                        let _ = child.wait().await;
                        process_group_guard.disarm();
                        let msg = timeout_message(timeout_ms.unwrap_or_default());
                        let timeout_line = format!("\n--- {} ---\n", msg);
                        file.write_all(timeout_line.as_bytes()).await.ok();
                        return Ok(TaskResult::failed(Some(124), msg));
                    }

                    let status = child.wait().await?;
                    process_group_guard.disarm();
                    let exit_code = status.code();

                    // Write final status line
                    let status_line = format!(
                        "\n--- Command finished with exit code: {} ---\n",
                        exit_code.unwrap_or(-1)
                    );
                    file.write_all(status_line.as_bytes()).await.ok();

                    if status.success() {
                        Ok(TaskResult::completed(exit_code))
                    } else {
                        Ok(TaskResult::failed(
                            exit_code,
                            format!("Command exited with code {}", exit_code.unwrap_or(-1)),
                        ))
                    }
                },
            )
            .await;
        if let Some(dir) = task_working_dir {
            let _ = crate::background::global()
                .set_working_dir(&info.task_id, dir)
                .await;
        }

        let notify_msg = if wake {
            "The agent will be woken when the task completes."
        } else if notify {
            "You will be notified when the task completes."
        } else {
            "Notifications disabled."
        };

        let stall_msg = match params.stall_wake_seconds {
            Some(requested) => {
                match crate::background::global()
                    .arm_stall_watchdog(&info.task_id, requested)
                    .await
                {
                    Some(effective) => format!(
                        "Stall watchdog armed: you will be woken after {}s with no output or progress (resets on activity).\n",
                        effective
                    ),
                    None => String::new(),
                }
            }
            None => String::new(),
        };

        let duplicate_msg = duplicate_of
            .map(|existing| {
                format!(
                    "⚠ The same command is already running in this folder as task {existing}. If it is a server, this copy may fail with \"address already in use\" or move to another port; stop one of them with `bg cancel` unless you meant to run both.\n\n"
                )
            })
            .unwrap_or_default();
        let output = format!(
            "{duplicate_msg}Command started in background as requested.\n\n\
             Task ID: {}\n\
             Name: {}\n\
             Output file: {}\n\
             Status file: {}\n\n\
             {}\n{}\n\
             {BACKGROUND_WAIT_GUIDANCE} {BACKGROUND_SERVER_GUIDANCE}",
            info.task_id,
            display_name,
            info.output_file.display(),
            info.status_file.display(),
            notify_msg,
            stall_msg,
        );

        Ok(ToolOutput::new(output)
            .with_title(description.unwrap_or_else(|| format!("Background: {}", params.command)))
            .with_metadata(json!({
                "background": true,
                "task_id": info.task_id,
                "display_name": display_name,
                "output_file": info.output_file.to_string_lossy(),
                "status_file": info.status_file.to_string_lossy(),
            })))
    }
}

#[cfg(all(test, unix))]
#[path = "bash_priority_tests.rs"]
mod priority_tests;
#[cfg(all(test, not(windows)))]
#[path = "bash_tests.rs"]
mod tests;
