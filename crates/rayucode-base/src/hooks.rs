//! User-configurable lifecycle hooks.
//!
//! Hooks are external commands that rayu runs at well-defined lifecycle
//! points so other programs can observe or gate agent behavior without
//! forking rayu. They are configured in `[hooks]` in config.toml (or
//! `RAYU_HOOK_*` env vars) and follow the same command-line conventions as
//! `[terminal] spawn_hook`: the command is parsed shell-style but executed
//! directly (no shell), with `RAYU_HOOK_*` metadata env vars describing the
//! event.
//!
//! Two dispatch styles:
//!
//! - **Observers** (`turn_start`, `turn_end`, `session_start`, `session_end`,
//!   `post_tool`): spawned detached, fire-and-forget. Failures are logged and
//!   never affect the agent.
//! - **Gate** (`pre_tool`): rayu waits (with a timeout) for the hook to
//!   exit. Exit 0 allows the tool call, exit 2 blocks it and the hook's
//!   stderr is fed back to the model as the tool error. Any other outcome
//!   (other exit codes, timeout, spawn failure) fails open with a warning.
//! - **Feedback** (`post_tool_feedback`): rayu waits (with a timeout) after a
//!   successful tool call. Anything the hook prints to stdout is appended to
//!   the tool result the model sees (e.g. linter findings for an edited file).
//!   Timeouts and spawn failures add nothing.
//! - **Context** (`session_start_context`, `turn_start_context`): rayu waits
//!   (with a timeout) when a session becomes active or a user turn starts.
//!   Stdout, or JSON `additionalContext`, is injected as a system reminder in
//!   the transcript (never the system prompt, so the prompt cache survives).
//!   This is how a skills bootstrap such as superpowers' SessionStart hook
//!   runs on rayu. Timeouts and failures add nothing.
//!
//! Hook processes get `RAYU_HOOKS_DISABLED=1` in their environment so a
//! hook that itself invokes rayu does not recursively trigger hooks.

use serde_json::Value;
use std::path::PathBuf;

tokio::task_local! {
    /// Terminal identity for the client whose request is currently executing.
    /// Task-local storage keeps concurrent clients isolated without mutating
    /// the daemon's process-wide environment.
    static CLIENT_TERMINAL_ENV: Vec<(String, String)>;
}

/// Maximum bytes of JSON payload exported via `RAYU_HOOK_PAYLOAD`.
const PAYLOAD_ENV_LIMIT: usize = 16 * 1024;
/// Maximum bytes of tool input JSON exported to the pre_tool gate.
const TOOL_INPUT_ENV_LIMIT: usize = 16 * 1024;
/// Maximum chars of hook stderr used as a block reason.
const BLOCK_REASON_LIMIT: usize = 2000;
/// Maximum bytes of `post_tool_feedback` stdout appended to a tool result,
/// per hook command.
const FEEDBACK_LIMIT: usize = 8 * 1024;

/// Maximum bytes of `additionalContext` accepted from one pre_tool hook.
const GATE_CONTEXT_LIMIT: usize = 8 * 1024;

/// Decision returned by the `pre_tool` gate hook.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GateDecision {
    Allow,
    Block { reason: String },
}

/// Full result of running every configured `pre_tool` gate.
#[derive(Debug, Clone, PartialEq)]
pub struct GateOutcome {
    pub decision: GateDecision,
    /// Replacement tool input from `hookSpecificOutput.updatedInput`. Later
    /// gates see the replacement and may replace it again.
    pub updated_input: Option<Value>,
    /// Context strings (`hookSpecificOutput.additionalContext` or
    /// `systemMessage`) to show the model alongside the tool result.
    pub additional_context: Vec<String>,
}

impl GateOutcome {
    fn allow() -> Self {
        Self {
            decision: GateDecision::Allow,
            updated_input: None,
            additional_context: Vec::new(),
        }
    }
}

/// What one gate command asked for.
#[derive(Debug, Default, PartialEq)]
struct CommandVerdict {
    block: Option<String>,
    updated_input: Option<Value>,
    context: Option<String>,
}

impl CommandVerdict {
    fn block(reason: String) -> Self {
        Self {
            block: Some(reason),
            ..Self::default()
        }
    }
}

fn json_str<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
}

/// Parse the Codex/Claude-compatible JSON a gate may print on exit 0.
///
/// Recognized fields: top-level `decision: "block"` with `reason`;
/// `hookSpecificOutput.permissionDecision` (`allow`, `deny`, or `ask`) with
/// `permissionDecisionReason`; `hookSpecificOutput.updatedInput`;
/// `hookSpecificOutput.additionalContext`; and top-level `systemMessage`.
/// rayu has no interactive approval for hooks, so `ask` blocks. Stdout that
/// is not a JSON object is ignored, preserving the plain exit-code contract.
fn parse_gate_stdout(stdout: &str) -> CommandVerdict {
    let trimmed = stdout.trim();
    if !trimmed.starts_with('{') {
        return CommandVerdict::default();
    }
    let Ok(value) = serde_json::from_str::<Value>(trimmed) else {
        crate::logging::warn("Hook 'pre_tool' printed invalid JSON on stdout (ignored)");
        return CommandVerdict::default();
    };
    let specific = value.get("hookSpecificOutput").unwrap_or(&Value::Null);
    let mut verdict = CommandVerdict::default();

    let top_decision = json_str(&value, "decision").map(str::to_ascii_lowercase);
    if matches!(top_decision.as_deref(), Some("block" | "deny")) {
        verdict.block = Some(
            json_str(&value, "reason")
                .unwrap_or("blocked by pre_tool hook")
                .to_string(),
        );
    }
    let permission = json_str(specific, "permissionDecision").map(str::to_ascii_lowercase);
    match permission.as_deref() {
        Some("deny") => {
            verdict.block = Some(
                json_str(specific, "permissionDecisionReason")
                    .or_else(|| json_str(&value, "reason"))
                    .unwrap_or("blocked by pre_tool hook")
                    .to_string(),
            );
        }
        Some("ask") => {
            let reason = json_str(specific, "permissionDecisionReason")
                .or_else(|| json_str(&value, "reason"));
            verdict.block = Some(match reason {
                Some(reason) => format!("requires user approval: {reason}"),
                None => "requires user approval (pre_tool hook asked)".to_string(),
            });
        }
        _ => {}
    }
    if let Some(reason) = verdict.block.take() {
        verdict.block = Some(truncate_bytes(&reason, BLOCK_REASON_LIMIT).to_string());
    }

    if let Some(updated) = specific.get("updatedInput")
        && updated.is_object()
    {
        verdict.updated_input = Some(updated.clone());
    }
    let context: Vec<&str> = [
        json_str(specific, "additionalContext"),
        json_str(&value, "systemMessage"),
    ]
    .into_iter()
    .flatten()
    .collect();
    if !context.is_empty() {
        verdict.context = Some(truncate_bytes(&context.join("\n"), GATE_CONTEXT_LIMIT).to_string());
    }
    verdict
}

/// A lifecycle event to deliver to a hook.
#[derive(Debug, Clone)]
pub struct HookEvent {
    /// Event name: "turn_start", "turn_end", "session_start", "session_end",
    /// "post_tool".
    pub event: &'static str,
    pub session_id: Option<String>,
    pub cwd: Option<String>,
    /// Extra env fields. Keys are suffixes: ("STATUS", "ok") becomes
    /// `RAYU_HOOK_STATUS=ok` and `"status": "ok"` in the JSON payload.
    pub fields: Vec<(&'static str, String)>,
}

impl HookEvent {
    pub fn new(event: &'static str) -> Self {
        Self {
            event,
            session_id: None,
            cwd: None,
            fields: Vec::new(),
        }
    }

    pub fn session_id(mut self, session_id: impl Into<String>) -> Self {
        self.session_id = Some(session_id.into());
        self
    }

    pub fn cwd(mut self, cwd: impl Into<String>) -> Self {
        self.cwd = Some(cwd.into());
        self
    }

    pub fn field(mut self, key: &'static str, value: impl Into<String>) -> Self {
        self.fields.push((key, value.into()));
        self
    }
}

/// Capture the active task-local client terminal environment so spawned child
/// tasks (such as `spawn_session` tool runners) can propagate it across
/// `tokio::spawn` boundaries.
pub fn current_client_terminal_env() -> Option<Vec<(String, String)>> {
    CLIENT_TERMINAL_ENV.try_with(|env| env.clone()).ok()
}

/// Run `future` with the terminal identity of the client that initiated it.
///
/// Shared-server request handlers use this to keep lifecycle hooks scoped to
/// the requesting pane instead of the environment inherited by the server.
pub async fn with_client_terminal_env<F>(env: Vec<(String, String)>, future: F) -> F::Output
where
    F: std::future::Future,
{
    CLIENT_TERMINAL_ENV.scope(env, future).await
}

/// Propagate an optional captured client terminal environment into `future`.
pub async fn with_optional_client_terminal_env<F>(
    env: Option<Vec<(String, String)>>,
    future: F,
) -> F::Output
where
    F: std::future::Future,
{
    match env {
        Some(env) => CLIENT_TERMINAL_ENV.scope(env, future).await,
        None => future.await,
    }
}

fn raw_hook_entries(event: &str) -> Option<&'static [crate::config::HookEntry]> {
    let hooks = &crate::config::config().hooks;
    let raw = match event {
        "turn_start" => hooks.turn_start.as_ref(),
        "turn_end" => hooks.turn_end.as_ref(),
        "session_start" => hooks.session_start.as_ref(),
        "session_end" => hooks.session_end.as_ref(),
        "pre_tool" => hooks.pre_tool.as_ref(),
        "pre_tool_transform" => hooks.pre_tool_transform.as_ref(),
        "post_tool" => hooks.post_tool.as_ref(),
        "post_tool_feedback" => hooks.post_tool_feedback.as_ref(),
        "session_start_context" => hooks.session_start_context.as_ref(),
        "turn_start_context" => hooks.turn_start_context.as_ref(),
        _ => None,
    };
    raw.map(crate::config::HookCommands::entries)
}

fn normalize_match_path(path: &str, working_dir: Option<&str>) -> String {
    let normalized = path.trim().replace('\\', "/");
    if let Some(wd) = working_dir {
        let wd_norm = wd.trim().replace('\\', "/");
        let wd_prefix = wd_norm.trim_end_matches('/');
        if let Some(rest) = normalized.strip_prefix(wd_prefix)
            && let Some(stripped) = rest.strip_prefix('/')
        {
            return stripped.to_string();
        }
    }
    normalized
        .strip_prefix("./")
        .unwrap_or(&normalized)
        .to_string()
}

/// Glob matcher supporting `*` (within segment), `**` (across segments), and `?`
/// in deterministic $O(|pat| \times |txt|)$ time (safe against repeated `**`).
pub fn hook_glob_matches(pattern: &str, candidate: &str) -> bool {
    let pat: Vec<char> = pattern.trim().replace('\\', "/").chars().collect();
    let txt: Vec<char> = candidate.trim().replace('\\', "/").chars().collect();
    let plen = pat.len();
    let tlen = txt.len();
    let mut dp = vec![vec![false; tlen + 1]; plen + 1];
    dp[plen][tlen] = true;

    let mut pi = plen;
    while pi > 0 {
        pi -= 1;
        let is_double = pat[pi] == '*' && pi + 1 < plen && pat[pi + 1] == '*';
        if is_double {
            // Skip past consecutive `*` and optional trailing `/`.
            let mut next_pi = pi;
            while next_pi < plen && pat[next_pi] == '*' {
                next_pi += 1;
            }
            let after_slash = if next_pi < plen && pat[next_pi] == '/' {
                next_pi + 1
            } else {
                next_pi
            };
            for ti in (0..=tlen).rev() {
                dp[pi][ti] =
                    dp[after_slash][ti] || dp[next_pi][ti] || (ti < tlen && dp[pi][ti + 1]);
            }
        } else if pat[pi] == '*' {
            for ti in (0..=tlen).rev() {
                dp[pi][ti] = dp[pi + 1][ti] || (ti < tlen && txt[ti] != '/' && dp[pi][ti + 1]);
            }
        } else if pat[pi] == '?' {
            for ti in 0..tlen {
                if txt[ti] != '/' {
                    dp[pi][ti] = dp[pi + 1][ti + 1];
                }
            }
        } else {
            for ti in 0..tlen {
                if pat[pi] == txt[ti] {
                    dp[pi][ti] = dp[pi + 1][ti + 1];
                }
            }
        }
    }
    dp[0][0]
}

fn extract_paths_from_tool_input(value: &Value, working_dir: Option<&str>) -> Vec<String> {
    let mut out = Vec::new();
    let mut push = |raw: &str| {
        let norm = normalize_match_path(raw, working_dir);
        if !norm.is_empty() && !out.contains(&norm) {
            out.push(norm);
        }
    };
    if let Some(obj) = value.as_object() {
        for key in [
            "file_path",
            "path",
            "old_path",
            "new_path",
            "target_path",
            "file",
        ] {
            if let Some(s) = obj.get(key).and_then(Value::as_str) {
                push(s);
            }
        }
        if let Some(arr) = obj.get("files").and_then(Value::as_array) {
            for item in arr {
                if let Some(s) = item.as_str() {
                    push(s);
                }
            }
        }
        for key in ["patch_text", "patch"] {
            if let Some(patch_str) = obj.get(key).and_then(Value::as_str) {
                for line in patch_str.lines() {
                    let trimmed = line.trim();
                    for prefix in [
                        "*** Update File: ",
                        "*** Add File: ",
                        "*** Delete File: ",
                        "*** Move to: ",
                    ] {
                        if let Some(p) = trimmed.strip_prefix(prefix) {
                            push(p);
                        }
                    }
                    if let Some(rest) = line.strip_prefix("+++ ") {
                        let raw = rest.split('\t').next().unwrap_or(rest).trim();
                        let candidate = raw.strip_prefix("b/").unwrap_or(raw);
                        if candidate != "/dev/null" {
                            push(candidate);
                        }
                    }
                }
            }
        }
    }
    out
}

fn extract_paths_from_event(event: &HookEvent) -> Vec<String> {
    let mut out = Vec::new();
    for (k, v) in &event.fields {
        if *k == "TOUCHED_PATHS" {
            for part in v.split([',', '\n']) {
                let norm = normalize_match_path(part, event.cwd.as_deref());
                if !norm.is_empty() && !out.contains(&norm) {
                    out.push(norm);
                }
            }
        }
    }
    out
}

fn entry_matches_tool_call(
    entry: &crate::config::HookEntry,
    tool_name: &str,
    touched_paths: &[String],
) -> bool {
    let tools = entry.tools();
    if !tools.is_empty()
        && !tools
            .iter()
            .any(|t| t.trim().eq_ignore_ascii_case(tool_name.trim()) || t.trim() == "*")
    {
        return false;
    }
    let paths = entry.paths();
    if !paths.is_empty() {
        if touched_paths.is_empty() {
            return false;
        }
        let matched = touched_paths.iter().any(|candidate| {
            paths.iter().any(|pattern| {
                hook_glob_matches(pattern, candidate)
                    || candidate
                        .rsplit('/')
                        .next()
                        .is_some_and(|base| hook_glob_matches(pattern, base))
            })
        });
        if !matched {
            return false;
        }
    }
    true
}

/// Configured commands for `event` filtered by optional `tools`/`paths`
/// matchers. Plain string entries always match.
pub fn hook_commands_for_tool(
    event: &str,
    tool_name: &str,
    touched_paths: &[String],
) -> Vec<String> {
    if hooks_suppressed() {
        return Vec::new();
    }
    raw_hook_entries(event)
        .into_iter()
        .flatten()
        .filter(|entry| entry_matches_tool_call(entry, tool_name, touched_paths))
        .map(|entry| entry.command().trim())
        .filter(|command| !command.is_empty())
        .map(str::to_owned)
        .collect()
}

/// The configured commands for `event`, in declaration order.
pub fn hook_commands(event: &str) -> Vec<String> {
    if hooks_suppressed() {
        return Vec::new();
    }
    raw_hook_entries(event)
        .into_iter()
        .flatten()
        .map(|entry| entry.command().trim())
        .filter(|command| !command.is_empty())
        .map(str::to_owned)
        .collect()
}

/// The first configured command for `event`, retained for scalar callers.
pub fn hook_command(event: &str) -> Option<String> {
    hook_commands(event).into_iter().next()
}

/// Whether a hook is configured for `event`. Cheap; used by hot paths to
/// skip payload construction entirely when no hook is set.
pub fn hook_configured(event: &str) -> bool {
    !hook_commands(event).is_empty()
}

/// Run configured tool-input transformers in declaration order. Transformers
/// receive the current JSON tool input on stdin and may print a complete
/// replacement JSON object to stdout. Invalid output, errors, and timeouts
/// fail open and leave the current input untouched.
pub async fn transform_tool_input(
    session_id: &str,
    working_dir: Option<&str>,
    tool_name: &str,
    input: Value,
) -> Value {
    if hooks_suppressed() {
        return input;
    }
    let touched = extract_paths_from_tool_input(&input, working_dir);
    let commands = hook_commands_for_tool("pre_tool_transform", tool_name, &touched);
    if commands.is_empty() {
        return input;
    }

    let mut event = HookEvent::new("pre_tool_transform")
        .session_id(session_id)
        .field("TOOL_NAME", tool_name);
    if let Some(cwd) = working_dir {
        event = event.cwd(cwd);
    }

    let timeout = std::time::Duration::from_millis(
        crate::config::config()
            .hooks
            .pre_tool_transform_timeout_ms
            .max(1),
    );
    let mut current = input;
    for command_line in commands {
        let serialized = current.to_string();
        let std_cmd = match build_hook_process(&command_line, &event) {
            Ok(cmd) => cmd,
            Err(error) => {
                crate::logging::warn(&format!(
                    "Tool transformer '{command_line}' is invalid: {error} (leaving input unchanged)"
                ));
                continue;
            }
        };
        let mut cmd = tokio::process::Command::from(std_cmd);
        cmd.stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);
        let mut child = match cmd.spawn() {
            Ok(child) => child,
            Err(error) => {
                crate::logging::warn(&format!(
                    "Tool transformer '{command_line}' failed to start: {error} (leaving input unchanged)"
                ));
                continue;
            }
        };
        // A child that never reads stdin can block `write_all` once the pipe
        // fills. Keep that write under the same deadline as process completion
        // so a transformer always fails open within its configured timeout.
        let output = match tokio::time::timeout(timeout, async {
            if let Some(mut stdin) = child.stdin.take() {
                use tokio::io::AsyncWriteExt;
                stdin.write_all(serialized.as_bytes()).await?;
            }
            child.wait_with_output().await
        })
        .await
        {
            Ok(Ok(output)) if output.status.success() => output,
            Ok(Ok(_)) | Ok(Err(_)) | Err(_) => continue,
        };
        let stdout = String::from_utf8_lossy(&output.stdout);
        let candidate = stdout.trim();
        if candidate.is_empty() {
            continue;
        }
        match serde_json::from_str::<Value>(candidate) {
            Ok(value) if value.is_object() => current = value,
            Ok(_) | Err(_) => crate::logging::warn(&format!(
                "Tool transformer '{command_line}' returned invalid JSON object (leaving input unchanged)"
            )),
        }
    }
    current
}

/// True when running inside a hook process (recursion guard).
fn hooks_suppressed() -> bool {
    std::env::var_os("RAYU_HOOKS_DISABLED").is_some()
}

fn expand_home(program: &str) -> PathBuf {
    if let Some(rest) = program.strip_prefix("~/")
        && let Some(home) = dirs::home_dir()
    {
        return home.join(rest);
    }
    PathBuf::from(program)
}

fn truncate_bytes(value: &str, limit: usize) -> &str {
    if value.len() <= limit {
        return value;
    }
    let mut end = limit;
    while end > 0 && !value.is_char_boundary(end) {
        end -= 1;
    }
    &value[..end]
}

/// Tool input JSON truncated to the size exported in `RAYU_HOOK_TOOL_INPUT`.
pub fn truncate_tool_input(tool_input_json: &str) -> &str {
    truncate_bytes(tool_input_json, TOOL_INPUT_ENV_LIMIT)
}

/// JSON payload mirroring the env fields, exported as `RAYU_HOOK_PAYLOAD`.
fn payload_json(event: &HookEvent) -> String {
    let mut map = serde_json::Map::new();
    map.insert(
        "event".to_string(),
        serde_json::Value::String(event.event.to_string()),
    );
    if let Some(session_id) = &event.session_id {
        map.insert(
            "session_id".to_string(),
            serde_json::Value::String(session_id.clone()),
        );
    }
    if let Some(cwd) = &event.cwd {
        map.insert("cwd".to_string(), serde_json::Value::String(cwd.clone()));
    }
    for (key, value) in &event.fields {
        map.insert(
            key.to_ascii_lowercase(),
            serde_json::Value::String(value.clone()),
        );
    }
    let payload = serde_json::Value::Object(map).to_string();
    truncate_bytes(&payload, PAYLOAD_ENV_LIMIT).to_string()
}

fn apply_event_env(cmd: &mut std::process::Command, event: &HookEvent) {
    cmd.env("RAYU_HOOKS_DISABLED", "1");
    cmd.env("RAYU_HOOK_EVENT", event.event);
    if let Some(session_id) = &event.session_id {
        cmd.env("RAYU_HOOK_SESSION_ID", session_id);
    }
    if let Some(cwd) = &event.cwd {
        cmd.env("RAYU_HOOK_CWD", cwd);
    }
    for (key, value) in &event.fields {
        cmd.env(format!("RAYU_HOOK_{key}"), value);
    }
    cmd.env("RAYU_HOOK_PAYLOAD", payload_json(event));
}

fn build_hook_process(
    command_line: &str,
    event: &HookEvent,
) -> anyhow::Result<std::process::Command> {
    let parts = crate::terminal_launch::parse_hook_command(command_line)?;
    let (program, args) = parts
        .split_first()
        .expect("parse_hook_command guarantees at least one part");
    let cwd = event
        .cwd
        .as_deref()
        .filter(|cwd| !cwd.is_empty())
        .map(std::path::Path::new)
        .filter(|dir| dir.is_dir());
    let expanded_program = expand_home(program);
    let expanded_str = expanded_program.to_string_lossy();
    // Resolves Windows `.cmd`/`.bat` shims (e.g. `npx`, `npm`, `.cmd` hooks)
    // and applies `CREATE_NO_WINDOW` so background hooks never flash console
    // tabs under GUI hosts (Desktop / VS Code).
    let mut cmd = crate::platform::build_stdio_command_std(&expanded_str, args, cwd, None)?;
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
    apply_event_env(&mut cmd, event);
    let _ = CLIENT_TERMINAL_ENV.try_with(|env| {
        crate::terminal_launch::apply_client_terminal_env(&mut cmd, env);
    });
    Ok(cmd)
}

/// Fire an observer hook for `event` if one is configured.
///
/// Detached and fire-and-forget: failures are logged, never propagated, and
/// the hook process cannot block the agent.
pub fn dispatch_observer(event: HookEvent) {
    let command_lines = if event.event == "post_tool"
        && let Some(tool_name) = event
            .fields
            .iter()
            .find(|(k, _)| *k == "TOOL_NAME")
            .map(|(_, v)| v.as_str())
    {
        let mut paths = extract_paths_from_event(&event);
        if let Some(input_raw) = event
            .fields
            .iter()
            .find(|(k, _)| *k == "TOOL_INPUT")
            .map(|(_, v)| v.as_str())
            && let Ok(val) = serde_json::from_str::<Value>(input_raw)
        {
            for p in extract_paths_from_tool_input(&val, event.cwd.as_deref()) {
                if !paths.contains(&p) {
                    paths.push(p);
                }
            }
        }
        hook_commands_for_tool("post_tool", tool_name, &paths)
    } else {
        hook_commands(event.event)
    };
    if command_lines.is_empty() {
        return;
    }
    let event_name = event.event;
    for command_line in command_lines {
        match build_hook_process(&command_line, &event) {
            Ok(mut cmd) => {
                cmd.stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null());
                match crate::platform::spawn_detached_without_console_window(&mut cmd) {
                    Ok(child) => {
                        crate::platform::reap_detached(child);
                        crate::logging::debug(&format!(
                            "Hook '{event_name}' dispatched to '{command_line}' (session={:?})",
                            event.session_id
                        ));
                    }
                    Err(error) => crate::logging::warn(&format!(
                        "Hook '{event_name}' command '{command_line}' failed to start: {error}"
                    )),
                }
            }
            Err(error) => crate::logging::warn(&format!(
                "Hook '{event_name}' command '{command_line}' is invalid: {error}"
            )),
        }
    }
}

/// Run the `pre_tool` gate hook for a tool call, if configured.
///
/// The hook receives `RAYU_HOOK_TOOL_NAME` plus the full tool input JSON on
/// stdin (and truncated in `RAYU_HOOK_TOOL_INPUT`). Contract:
///
/// - exit 0: allow the tool call, optionally with a JSON object on stdout
///   (see [`parse_gate_stdout`]) that can deny, rewrite input, or add context
/// - exit 2: block it; stderr becomes the error shown to the model
/// - anything else (other exits, timeout, spawn failure): fail open
pub async fn run_pre_tool_gate(
    session_id: &str,
    working_dir: Option<&str>,
    tool_name: &str,
    tool_input_json: &str,
) -> GateOutcome {
    let touched = serde_json::from_str::<Value>(tool_input_json)
        .map(|val| extract_paths_from_tool_input(&val, working_dir))
        .unwrap_or_default();
    let command_lines = hook_commands_for_tool("pre_tool", tool_name, &touched);
    let mut outcome = GateOutcome::allow();
    if command_lines.is_empty() {
        return outcome;
    }

    let mut current_input = tool_input_json.to_string();
    for command_line in command_lines {
        let mut event = HookEvent::new("pre_tool")
            .session_id(session_id)
            .field("TOOL_NAME", tool_name)
            .field(
                "TOOL_INPUT",
                truncate_bytes(&current_input, TOOL_INPUT_ENV_LIMIT),
            );
        if let Some(cwd) = working_dir {
            event = event.cwd(cwd);
        }
        let verdict = run_pre_tool_command(&command_line, &event, tool_name, &current_input).await;
        if let Some(reason) = verdict.block {
            if outcome.decision == GateDecision::Allow {
                outcome.decision = GateDecision::Block { reason };
            }
        } else if outcome.decision == GateDecision::Allow
            && let Some(updated) = verdict.updated_input
        {
            current_input = updated.to_string();
            outcome.updated_input = Some(updated);
        }
        if let Some(context) = verdict.context {
            outcome.additional_context.push(context);
        }
    }
    if outcome.decision != GateDecision::Allow {
        outcome.updated_input = None;
    }
    outcome
}

async fn run_pre_tool_command(
    command_line: &str,
    event: &HookEvent,
    tool_name: &str,
    tool_input_json: &str,
) -> CommandVerdict {
    let session_id = event.session_id.as_deref().unwrap_or("unknown");
    let std_cmd = match build_hook_process(command_line, event) {
        Ok(cmd) => cmd,
        Err(error) => {
            crate::logging::warn(&format!(
                "Hook 'pre_tool' command '{command_line}' is invalid: {error} (allowing tool call)"
            ));
            return CommandVerdict::default();
        }
    };

    let mut cmd = tokio::process::Command::from(std_cmd);
    cmd.stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    // On Windows, leave `kill_on_drop` off so `WindowsHookTreeGuard` / timeout
    // cleanup can walk `cmd.exe`'s live child tree with `taskkill /T /F`
    // before the wrapper exits.
    #[cfg(not(windows))]
    cmd.kill_on_drop(true);

    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(error) => {
            crate::logging::warn(&format!(
                "Hook 'pre_tool' command '{command_line}' failed to start: {error} (allowing tool call)"
            ));
            return CommandVerdict::default();
        }
    };
    #[cfg(windows)]
    struct WindowsHookTreeGuard(Option<u32>);
    #[cfg(windows)]
    impl Drop for WindowsHookTreeGuard {
        fn drop(&mut self) {
            if let Some(pid) = self.0.take() {
                if std::thread::Builder::new()
                    .name("rayu-hook-kill-tree".to_string())
                    .spawn(move || {
                        let _ = crate::platform::signal_detached_process_group(pid, 0);
                    })
                    .is_err()
                {
                    let _ = crate::platform::signal_detached_process_group(pid, 0);
                }
            }
        }
    }
    #[cfg(windows)]
    let mut tree_guard = WindowsHookTreeGuard(child.id());

    if let Some(mut stdin) = child.stdin.take() {
        use tokio::io::AsyncWriteExt;
        let _ = stdin.write_all(tool_input_json.as_bytes()).await;
        // Closing stdin signals EOF to hooks that read the whole input.
        drop(stdin);
    }

    let timeout =
        std::time::Duration::from_millis(crate::config::config().hooks.pre_tool_timeout_ms.max(1));
    let output = match tokio::time::timeout(timeout, child.wait_with_output()).await {
        Ok(Ok(output)) => {
            #[cfg(windows)]
            {
                tree_guard.0 = None;
            }
            output
        }
        Ok(Err(error)) => {
            #[cfg(windows)]
            {
                tree_guard.0 = None;
            }
            crate::logging::warn(&format!(
                "Hook 'pre_tool' command '{command_line}' failed: {error} (allowing tool call)"
            ));
            return CommandVerdict::default();
        }
        Err(_elapsed) => {
            #[cfg(windows)]
            if let Some(pid) = tree_guard.0.take() {
                let _ = tokio::task::spawn_blocking(move || {
                    let _ = crate::platform::signal_detached_process_group(pid, 0);
                })
                .await;
            }
            crate::logging::warn(&format!(
                "Hook 'pre_tool' command '{command_line}' timed out after {}ms (allowing tool call)",
                timeout.as_millis()
            ));
            return CommandVerdict::default();
        }
    };

    match output.status.code() {
        Some(0) => {
            let verdict = parse_gate_stdout(&String::from_utf8_lossy(&output.stdout));
            if let Some(reason) = &verdict.block {
                crate::logging::info(&format!(
                    "Hook 'pre_tool' denied tool '{tool_name}' for session {session_id} via JSON: {reason}"
                ));
            }
            verdict
        }
        Some(2) => {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let reason = stderr.trim();
            let reason = if reason.is_empty() {
                "blocked by pre_tool hook".to_string()
            } else {
                truncate_bytes(reason, BLOCK_REASON_LIMIT).to_string()
            };
            crate::logging::info(&format!(
                "Hook 'pre_tool' blocked tool '{tool_name}' for session {session_id}: {reason}"
            ));
            CommandVerdict::block(reason)
        }
        other => {
            crate::logging::warn(&format!(
                "Hook 'pre_tool' command '{command_line}' exited with {other:?} (expected 0=allow or 2=block; allowing tool call)"
            ));
            CommandVerdict::default()
        }
    }
}

/// Run the `post_tool_feedback` hooks for a completed tool call, in
/// declaration order, and collect what they print to stdout.
///
/// Each hook receives the event env vars plus the full tool input JSON on
/// stdin. Trimmed stdout (capped at 8 KB per hook) is returned regardless of
/// exit code, because linters conventionally exit non-zero when they report
/// findings. Timeouts, spawn failures, and empty stdout contribute nothing.
pub async fn run_post_tool_feedback(event: &HookEvent, tool_input_json: &str) -> Option<String> {
    let tool_name = event
        .fields
        .iter()
        .find(|(k, _)| *k == "TOOL_NAME")
        .map(|(_, v)| v.as_str())
        .unwrap_or("");
    let mut touched = extract_paths_from_event(event);
    if let Ok(val) = serde_json::from_str::<Value>(tool_input_json) {
        for p in extract_paths_from_tool_input(&val, event.cwd.as_deref()) {
            if !touched.contains(&p) {
                touched.push(p);
            }
        }
    }
    let command_lines = if tool_name.is_empty() {
        hook_commands("post_tool_feedback")
    } else {
        hook_commands_for_tool("post_tool_feedback", tool_name, &touched)
    };
    if command_lines.is_empty() {
        return None;
    }
    let timeout = std::time::Duration::from_millis(
        crate::config::config()
            .hooks
            .post_tool_feedback_timeout_ms
            .max(1),
    );
    let mut sections = Vec::new();
    for command_line in command_lines {
        if let Some(text) =
            run_post_tool_feedback_command(&command_line, event, tool_input_json, timeout).await
        {
            sections.push(text);
        }
    }
    (!sections.is_empty()).then(|| sections.join("\n\n"))
}

async fn run_post_tool_feedback_command(
    command_line: &str,
    event: &HookEvent,
    tool_input_json: &str,
    timeout: std::time::Duration,
) -> Option<String> {
    let stdout = run_capturing_command(
        "post_tool_feedback",
        command_line,
        event,
        tool_input_json,
        timeout,
    )
    .await?;
    let text = stdout.trim();
    if text.is_empty() {
        return None;
    }
    let mut out = truncate_bytes(text, FEEDBACK_LIMIT).to_string();
    if out.len() < text.len() {
        out.push_str("\n[feedback truncated]");
    }
    Some(out)
}

/// Run one synchronous hook command with `stdin_payload` on stdin and return
/// its raw stdout. Exit code is ignored (linters and context printers often
/// exit non-zero). Invalid commands, spawn failures, I/O errors, and timeouts
/// return `None` after a warning; the child is killed on timeout.
async fn run_capturing_command(
    hook_name: &str,
    command_line: &str,
    event: &HookEvent,
    stdin_payload: &str,
    timeout: std::time::Duration,
) -> Option<String> {
    let std_cmd = match build_hook_process(command_line, event) {
        Ok(cmd) => cmd,
        Err(error) => {
            crate::logging::warn(&format!(
                "Hook '{hook_name}' command '{command_line}' is invalid: {error}"
            ));
            return None;
        }
    };
    let mut cmd = tokio::process::Command::from(std_cmd);
    cmd.stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(error) => {
            crate::logging::warn(&format!(
                "Hook '{hook_name}' command '{command_line}' failed to start: {error}"
            ));
            return None;
        }
    };
    // Keep the stdin write under the deadline too: a hook that never reads
    // stdin could otherwise block once the pipe fills.
    let output = match tokio::time::timeout(timeout, async {
        if let Some(mut stdin) = child.stdin.take() {
            use tokio::io::AsyncWriteExt;
            // A hook that exits without reading stdin closes the pipe; that
            // is fine, its stdout still counts.
            if let Err(err) = stdin.write_all(stdin_payload.as_bytes()).await {
                crate::logging::debug(&format!(
                    "Hook '{hook_name}' stdin write ended early: {err}"
                ));
            }
        }
        child.wait_with_output().await
    })
    .await
    {
        Ok(Ok(output)) => output,
        Ok(Err(error)) => {
            crate::logging::warn(&format!(
                "Hook '{hook_name}' command '{command_line}' failed: {error}"
            ));
            return None;
        }
        Err(_elapsed) => {
            crate::logging::warn(&format!(
                "Hook '{hook_name}' command '{command_line}' timed out after {}ms",
                timeout.as_millis()
            ));
            return None;
        }
    };
    Some(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Maximum bytes of context one context hook may inject.
const CONTEXT_HOOK_LIMIT: usize = 8 * 1024;

/// Extract the context a context hook printed. A JSON object contributes its
/// `hookSpecificOutput.additionalContext`, top-level `additionalContext`, or
/// `systemMessage` (Claude Code / Codex SessionStart shapes). Any other
/// non-empty stdout is used verbatim, so a plain `cat SKILL.md` works.
fn parse_context_stdout(stdout: &str) -> Option<String> {
    let trimmed = stdout.trim();
    if trimmed.is_empty() {
        return None;
    }
    let text = if trimmed.starts_with('{') {
        match serde_json::from_str::<Value>(trimmed) {
            Ok(value) => {
                let specific = value.get("hookSpecificOutput").unwrap_or(&Value::Null);
                let parts: Vec<&str> = [
                    json_str(specific, "additionalContext"),
                    json_str(&value, "additionalContext"),
                    json_str(&value, "additional_context"),
                    json_str(&value, "systemMessage"),
                ]
                .into_iter()
                .flatten()
                .collect();
                if parts.is_empty() {
                    return None;
                }
                parts.join("\n\n")
            }
            // Not JSON after all (e.g. a code block starting with `{`).
            Err(_) => trimmed.to_string(),
        }
    } else {
        trimmed.to_string()
    };
    let mut out = truncate_bytes(&text, CONTEXT_HOOK_LIMIT).to_string();
    if out.len() < text.len() {
        out.push_str("\n[context truncated]");
    }
    Some(out)
}

/// Run the context hooks for `event.event` (`session_start_context` or
/// `turn_start_context`) in declaration order and return the combined text to
/// inject, or `None` when nothing is configured or every hook produced
/// nothing. Failures and timeouts fail open (contribute nothing).
pub async fn run_context_hooks(event: &HookEvent, stdin_payload: &str) -> Option<String> {
    let command_lines = hook_commands(event.event);
    if command_lines.is_empty() {
        return None;
    }
    let timeout =
        std::time::Duration::from_millis(crate::config::config().hooks.context_timeout_ms.max(1));
    let mut sections = Vec::new();
    for command_line in command_lines {
        if let Some(stdout) =
            run_capturing_command(event.event, &command_line, event, stdin_payload, timeout).await
            && let Some(text) = parse_context_stdout(&stdout)
        {
            sections.push(text);
        }
    }
    (!sections.is_empty()).then(|| sections.join("\n\n"))
}

/// A hook a skill or plugin package ships (Claude Code `hooks/hooks.json`)
/// that rayu can run once the user opts in through config.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetectedPluginHook {
    /// Plugin or skill-pack root (the directory holding `hooks/`).
    pub root: PathBuf,
    /// Claude Code event name (`SessionStart`, `UserPromptSubmit`, ...).
    pub event: String,
    /// The command as written, `${CLAUDE_PLUGIN_ROOT}` expanded.
    pub command: String,
    /// The rayu `[hooks]` key that runs it, when there is a direct mapping.
    pub rayu_key: Option<&'static str>,
    /// Whether that key already lists this command.
    pub enabled: bool,
}

/// Map a Claude Code hook event to the rayu hook that matches its contract.
fn rayu_hook_for_claude_event(event: &str) -> Option<&'static str> {
    match event {
        // Both inject context the model sees at the start of work.
        "SessionStart" => Some("session_start_context"),
        "UserPromptSubmit" => Some("turn_start_context"),
        "PreToolUse" => Some("pre_tool"),
        "PostToolUse" => Some("post_tool_feedback"),
        "Stop" => Some("turn_end"),
        "SessionEnd" => Some("session_end"),
        _ => None,
    }
}

/// Parse one Claude Code `hooks.json` into detected hooks. Pure: the caller
/// provides the file text and the plugin root. Malformed files yield nothing.
pub fn parse_plugin_hooks_json(root: &std::path::Path, text: &str) -> Vec<DetectedPluginHook> {
    let Ok(value) = serde_json::from_str::<Value>(text) else {
        return Vec::new();
    };
    let Some(events) = value.get("hooks").and_then(Value::as_object) else {
        return Vec::new();
    };
    let root_str = root.to_string_lossy();
    let mut found = Vec::new();
    for (event, groups) in events {
        for group in groups.as_array().into_iter().flatten() {
            for hook in group
                .get("hooks")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                if hook.get("type").and_then(Value::as_str) != Some("command") {
                    continue;
                }
                let Some(command) = json_str(hook, "command") else {
                    continue;
                };
                let command = command
                    .replace("${CLAUDE_PLUGIN_ROOT}", &root_str)
                    .replace("$CLAUDE_PLUGIN_ROOT", &root_str);
                let rayu_key = rayu_hook_for_claude_event(event);
                let enabled = rayu_key.is_some_and(|key| hook_commands(key).contains(&command));
                found.push(DetectedPluginHook {
                    root: root.to_path_buf(),
                    event: event.clone(),
                    command,
                    rayu_key,
                    enabled,
                });
            }
        }
    }
    found
}

/// Discover plugin hooks under the given roots without running anything.
///
/// Looks for `hooks/hooks.json` directly under each root and one level down
/// (a skills dir holding several packs, or a plugins dir). Detection only
/// reports: rayu never executes downloaded hook scripts on its own; the user
/// enables one by adding the printed command to `[hooks]`.
pub fn detect_plugin_hooks(roots: &[PathBuf]) -> Vec<DetectedPluginHook> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    for root in roots {
        candidates.push(root.clone());
        if let Ok(entries) = std::fs::read_dir(root) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() && !path.is_symlink() {
                    candidates.push(path);
                }
            }
        }
    }
    let mut found = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for candidate in candidates {
        let file = candidate.join("hooks").join("hooks.json");
        let Ok(canonical) = std::fs::canonicalize(&file) else {
            continue;
        };
        if !seen.insert(canonical) {
            continue;
        }
        if let Ok(text) = std::fs::read_to_string(&file) {
            found.extend(parse_plugin_hooks_json(&candidate, &text));
        }
    }
    found
}

#[cfg(test)]
#[allow(clippy::await_holding_lock)]
#[path = "hooks_tests.rs"]
mod tests;
