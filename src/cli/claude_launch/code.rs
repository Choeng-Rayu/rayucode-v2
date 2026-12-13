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
    let mut env = claude_env(
        &base_url,
        &token,
        &choice.id,
        limits,
        &models.rayu_tiers,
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
    let temp = path.with_extension("json.tmp");
    std::fs::write(&temp, encoded).with_context(|| format!("write {}", temp.display()))?;
    std::fs::rename(&temp, path).with_context(|| format!("replace {}", path.display()))?;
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
/// numeric limits apply (see [`limits_for`]). `current_env` reads the user's
/// existing environment so an explicit choice is never overwritten.
pub(crate) fn claude_env(
    base_url: &str,
    token: &str,
    model: &str,
    limits: Option<&BridgeModel>,
    tiers: &BridgeTiers,
    rows: &[BridgeModel],
    current_env: impl Fn(&str) -> Option<String>,
) -> Vec<(String, String)> {
    let is_set = |key: &str| current_env(key).is_some_and(|value| !value.trim().is_empty());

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
            tier_model(&tiers.opus, rows, model),
        ),
        (
            "ANTHROPIC_DEFAULT_SONNET_MODEL".to_string(),
            tier_model(&tiers.sonnet, rows, model),
        ),
        (
            "ANTHROPIC_DEFAULT_HAIKU_MODEL".to_string(),
            tier_model(&tiers.haiku, rows, model),
        ),
        ("CLAUDE_CODE_SUBAGENT_MODEL".to_string(), model.to_string()),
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

/// Resolve `claude` from `PATH`, then the two places its installer uses.
///
/// Takes the environment as a closure so tests can drive it without mutating
/// the process environment for other threads.
fn find_claude_with(env: impl Fn(&str) -> Option<String>) -> Option<PathBuf> {
    let names: &[&str] = if cfg!(windows) {
        &["claude.exe", "claude.cmd", "claude"]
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

    let home = env("HOME")
        .or_else(|| env("USERPROFILE"))
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())?;
    let home = PathBuf::from(home);
    for dir in [home.join(".local/bin"), home.join(".claude/local")] {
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
    std::env::split_paths(&path_var).any(|dir| is_file(&dir.join(program)))
}

fn installer_command() -> Result<(&'static str, Vec<&'static str>)> {
    if cfg!(windows) {
        let program = if find_in_path("powershell") {
            "powershell"
        } else {
            "pwsh"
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
mod tests {
    use super::*;

    fn row(id: &str, input: Option<u64>, out: Option<u64>) -> BridgeModel {
        BridgeModel {
            id: id.to_string(),
            display_name: None,
            max_input_tokens: input,
            max_tokens: out,
        }
    }

    fn catalog() -> BridgeModels {
        BridgeModels {
            data: vec![
                row("rayu-sonnet-4-6", Some(200_000), Some(64_000)),
                row("rayu-opus-4-6", Some(200_000), Some(32_000)),
                row("rayu-haiku-4-6", Some(100_000), Some(8_000)),
            ],
            rayu_default_model: Some("rayu-sonnet-4-6".to_string()),
            rayu_tiers: BridgeTiers {
                opus: Some("rayu-opus-4-6".to_string()),
                sonnet: Some("rayu-sonnet-4-6".to_string()),
                haiku: Some("rayu-haiku-4-6".to_string()),
            },
        }
    }

    fn env_map(pairs: &[(String, String)]) -> std::collections::HashMap<String, String> {
        pairs.iter().cloned().collect()
    }

    fn no_overrides(_: &str) -> Option<String> {
        None
    }

    #[test]
    fn env_pins_the_bridge_and_clears_competing_providers() {
        let models = catalog();
        let limits = models.get("rayu-sonnet-4-6");
        let env = env_map(&claude_env(
            "http://127.0.0.1:7644",
            "tok-123",
            "rayu-sonnet-4-6",
            limits,
            &models.rayu_tiers,
            &models.data,
            no_overrides,
        ));

        assert_eq!(
            env["ANTHROPIC_BASE_URL"],
            "http://127.0.0.1:7644".to_string()
        );
        assert_eq!(env["ANTHROPIC_AUTH_TOKEN"], "tok-123".to_string());
        assert_eq!(env["ANTHROPIC_API_KEY"], "");
        assert_eq!(env["CLAUDE_CODE_PROVIDER_MANAGED_BY_HOST"], "1");
        for key in [
            "CLAUDE_CODE_USE_BEDROCK",
            "CLAUDE_CODE_USE_VERTEX",
            "CLAUDE_CODE_USE_FOUNDRY",
            "CLAUDE_CODE_USE_ANTHROPIC_AWS",
            "CLAUDE_CODE_USE_ANTHROPIC_GOOGLE_CLOUD",
            "CLAUDE_CODE_USE_MANTLE",
            "CLAUDE_CODE_USE_GATEWAY",
        ] {
            assert_eq!(env[key], "", "{key} must be cleared");
        }
        // Explicitly forbidden: these would disable telemetry/auto-update for
        // every Claude Code run, not only this one.
        assert!(!env.contains_key("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC"));
        assert!(!env.contains_key("DISABLE_TELEMETRY"));
    }

    #[test]
    fn env_routes_each_tier_to_its_catalog_model() {
        let models = catalog();
        let env = env_map(&claude_env(
            "http://127.0.0.1:7644",
            "tok",
            "rayu-sonnet-4-6",
            models.get("rayu-sonnet-4-6"),
            &models.rayu_tiers,
            &models.data,
            no_overrides,
        ));
        assert_eq!(env["ANTHROPIC_DEFAULT_OPUS_MODEL"], "rayu-opus-4-6");
        assert_eq!(env["ANTHROPIC_DEFAULT_SONNET_MODEL"], "rayu-sonnet-4-6");
        assert_eq!(env["ANTHROPIC_DEFAULT_HAIKU_MODEL"], "rayu-haiku-4-6");
        assert_eq!(env["CLAUDE_CODE_SUBAGENT_MODEL"], "rayu-sonnet-4-6");
        assert_eq!(env["CLAUDE_CODE_AUTO_MODE_SERVER"], "0");
    }

    #[test]
    fn env_falls_back_to_the_selected_model_when_a_tier_is_absent_or_unknown() {
        let models = BridgeModels {
            data: vec![row("rayu-sonnet-4-6", Some(200_000), Some(64_000))],
            rayu_default_model: Some("rayu-sonnet-4-6".to_string()),
            rayu_tiers: BridgeTiers {
                opus: None,
                // Not in `data`, so Claude Code would 404 on it.
                sonnet: Some("rayu-retired-model".to_string()),
                haiku: None,
            },
        };
        let env = env_map(&claude_env(
            "http://127.0.0.1:7644",
            "tok",
            "rayu-sonnet-4-6",
            models.get("rayu-sonnet-4-6"),
            &models.rayu_tiers,
            &models.data,
            no_overrides,
        ));
        for key in [
            "ANTHROPIC_DEFAULT_OPUS_MODEL",
            "ANTHROPIC_DEFAULT_SONNET_MODEL",
            "ANTHROPIC_DEFAULT_HAIKU_MODEL",
        ] {
            assert_eq!(env[key], "rayu-sonnet-4-6", "{key}");
        }
    }

    #[test]
    fn env_carries_context_and_caps_output_and_autocompact() {
        let models = catalog();
        let limits = models.get("rayu-sonnet-4-6").expect("row");
        let env = env_map(&claude_env(
            "http://127.0.0.1:7644",
            "tok",
            "rayu-sonnet-4-6",
            Some(limits),
            &models.rayu_tiers,
            &models.data,
            no_overrides,
        ));
        assert_eq!(env["CLAUDE_CODE_MAX_CONTEXT_TOKENS"], "200000");
        assert_eq!(env["CLAUDE_CODE_MAX_OUTPUT_TOKENS"], "64000");
        assert_eq!(env["CLAUDE_CODE_AUTO_COMPACT_WINDOW"], "200000");
    }

    #[test]
    fn env_clamps_huge_output_and_omits_small_autocompact() {
        let limits = BridgeModels {
            data: vec![row("big", Some(90_000), Some(500_000))],
            ..Default::default()
        };
        let env = env_map(&claude_env(
            "http://127.0.0.1:7644",
            "tok",
            "big",
            limits.get("big"),
            &BridgeTiers::default(),
            &limits.data,
            no_overrides,
        ));
        assert_eq!(env["CLAUDE_CODE_MAX_OUTPUT_TOKENS"], "128000");
        // 90k is below the 100k floor: leave compaction to the user.
        assert!(!env.contains_key("CLAUDE_CODE_AUTO_COMPACT_WINDOW"));
        assert_eq!(env["CLAUDE_CODE_MAX_CONTEXT_TOKENS"], "90000");
    }

    #[test]
    fn env_preserves_user_overrides() {
        let models = catalog();
        let limits = models.get("rayu-sonnet-4-6").expect("row");
        let env = env_map(&claude_env(
            "http://127.0.0.1:7644",
            "tok",
            "rayu-sonnet-4-6",
            Some(limits),
            &models.rayu_tiers,
            &models.data,
            |key| match key {
                "CLAUDE_CODE_MAX_OUTPUT_TOKENS" => Some("4096".to_string()),
                "CLAUDE_CODE_AUTO_COMPACT_WINDOW" => Some("150000".to_string()),
                "CLAUDE_CODE_AUTO_MODE_SERVER" => Some("1".to_string()),
                _ => None,
            },
        ));
        assert!(!env.contains_key("CLAUDE_CODE_MAX_OUTPUT_TOKENS"));
        assert!(!env.contains_key("CLAUDE_CODE_AUTO_COMPACT_WINDOW"));
        assert!(!env.contains_key("CLAUDE_CODE_AUTO_MODE_SERVER"));
    }

    #[test]
    fn env_omits_limits_when_the_row_is_unknown() {
        let models = catalog();
        let env = env_map(&claude_env(
            "http://127.0.0.1:7644",
            "tok",
            "rayu-unknown",
            None,
            &models.rayu_tiers,
            &models.data,
            no_overrides,
        ));
        assert!(!env.contains_key("CLAUDE_CODE_MAX_CONTEXT_TOKENS"));
        assert!(!env.contains_key("CLAUDE_CODE_MAX_OUTPUT_TOKENS"));
        assert!(!env.contains_key("CLAUDE_CODE_AUTO_COMPACT_WINDOW"));
    }

    #[test]
    fn passthrough_model_reads_both_forms_and_stops_at_double_dash() {
        let owned = |args: &[&str]| args.iter().map(|arg| arg.to_string()).collect::<Vec<_>>();
        assert_eq!(
            passthrough_model(&owned(&["--verbose", "--model", "opus"])),
            Some("opus".to_string())
        );
        assert_eq!(
            passthrough_model(&owned(&["--model=haiku"])),
            Some("haiku".to_string())
        );
        assert_eq!(passthrough_model(&owned(&["--", "--model", "opus"])), None);
        assert_eq!(passthrough_model(&owned(&["--model"])), None);
        assert_eq!(passthrough_model(&owned(&[])), None);
    }

    #[test]
    fn limits_follow_the_passthrough_model_and_resolve_aliases() {
        let models = catalog();
        let owned = |args: &[&str]| args.iter().map(|arg| arg.to_string()).collect::<Vec<_>>();

        // Nothing passed through: the launcher's own choice applies.
        let limits = limits_for("rayu-sonnet-4-6", &[], &models.data).expect("selected row");
        assert_eq!(limits.id, "rayu-sonnet-4-6");

        // An alias means "the launcher's model", not a catalog id.
        let limits = limits_for(
            "rayu-sonnet-4-6",
            &owned(&["--model", "opus"]),
            &models.data,
        )
        .expect("alias row");
        assert_eq!(limits.id, "rayu-sonnet-4-6");

        // A concrete other id takes its own limits.
        let limits = limits_for(
            "rayu-sonnet-4-6",
            &owned(&["--model=rayu-opus-4-6"]),
            &models.data,
        )
        .expect("opus row");
        assert_eq!(limits.max_tokens, Some(32_000));

        // Unknown ids get no limits rather than borrowed ones.
        assert!(
            limits_for(
                "rayu-sonnet-4-6",
                &owned(&["--model", "gpt-5"]),
                &models.data
            )
            .is_none()
        );
    }

    #[test]
    fn model_resolution_prefers_flag_then_saved_then_default() {
        let models = catalog();
        assert_eq!(
            resolve_model(
                Some("rayu-opus-4-6"),
                Some("rayu-haiku-4-6"),
                &models,
                false
            )
            .unwrap(),
            ModelChoice {
                id: "rayu-opus-4-6".to_string(),
                announce: false
            }
        );
        assert_eq!(
            resolve_model(None, Some("rayu-haiku-4-6"), &models, false).unwrap(),
            ModelChoice {
                id: "rayu-haiku-4-6".to_string(),
                announce: false
            }
        );
        // A saved choice the catalog no longer lists is ignored.
        assert_eq!(
            resolve_model(None, Some("rayu-retired"), &models, true).unwrap(),
            ModelChoice {
                id: "rayu-sonnet-4-6".to_string(),
                announce: true
            }
        );
    }

    #[test]
    fn model_resolution_falls_back_to_first_row_without_a_catalog_default() {
        let mut models = catalog();
        models.rayu_default_model = None;
        let choice = resolve_model(None, None, &models, true).unwrap();
        assert_eq!(choice.id, "rayu-sonnet-4-6");
        assert!(choice.announce);
    }

    #[test]
    fn model_resolution_rejects_unknown_ids_and_headless_guesses() {
        let models = catalog();
        let error = resolve_model(Some("gpt-5"), None, &models, true)
            .unwrap_err()
            .to_string();
        assert!(error.contains("rayu-sonnet-4-6"), "{error}");

        let error = resolve_model(None, None, &models, false)
            .unwrap_err()
            .to_string();
        assert_eq!(error, "headless launch requires --model <id>");
    }

    #[test]
    fn model_resolution_accepts_the_rayu_prefix() {
        let models = catalog();
        let choice = resolve_model(Some("rayu:rayu-opus-4-6"), None, &models, false).unwrap();
        assert_eq!(choice.id, "rayu-opus-4-6");
    }

    #[test]
    fn claude_args_put_the_selected_model_first() {
        let argv = claude_args(
            "rayu-sonnet-4-6",
            &["--verbose".to_string(), "--resume".to_string()],
        );
        assert_eq!(
            argv,
            vec![
                "--model".to_string(),
                "rayu-sonnet-4-6".to_string(),
                "--verbose".to_string(),
                "--resume".to_string()
            ]
        );
    }

    /// A fake `claude` that reports a version, so no real binary is needed.
    #[cfg(unix)]
    fn fake_claude(dir: &Path, version_line: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        std::fs::create_dir_all(dir).unwrap();
        let script = dir.join("claude");
        std::fs::write(
            &script,
            format!("#!/bin/sh\ncase \"$1\" in --version) echo '{version_line}';; esac\nexit 0\n"),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        script
    }

    #[cfg(unix)]
    #[test]
    fn picker_settings_land_right_after_the_model_flag() {
        let models = catalog();
        let dir = std::env::temp_dir().join(format!("rayu-claude-apply-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let claude = fake_claude(&dir, "2.1.345 (Claude Code)");
        let settings = dir.join("claude-code-settings.json");

        let mut argv = claude_args("rayu-sonnet-4-6", &["msg".to_string()]);
        let installed = apply_model_picker(
            &claude,
            &settings,
            &models,
            "rayu-sonnet-4-6",
            &["msg".to_string()],
            &mut argv,
        );
        assert_eq!(installed, PickerInstall::WithPerModelWindows);
        assert_eq!(
            argv,
            vec![
                "--model".to_string(),
                "rayu-sonnet-4-6".to_string(),
                "--settings".to_string(),
                settings.display().to_string(),
                "msg".to_string()
            ]
        );
        assert!(settings.is_file());

        // The user's own --settings suppresses ours entirely.
        let mut argv = claude_args("rayu-sonnet-4-6", &[]);
        let extra = vec!["--settings".to_string(), "mine.json".to_string()];
        assert_eq!(
            apply_model_picker(
                &claude,
                &settings,
                &models,
                "rayu-sonnet-4-6",
                &extra,
                &mut argv
            ),
            PickerInstall::NotInstalled
        );
        assert_eq!(
            argv,
            vec!["--model".to_string(), "rayu-sonnet-4-6".to_string()]
        );

        // An older binary gets no settings and no flag.
        let old = fake_claude(&dir.join("old"), "2.1.200 (Claude Code)");
        let mut argv = claude_args("rayu-sonnet-4-6", &[]);
        assert_eq!(
            apply_model_picker(&old, &settings, &models, "rayu-sonnet-4-6", &[], &mut argv),
            PickerInstall::NotInstalled
        );
        assert_eq!(argv.len(), 2);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn saved_model_round_trips_and_ignores_corrupt_state() {
        let dir = std::env::temp_dir().join(format!("rayu-claude-launch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("claude-launch.json");

        assert_eq!(load_saved_model(&path), None);
        save_model(&path, "rayu-opus-4-6").unwrap();
        assert_eq!(load_saved_model(&path), Some("rayu-opus-4-6".to_string()));

        std::fs::write(&path, "not json").unwrap();
        assert_eq!(load_saved_model(&path), None);

        std::fs::write(&path, r#"{"claude_code_model":"   "}"#).unwrap();
        assert_eq!(load_saved_model(&path), None);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn finds_claude_on_path_then_in_the_installer_locations() {
        let dir = std::env::temp_dir().join(format!("rayu-claude-find-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path_dir = dir.join("path-bin");
        let home = dir.join("home");
        std::fs::create_dir_all(&path_dir).unwrap();
        std::fs::create_dir_all(home.join(".claude/local")).unwrap();
        std::fs::create_dir_all(home.join(".local/bin")).unwrap();

        let bin_name = if cfg!(windows) {
            "claude.exe"
        } else {
            "claude"
        };
        let on_path = path_dir.join(bin_name);
        std::fs::write(&on_path, "#!/bin/sh\n").unwrap();

        // PATH wins.
        let found = find_claude_with(|key| match key {
            "PATH" => Some(path_dir.display().to_string()),
            "HOME" => Some(home.display().to_string()),
            _ => None,
        });
        assert_eq!(found.as_deref(), Some(on_path.as_path()));

        // Empty PATH: fall through to ~/.claude/local before ~/.local/bin.
        let claude_local = home.join(".claude/local").join(bin_name);
        std::fs::write(&claude_local, "#!/bin/sh\n").unwrap();
        let found = find_claude_with(|key| match key {
            "PATH" => Some(dir.join("empty").display().to_string()),
            "HOME" => Some(home.display().to_string()),
            _ => None,
        });
        assert_eq!(found.as_deref(), Some(claude_local.as_path()));

        // Nothing anywhere.
        let found = find_claude_with(|key| match key {
            "PATH" => Some(dir.join("empty").display().to_string()),
            "HOME" => Some(dir.join("no-home").display().to_string()),
            _ => None,
        });
        assert!(found.is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Run a freshly written script, retrying `ETXTBSY`.
    ///
    /// libtest runs these in parallel, so another test's `Command::spawn` fork can
    /// inherit this thread's script file descriptor while it is still open for
    /// writing, and the exec then fails with "Text file busy". That window is
    /// microseconds and only exists in this test harness, not in the launch path.
    #[cfg(unix)]
    fn run_retrying_etxtbsy(mut run: impl FnMut() -> Result<ExitStatus>) -> Result<ExitStatus> {
        for _ in 0..50 {
            match run() {
                Err(error)
                    if error
                        .root_cause()
                        .downcast_ref::<std::io::Error>()
                        .is_some_and(|io| io.raw_os_error() == Some(libc::ETXTBSY)) =>
                {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                other => return other,
            }
        }
        run()
    }

    #[cfg(unix)]
    #[test]
    fn exec_claude_passes_env_and_argv_to_the_child() {
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir().join(format!("rayu-claude-exec-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let script = dir.join("claude");
        let dump = dir.join("dump.txt");
        let body = format!(
            "#!/bin/sh\n{{ printf '%s\\n' \"$@\"; env | grep '^ANTHROPIC_' | sort; }} > '{}'\n",
            dump.display()
        );
        std::fs::write(&script, body).unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

        let argv = vec!["--model".to_string(), "rayu-sonnet-4-6".to_string()];
        let env = vec![
            (
                "ANTHROPIC_BASE_URL".to_string(),
                "http://127.0.0.1:7644".to_string(),
            ),
            ("ANTHROPIC_AUTH_TOKEN".to_string(), "tok-abc".to_string()),
        ];
        let status =
            run_retrying_etxtbsy(|| exec_claude(&script, &argv, &env)).expect("child should run");
        assert!(status.success(), "fake claude failed: {status}");

        let dumped = std::fs::read_to_string(&dump).unwrap();
        assert!(dumped.contains("--model"), "{dumped}");
        assert!(dumped.contains("rayu-sonnet-4-6"), "{dumped}");
        assert!(
            dumped.contains("ANTHROPIC_BASE_URL=http://127.0.0.1:7644"),
            "{dumped}"
        );
        assert!(dumped.contains("ANTHROPIC_AUTH_TOKEN=tok-abc"), "{dumped}");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn exec_claude_propagates_a_non_zero_status() {
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir().join(format!("rayu-claude-exit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let script = dir.join("claude");
        std::fs::write(&script, "#!/bin/sh\nexit 7\n").unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

        let status = exec_claude(&script, &[], &[]).expect("child should run");
        assert_eq!(status.code(), Some(7));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
