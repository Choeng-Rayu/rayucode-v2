//! `rayu --claude-code`: run Claude Code against the local Rayu bridge.
//!
//! The daemon's loopback bridge speaks the Anthropic Messages API and serves a
//! catalog of the Rayu models this account can actually use. This module
//! resolves which model Claude Code should start on, translates that model's
//! limits into the env vars Claude Code reads, and execs the `claude` binary with
//! stdio inherited so the session behaves exactly like a normal Claude Code run.

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::process::{Command as ProcessCommand, ExitStatus, Stdio};

use super::LaunchOptions;
use super::common::{self, BridgeModel, BridgeModels, BridgeTiers};
use super::model_picker;

/// Claude Code caps output for unrecognized model ids at 128,000 tokens.
const CLAUDE_MAX_OUTPUT_TOKENS: u64 = 128_000;

/// Below this context size Claude Code warns that an auto-compact window is too
/// small; below this we leave compaction to the user's settings.
const CLAUDE_MIN_AUTO_COMPACT_WINDOW: u64 = 100_000;

/// Claude Code rejects anything larger as "too large" and clamps to 1M.
const CLAUDE_MAX_AUTO_COMPACT_WINDOW: u64 = 1_000_000;

/// Model aliases Claude Code resolves itself rather than sending verbatim.
const MODEL_ALIASES: [&str; 5] = ["opus", "sonnet", "haiku", "opusplan", "default"];

/// Launch Claude Code for `opts`.
pub(crate) async fn run(opts: &LaunchOptions) -> Result<()> {
    let port = crate::config::config().claude_bridge.port;
    let base_url = crate::claude_bridge::code_base_url(port);

    // Order matters for the messages a user sees: a signed-out user should be
    // told to log in, not that their daemon is down.
    common::require_rayu_credentials()?;
    common::ensure_daemon_and_bridge(&base_url).await?;

    let token = common::bridge_token()?;
    let models = common::fetch_bridge_models(&base_url, &token).await?;
    if models.data.is_empty() {
        bail!("the Rayu bridge returned no usable models; check `rayu login` or your account plan");
    }

    let state_path = last_choice_path();
    let saved = load_saved_model(&state_path);
    let choice = resolve_model(
        opts.model.as_deref(),
        saved.as_deref(),
        &models,
        opts.interactive,
    )?;
    if choice.announce {
        announce_models(&models, &choice.id);
    }
    save_model(&state_path, &choice.id)?;

    let limits = limits_for(&choice.id, &opts.extra_args, &models.data);
    let config = crate::config::Config::load();
    let configured_subagent_model = resolve_configured_claude_subagent_model(
        config.agents.swarm_model.as_deref(),
        &config.agents.profiles,
    );
    let mut env = claude_env(
        &base_url,
        &token,
        &choice.id,
        limits,
        &models.rayu_tiers,
        models.rayu_default_subagent_model.as_deref(),
        configured_subagent_model.as_deref(),
        &models.data,
        |key| std::env::var(key).ok(),
    );

    let claude = ensure_claude_installed(opts.yes, opts.interactive)?;
    let mut argv = claude_args(&choice.id, &opts.extra_args);
    if apply_model_picker(
        &claude,
        &model_picker::settings_path(),
        &models,
        &choice.id,
        &opts.extra_args,
        &mut argv,
    ) == PickerInstall::WithPerModelWindows
    {
        // A global window wins over the per-model ones, so it must go: the
        // launch model's window is now declared alongside every other row.
        env.retain(|(key, _)| key != "CLAUDE_CODE_AUTO_COMPACT_WINDOW");
    }

    let status = exec_claude(&claude, &argv, &env)?;
    exit_like_child(status);
}

/// Whether the launcher injected a lineup, and whether it carries windows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PickerInstall {
    NotInstalled,
    Installed,
    WithPerModelWindows,
}

/// Give Claude Code a `/model` picker that lists the whole Rayu catalog.
fn apply_model_picker(
    claude: &Path,
    settings_path: &Path,
    models: &BridgeModels,
    selected: &str,
    extra_args: &[String],
    argv: &mut Vec<String>,
) -> PickerInstall {
    let plan = model_picker::build_plan(models, selected);
    let version = model_picker::claude_version(claude);
    let user_settings = model_picker::user_passed_settings(extra_args);

    match model_picker::plan_action(version, user_settings, &plan) {
        model_picker::SettingsAction::Inject(document) => {
            let per_model_windows = model_picker::carries_per_model_windows(&document);
            if let Err(error) = model_picker::write_settings(settings_path, &document) {
                crate::cli::output::stderr_info(format!(
                    "Could not write the Claude Code model picker settings: {error}"
                ));
                return PickerInstall::NotInstalled;
            }
            // Right after `--model <id>` and before the passthrough arguments,
            // so a trailing prompt cannot swallow the flag's value.
            argv.splice(
                2..2,
                [
                    "--settings".to_string(),
                    settings_path.display().to_string(),
                ],
            );
            if per_model_windows {
                PickerInstall::WithPerModelWindows
            } else {
                PickerInstall::Installed
            }
        }
        model_picker::SettingsAction::SkipUserSettings => {
            crate::cli::output::stderr_info(
                "Your --settings takes precedence, so the Rayu model picker is not installed; \
                 add a `modelPicker` lineup there to list Rayu models in /model.",
            );
            PickerInstall::NotInstalled
        }
        model_picker::SettingsAction::SkipUnsupported => {
            let found = version
                .map(|(major, minor, patch)| format!("{major}.{minor}.{patch}"))
                .unwrap_or_else(|| "installed".to_string());
            let (major, minor, patch) = model_picker::MODEL_PICKER_MIN_VERSION;
            crate::cli::output::stderr_info(format!(
                "Claude Code {found} cannot list Rayu models in /model (needs {major}.{minor}.{patch} or newer); run `claude update`."
            ));
            PickerInstall::NotInstalled
        }
        model_picker::SettingsAction::SkipEmpty => PickerInstall::NotInstalled,
    }
}

/// Start Claude Code's exit code on our own process.
///
/// Claude Code owns the terminal for the session, so its non-zero status is the
/// user's answer to "did the session succeed"; wrapping it in an `anyhow` error
/// would replace it with Rayu's generic exit status 1.
fn exit_like_child(status: ExitStatus) -> ! {
    if status.success() {
        std::process::exit(0);
    }
    match status.code() {
        Some(code) => std::process::exit(code),
        None => std::process::exit(1),
    }
}

/// `claude --model <id> <passthrough...>`.
fn claude_args(model: &str, extra: &[String]) -> Vec<String> {
    let mut argv = Vec::with_capacity(extra.len() + 2);
    argv.push("--model".to_string());
    argv.push(model.to_string());
    argv.extend(extra.iter().cloned());
    argv
}

/// Run the child with the terminal handed over.
///
/// Split from [`run`] so tests can drive a fake `claude` without a daemon, a
/// token, or a real model catalog.
fn exec_claude(path: &Path, argv: &[String], env: &[(String, String)]) -> Result<ExitStatus> {
    let status = ProcessCommand::new(path)
        .args(argv)
        .envs(
            env.iter()
                .map(|(key, value)| (key.as_str(), value.as_str())),
        )
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .status()
        .with_context(|| format!("run {}", path.display()))?;
    Ok(status)
}

// ---------------------------------------------------------------------------
// Model selection
// ---------------------------------------------------------------------------

/// A resolved starting model.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ModelChoice {
    id: String,
    /// True when the user picked nothing, so the catalog default was used and
    /// the list should be shown.
    announce: bool,
}

/// Resolve the starting model.
///
/// Precedence: `--model` > last saved choice > catalog default > first model.
/// Headless runs must name a model: silently picking one from a non-interactive
/// invocation would make an automation bug look like a successful run.
fn resolve_model(
    explicit: Option<&str>,
    saved: Option<&str>,
    models: &BridgeModels,
    interactive: bool,
) -> Result<ModelChoice> {
    if let Some(requested) = explicit {
        let requested = strip_model_prefix(requested);
        if models.get(requested).is_some() {
            return Ok(ModelChoice {
                id: requested.to_string(),
                announce: false,
            });
        }
        bail!(
            "unknown model `{}`; the Rayu bridge offers: {}",
            requested,
            models.sample_ids(5)
        );
    }

    if let Some(saved) = saved
        && models.get(saved).is_some()
    {
        return Ok(ModelChoice {
            id: saved.to_string(),
            announce: false,
        });
    }

    if !interactive {
        bail!("headless launch requires --model <id>");
    }

    let default = models
        .rayu_default_model
        .as_deref()
        .filter(|id| models.get(id).is_some())
        .or_else(|| models.first_id())
        .ok_or_else(|| anyhow::anyhow!("the Rayu bridge returned no usable models"))?;

    Ok(ModelChoice {
        id: default.to_string(),
        announce: true,
    })
}

/// `--model rayu:claude-sonnet-4-6` is accepted as a convenience alias for the
/// bare catalog id.
fn strip_model_prefix(model: &str) -> &str {
    model.strip_prefix("rayu:").unwrap_or(model).trim()
}

fn announce_models(models: &BridgeModels, selected: &str) {
    crate::cli::output::stderr_info(format!(
        "Using {} via the Rayu bridge. Available models:",
        selected
    ));
    for row in &models.data {
        let marker = if row.id == selected { "*" } else { " " };
        let label = match row.display_name.as_deref() {
            Some(name) if name != row.id => format!("{} ({name})", row.id),
            _ => row.id.clone(),
        };
        let limits = match (row.max_input_tokens, row.max_tokens) {
            (Some(ctx), Some(out)) => format!(" [{ctx} in / {out} out]"),
            (Some(ctx), None) => format!(" [{ctx} in]"),
            _ => String::new(),
        };
        crate::cli::output::stderr_info(format!("  {marker} {label}{limits}"));
    }
    crate::cli::output::stderr_info("Pick another with `rayu --claude-code --model <id>`.");
}

/// Where the last Claude Code choice is remembered.
fn last_choice_path() -> PathBuf {
    crate::rayu::config_dir().join("claude-launch.json")
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct LaunchState {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    claude_code_model: Option<String>,
}

fn load_saved_model(path: &Path) -> Option<String> {
    let raw = std::fs::read_to_string(path).ok()?;
    let state: LaunchState = serde_json::from_str(&raw).ok()?;
    state
        .claude_code_model
        .map(|id| id.trim().to_string())
        .filter(|id| !id.is_empty())
}

fn save_model(path: &Path, model: &str) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
    }
    let state = LaunchState {
        claude_code_model: Some(model.to_string()),
    };
    let encoded = serde_json::to_string_pretty(&state).context("encode the launch state")?;
    let temp = path.with_extension(format!("json.{}.tmp", std::process::id()));
    std::fs::write(&temp, encoded).with_context(|| format!("write {}", temp.display()))?;
    if let Err(error) = std::fs::rename(&temp, path) {
        if let Err(remove_error) = std::fs::remove_file(&temp) {
            crate::logging::debug(&format!(
                "Could not clean up temp launch state {}: {remove_error}",
                temp.display()
            ));
        }
        return Err(error).with_context(|| format!("replace {}", path.display()));
    }
    Ok(())
}

/// Pick the catalog row whose limits apply to this launch.
///
/// Claude Code receives our `--model` first and the passthrough arguments after
/// it, so a passthrough `--model` can name the model that actually runs. The env
/// limits must describe that model, not the launcher's choice. Aliases resolve
/// back to the launcher's model (Claude Code maps them onto the tier env vars);
/// an id we don't serve leaves the limits unknown rather than inventing them.
fn limits_for<'a>(
    selected: &str,
    extra_args: &[String],
    rows: &'a [BridgeModel],
) -> Option<&'a BridgeModel> {
    let requested = passthrough_model(extra_args);
    let id = match requested.as_deref() {
        Some(requested) => {
            let requested = strip_model_prefix(requested);
            if MODEL_ALIASES.contains(&requested) {
                selected
            } else {
                requested
            }
        }
        None => selected,
    };
    rows.iter().find(|row| row.id == id)
}

/// The `--model` value in Claude Code's passthrough arguments, if any.
fn passthrough_model(args: &[String]) -> Option<String> {
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if arg == "--" {
            return None;
        }
        if let Some(value) = arg.strip_prefix("--model=") {
            return Some(value.to_string());
        }
        if arg == "--model" {
            return iter.next().cloned();
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Claude Code environment
// ---------------------------------------------------------------------------

/// Environment variables that bind one Claude Code session to the Rayu bridge.
///
/// `model` is the id Claude Code starts on; `limits` is the catalog row whose
/// numeric limits apply (see [`limits_for`]). `default_subagent_model` is the
/// bridge's eligible admin worker default, and `configured_subagent_model` is
/// the user's saved RayuCode global worker preference (`agents.swarm_model`).
/// `current_env` reads the user's existing environment so an explicit choice is
/// never overwritten.
#[allow(clippy::too_many_arguments)]
pub(crate) fn claude_env(
    base_url: &str,
    token: &str,
    model: &str,
    limits: Option<&BridgeModel>,
    tiers: &BridgeTiers,
    default_subagent_model: Option<&str>,
    configured_subagent_model: Option<&str>,
    rows: &[BridgeModel],
    current_env: impl Fn(&str) -> Option<String>,
) -> Vec<(String, String)> {
    let is_set = |key: &str| current_env(key).is_some_and(|value| !value.trim().is_empty());

    // Keep external Anthropic family aliases separate from Rayu's single worker
    // default: if an older bridge echoed the worker default into all three
    // legacy tier keys, fall back to the selected main model instead of mapping
    // opus/sonnet/haiku onto the worker default.
    let effective_tiers = if tiers_collapsed_to_worker_default(tiers, default_subagent_model) {
        BridgeTiers::default()
    } else {
        tiers.clone()
    };

    let mut env: Vec<(String, String)> = vec![
        ("ANTHROPIC_BASE_URL".to_string(), base_url.to_string()),
        ("ANTHROPIC_AUTH_TOKEN".to_string(), token.to_string()),
        ("ANTHROPIC_API_KEY".to_string(), String::new()),
        // Keep provider routing scoped to this launch even when Claude's own
        // settings name a different endpoint or cloud backend.
        (
            "CLAUDE_CODE_PROVIDER_MANAGED_BY_HOST".to_string(),
            "1".to_string(),
        ),
        ("CLAUDE_CODE_USE_BEDROCK".to_string(), String::new()),
        ("CLAUDE_CODE_USE_VERTEX".to_string(), String::new()),
        ("CLAUDE_CODE_USE_FOUNDRY".to_string(), String::new()),
        ("CLAUDE_CODE_USE_ANTHROPIC_AWS".to_string(), String::new()),
        (
            "CLAUDE_CODE_USE_ANTHROPIC_GOOGLE_CLOUD".to_string(),
            String::new(),
        ),
        ("CLAUDE_CODE_USE_MANTLE".to_string(), String::new()),
        ("CLAUDE_CODE_USE_GATEWAY".to_string(), String::new()),
        (
            "ANTHROPIC_DEFAULT_OPUS_MODEL".to_string(),
            tier_model(&effective_tiers.opus, rows, model),
        ),
        (
            "ANTHROPIC_DEFAULT_SONNET_MODEL".to_string(),
            tier_model(&effective_tiers.sonnet, rows, model),
        ),
        (
            "ANTHROPIC_DEFAULT_HAIKU_MODEL".to_string(),
            tier_model(&effective_tiers.haiku, rows, model),
        ),
        // The bridge is not Anthropic; its own reporting and feedback flows
        // would either fail or disclose a session that never left this host.
        (
            "CLAUDE_CODE_ATTRIBUTION_HEADER".to_string(),
            "0".to_string(),
        ),
        (
            "ENABLE_CLAUDEAI_MCP_SERVERS".to_string(),
            "false".to_string(),
        ),
        ("DISABLE_ERROR_REPORTING".to_string(), "1".to_string()),
        ("DISABLE_FEEDBACK_COMMAND".to_string(), "1".to_string()),
        (
            "CLAUDE_CODE_DISABLE_FEEDBACK_SURVEY".to_string(),
            "1".to_string(),
        ),
        (
            "CLAUDE_CODE_TOTAL_TOKENS_REMINDER".to_string(),
            "off".to_string(),
        ),
    ];

    // Respect an explicit user `CLAUDE_CODE_SUBAGENT_MODEL` env var. Otherwise
    // apply explicit user RayuCode worker config (including `inherit`), then
    // the eligible Rayu admin worker default, falling back to the main model.
    if !is_set("CLAUDE_CODE_SUBAGENT_MODEL") {
        let subagent = subagent_model_for_claude_code(
            configured_subagent_model,
            default_subagent_model,
            rows,
            model,
        );
        env.push(("CLAUDE_CODE_SUBAGENT_MODEL".to_string(), subagent));
    }

    // The bridge performs no server-side auto-mode checks, so Claude Code's
    // client classifier has to decide. Preserve an explicit user setting.
    if !is_set("CLAUDE_CODE_AUTO_MODE_SERVER") {
        env.push(("CLAUDE_CODE_AUTO_MODE_SERVER".to_string(), "0".to_string()));
    }

    let context = limits.and_then(|row| row.max_input_tokens);
    if let Some(context) = context {
        env.push((
            "CLAUDE_CODE_MAX_CONTEXT_TOKENS".to_string(),
            context.to_string(),
        ));
    }
    if let Some(output) = limits.and_then(|row| row.max_tokens)
        && !is_set("CLAUDE_CODE_MAX_OUTPUT_TOKENS")
    {
        env.push((
            "CLAUDE_CODE_MAX_OUTPUT_TOKENS".to_string(),
            output.min(CLAUDE_MAX_OUTPUT_TOKENS).to_string(),
        ));
    }
    if let Some(context) = context
        && context >= CLAUDE_MIN_AUTO_COMPACT_WINDOW
        && !is_set("CLAUDE_CODE_AUTO_COMPACT_WINDOW")
    {
        env.push((
            "CLAUDE_CODE_AUTO_COMPACT_WINDOW".to_string(),
            context.min(CLAUDE_MAX_AUTO_COMPACT_WINDOW).to_string(),
        ));
    }

    env
}

/// A tier slot is only usable when the catalog still lists that id.
fn tier_model(tier: &Option<String>, rows: &[BridgeModel], selected: &str) -> String {
    tier.as_deref()
        .filter(|id| rows.iter().any(|row| row.id == *id))
        .unwrap_or(selected)
        .to_string()
}

fn tiers_collapsed_to_worker_default(
    tiers: &BridgeTiers,
    default_subagent_model: Option<&str>,
) -> bool {
    let Some(worker_default) = default_subagent_model
        .map(str::trim)
        .filter(|id| !id.is_empty())
    else {
        return false;
    };
    let non_empty: Vec<&str> = [
        tiers.opus.as_deref(),
        tiers.sonnet.as_deref(),
        tiers.haiku.as_deref(),
    ]
    .into_iter()
    .flatten()
    .map(str::trim)
    .filter(|id| !id.is_empty())
    .collect();
    !non_empty.is_empty() && non_empty.iter().all(|id| *id == worker_default)
}

/// Resolve a saved global `agents.swarm_model` preference (including optional
/// `profile:<name>` or bare profile references) before passing it into
/// `claude_env`. Clear-default sentinels normalize to `None`.
pub(crate) fn resolve_configured_claude_subagent_model(
    configured_subagent_model: Option<&str>,
    profiles: &[crate::config::AgentProfile],
) -> Option<String> {
    let raw = configured_subagent_model
        .map(str::trim)
        .filter(|value| !value.is_empty())?;
    if matches!(
        raw.to_ascii_lowercase().as_str(),
        "default" | "reset" | "clear" | "none"
    ) {
        return None;
    }
    let resolved = crate::session::resolve_profile_reference(profiles, raw);
    let trimmed = resolved.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

/// Resolve `CLAUDE_CODE_SUBAGENT_MODEL`: explicit RayuCode user worker choice
/// (`inherit`/`coordinator` or an eligible Rayu bridge model id) > eligible
/// admin `default_subagent_model` > selected main `model`.
fn subagent_model_for_claude_code(
    configured_subagent_model: Option<&str>,
    default_subagent_model: Option<&str>,
    rows: &[BridgeModel],
    selected: &str,
) -> String {
    if let Some(raw) = configured_subagent_model
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        if matches!(
            raw.to_ascii_lowercase().as_str(),
            "default" | "reset" | "clear" | "none"
        ) {
            // Fall through to admin default / selected main model.
        } else if raw.eq_ignore_ascii_case("inherit") || raw.eq_ignore_ascii_case("coordinator") {
            return selected.to_string();
        } else {
            let candidate = raw
                .split_once(':')
                .filter(|(prefix, _)| prefix.trim().eq_ignore_ascii_case("rayu"))
                .map(|(_, rest)| rest.trim())
                .unwrap_or(raw);
            if rows.iter().any(|row| row.id == candidate) {
                return candidate.to_string();
            }
        }
    }
    if let Some(worker_default) = default_subagent_model
        .map(str::trim)
        .filter(|id| !id.is_empty())
        && rows.iter().any(|row| row.id == worker_default)
    {
        return worker_default.to_string();
    }
    selected.to_string()
}

// ---------------------------------------------------------------------------
// Finding and installing Claude Code
// ---------------------------------------------------------------------------

/// Locate the `claude` binary, or install it on request.
///
/// Synchronous on purpose: the installer and the binary search both block and
/// both run before the terminal is handed over.
fn ensure_claude_installed(yes: bool, interactive: bool) -> Result<PathBuf> {
    if let Some(path) = find_claude_with(|key| std::env::var(key).ok()) {
        return Ok(path);
    }

    check_installer_dependencies()?;
    if !common::confirm(
        "Claude Code is not installed. Install now?",
        yes,
        interactive,
    )? {
        bail!("claude installation cancelled");
    }

    let (program, arguments) = installer_command()?;
    crate::cli::output::stderr_info("Installing Claude Code...");
    let status = ProcessCommand::new(program)
        .args(arguments)
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .status()
        .context("run the Claude Code installer")?;
    if !status.success() {
        bail!("the Claude Code installer failed (exit {status})");
    }

    find_claude_with(|key| std::env::var(key).ok()).ok_or_else(|| {
        anyhow::anyhow!(
            "Claude Code was installed but the `claude` binary is not on PATH\n\nYou may need to restart your shell"
        )
    })
}

/// Resolve `claude` from `PATH`, then the standard installer locations.
///
/// Takes the environment as a closure so tests can drive it without mutating
/// the process environment for other threads.
fn find_claude_with(env: impl Fn(&str) -> Option<String>) -> Option<PathBuf> {
    find_claude_for(cfg!(windows), env)
}

fn find_claude_for(is_windows: bool, env: impl Fn(&str) -> Option<String>) -> Option<PathBuf> {
    // On Windows never match extensionless `claude` (npm installs a POSIX
    // `#!/bin/sh` shim beside `claude.cmd` that fails Win32 CreateProcess).
    let names: &[&str] = if is_windows {
        &["claude.exe", "claude.cmd", "claude.bat"]
    } else {
        &["claude"]
    };

    if let Some(path_var) = env("PATH") {
        for dir in std::env::split_paths(&path_var) {
            for name in names {
                let candidate = dir.join(name);
                if is_file(&candidate) {
                    return Some(candidate);
                }
            }
        }
    }

    // On Windows prefer `USERPROFILE` over `HOME`: Git Bash / MSYS2 exports a
    // POSIX `HOME=/c/Users/...` path that native Win32 filesystem calls reject.
    let home = if is_windows {
        env("USERPROFILE").or_else(|| env("HOME"))
    } else {
        env("HOME").or_else(|| env("USERPROFILE"))
    }
    .map(|value| value.trim().to_string())
    .filter(|value| !value.is_empty())?;
    let home = PathBuf::from(home);
    let mut fallback_dirs = vec![home.join(".local/bin"), home.join(".claude/local")];
    if is_windows {
        if let Some(appdata) = env("APPDATA")
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
        {
            fallback_dirs.push(PathBuf::from(appdata).join("npm"));
        } else {
            fallback_dirs.push(home.join("AppData").join("Roaming").join("npm"));
        }
    }
    for dir in fallback_dirs {
        for name in names {
            let candidate = dir.join(name);
            if is_file(&candidate) {
                return Some(candidate);
            }
        }
    }
    None
}

fn is_file(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|metadata| metadata.is_file())
}

/// The installer is a shell one-liner upstream; report what is missing instead
/// of leaving the user with a bare `sh: curl: not found`.
fn check_installer_dependencies() -> Result<()> {
    if cfg!(windows) {
        if find_in_path("powershell") || find_in_path("pwsh") {
            return Ok(());
        }
        bail!(
            "claude is not installed and PowerShell is missing. Install it first:\n  https://learn.microsoft.com/powershell/"
        );
    }

    let missing: Vec<&str> = ["curl", "bash"]
        .into_iter()
        .filter(|program| !find_in_path(program))
        .collect();
    if missing.is_empty() {
        return Ok(());
    }
    let detail = missing
        .iter()
        .map(|program| format!("  {program}"))
        .collect::<Vec<_>>()
        .join("\n");
    bail!("claude is not installed and required dependencies are missing:\n{detail}")
}

fn find_in_path(program: &str) -> bool {
    let Some(path_var) = std::env::var_os("PATH") else {
        return false;
    };
    find_in_path_for(cfg!(windows), program, &path_var)
}

fn find_in_path_for(is_windows: bool, program: &str, path_var: &std::ffi::OsStr) -> bool {
    let candidates: Vec<String> = if is_windows && Path::new(program).extension().is_none() {
        vec![
            format!("{program}.exe"),
            format!("{program}.cmd"),
            format!("{program}.bat"),
        ]
    } else {
        vec![program.to_string()]
    };
    std::env::split_paths(path_var)
        .any(|dir| candidates.iter().any(|name| is_file(&dir.join(name))))
}

fn installer_command() -> Result<(&'static str, Vec<&'static str>)> {
    if cfg!(windows) {
        let program = if find_in_path("powershell") {
            "powershell.exe"
        } else {
            "pwsh.exe"
        };
        return Ok((
            program,
            vec![
                "-NoProfile",
                "-ExecutionPolicy",
                "Bypass",
                "-Command",
                "irm https://claude.ai/install.ps1 | iex",
            ],
        ));
    }
    if cfg!(any(target_os = "linux", target_os = "macos")) {
        return Ok((
            "bash",
            vec!["-c", "curl -fsSL https://claude.ai/install.sh | bash"],
        ));
    }
    bail!("automatic Claude Code installation is not supported on this platform")
}

#[cfg(test)]
#[path = "code_tests.rs"]
mod tests;
