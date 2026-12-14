//! Built-in AI-guided setup workflows for `/claude-code` and `/claude-desktop`.
//!
//! Single source of truth shared across CLI/TUI (`rayucode-tui`), Engine turn
//! context (`rayucode-app-core`), and Harness API capabilities
//! (`rayucode-harness-api-server`), which in turn feeds Desktop App and VS Code
//! Extension. Keeping the command metadata, parser, and setup playbooks here
//! prevents drift and duplication across products.

use crate::claude_bridge::DESKTOP_PROFILE_ID;

pub const CLAUDE_CODE_COMMAND: &str = "claude-code";
pub const CLAUDE_DESKTOP_COMMAND: &str = "claude-desktop";

pub const CLAUDE_CODE_DESCRIPTION: &str =
    "Set up Claude Code CLI with Rayu (permanent API key or local bridge)";
pub const CLAUDE_DESKTOP_DESCRIPTION: &str =
    "Set up Claude Desktop app with Rayu (local bridge or direct gateway)";

pub const CLAUDE_CODE_ARG_HINT: &str = "[restore | <model>]";
pub const CLAUDE_DESKTOP_ARG_HINT: &str = "[restore]";

pub const API_KEY_PLACEHOLDER: &str = "PASTE_YOUR_RAYU_API_KEY_HERE";

/// Transcript marker used by tests and turn-context inspection.
pub const CLAUDE_SETUP_PLAYBOOK_MARKER: &str = "# Built-in Rayu Claude Setup Workflow";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BuiltinClaudeCommand {
    ClaudeCode { args: String },
    ClaudeDesktop { args: String },
}

impl BuiltinClaudeCommand {
    pub fn command_name(&self) -> &'static str {
        match self {
            Self::ClaudeCode { .. } => CLAUDE_CODE_COMMAND,
            Self::ClaudeDesktop { .. } => CLAUDE_DESKTOP_COMMAND,
        }
    }

    pub fn args(&self) -> &str {
        match self {
            Self::ClaudeCode { args } | Self::ClaudeDesktop { args } => args,
        }
    }
}

/// Parse an explicit leading `/claude-code` or `/claude-desktop` invocation.
///
/// Mirrors `slash-dispatch.ts` and `acp.rs` boundary rules:
/// - Leading whitespace escapes slash parsing so `" /claude-code"` stays a
///   plain user prompt.
/// - Only an exact command token at the start of the message matches (so
///   `/claude-code/foo` or `/claude-coder` never triggers).
pub fn parse_builtin_claude_command(input: &str) -> Option<BuiltinClaudeCommand> {
    let trimmed_end = input.trim_end();
    let rest = trimmed_end.strip_prefix('/')?;
    if rest.is_empty() || rest.starts_with(char::is_whitespace) {
        return None;
    }

    let (token, trailing) = match rest.find(char::is_whitespace) {
        Some(idx) => (&rest[..idx], rest[idx..].trim()),
        None => (rest, ""),
    };
    if token.contains('/') {
        return None;
    }

    if token.eq_ignore_ascii_case(CLAUDE_CODE_COMMAND) {
        Some(BuiltinClaudeCommand::ClaudeCode {
            args: trailing.to_string(),
        })
    } else if token.eq_ignore_ascii_case(CLAUDE_DESKTOP_COMMAND) {
        Some(BuiltinClaudeCommand::ClaudeDesktop {
            args: trailing.to_string(),
        })
    } else {
        None
    }
}

/// Anthropic-compatible Rayu gateway base URL (`{gateway_base}/anthropic`).
///
/// The Rayu gateway mounts Anthropic Messages endpoints at
/// `/anthropic/v1/models`, `/anthropic/v1/messages`, and
/// `/anthropic/v1/messages/count_tokens` (bare `/v1/messages` returns HTTP 403).
/// Both Claude Code (`ANTHROPIC_BASE_URL`) and Claude Desktop
/// (`inferenceGatewayBaseUrl`) append `/v1/...` directly to this base.
pub fn anthropic_gateway_base() -> String {
    anthropic_gateway_base_from(&crate::rayu::gateway_base())
}

fn anthropic_gateway_base_from(gateway_base: &str) -> String {
    let trimmed = gateway_base.trim_end_matches('/');
    if trimmed.ends_with("/anthropic") {
        trimmed.to_string()
    } else {
        format!("{trimmed}/anthropic")
    }
}

/// Build the structured `<system-reminder>` playbook injected on the turn where
/// the user explicitly runs `/claude-code` or `/claude-desktop`.
pub fn build_setup_reminder(cmd: &BuiltinClaudeCommand) -> String {
    let anthropic_base = anthropic_gateway_base();
    let api_keys_url = crate::rayu::api_keys_url();
    match cmd {
        BuiltinClaudeCommand::ClaudeCode { args } => {
            build_claude_code_playbook(args, &anthropic_base, &api_keys_url)
        }
        BuiltinClaudeCommand::ClaudeDesktop { args } => {
            build_claude_desktop_playbook(args, &anthropic_base, &api_keys_url)
        }
    }
}

fn build_claude_code_playbook(args: &str, anthropic_base: &str, api_keys_url: &str) -> String {
    let arg_note = if args.is_empty() {
        "User invoked `/claude-code` with no extra arguments.".to_string()
    } else {
        format!("User invoked `/claude-code` with arguments: `{args}`.")
    };

    format!(
        r#"{CLAUDE_SETUP_PLAYBOOK_MARKER} (`/claude-code` — Claude Code CLI)

{arg_note}

You are guiding and performing setup specifically for **Claude Code CLI** (`claude` in the terminal).
If the user actually wants **Claude Desktop app**, tell them to run `/claude-desktop` instead (keep the two flows separate).

## 1. Determine Mode (ask before mutating files unless already specified)
- If the user passed `restore`: skip to **Restore Mode** below.
- Otherwise, briefly check `claude --version` first, then ask which setup mode they prefer (unless they already stated it):
  1. **Permanent Direct Rayu Gateway (Recommended for Pro / Plus / Max / Team plans):** Configures `~/.claude/settings.json` and `~/.claude.json` directly against `{anthropic_base}` using a `RAYU_API_KEY`. After setup, the user runs `claude` directly in any terminal with **zero local proxy** and no daemon dependency.
  2. **Local Bridge Mode (`rayu --claude-code`):** Works with browser OAuth and Free/Basic plans too; launches Claude Code through Rayu's local daemon bridge.
  3. **Restore:** Reverts Claude Code back to default Anthropic settings.

## 2. Check Claude Code CLI
- Run `claude --version` (cross-platform: bash on macOS/Linux, PowerShell on Windows).
- If `claude` is missing, offer to install it (macOS/Linux: `curl -fsSL https://claude.ai/install.sh | bash`; Windows PowerShell: `irm https://claude.ai/install.ps1 | iex`) and wait for confirmation before running the installer.
- If the installed version is older than `2.1.242` (or `2.1.288` for per-model compaction windows), mention that `claude update` unlocks the full `/model` picker lineup.

## 3. Permanent Direct Mode — Rayu API Key Preference (REQUIRED)
- Silently check whether `RAYU_API_KEY` is already set in the process environment or persisted in `~/.rayu/rayu.env` (Windows: `%USERPROFILE%\.rayu\rayu.env`). **NEVER echo, log, or print any raw API key (`rayu_sk_live_...`) to stdout or chat.**
- Direct the user to generate a RayuCode API key (`rayu_sk_live_...`) on the dashboard: `{api_keys_url}` (Pro, Plus, Max, or Team plan).
- Explicitly ask how they prefer to supply the key:
  - *(Only if a saved key already exists locally)* **Option 0 — Reuse the saved `RAYU_API_KEY`** already configured on this machine.
  - **Option A — Paste the API key right here into the current Rayu prompt input bar** (works identically in Rayu TUI, VS Code Extension, or Desktop App): once they paste it, validate it against `{anthropic_base}/v1/models`, save it with owner-only permissions (`0600` on Unix / user-only ACL on Windows) to `~/.rayu/rayu.env` and `~/.claude/settings.json`, **never repeat the full key back** (only masked `rayu_sk_live_…XXXX`), and verify live connectivity.
  - **Option B — Paste the API key directly into Claude's config file yourself** (keep the key out of chat): write `~/.claude/settings.json` using the placeholder `"{API_KEY_PLACEHOLDER}"` (plus `~/.claude.json`), populate the latest model list if accessible via the current Rayu session/bridge (or ask their preferred default model), print the exact path to `~/.claude/settings.json` and the `ANTHROPIC_AUTH_TOKEN` line to replace, and invite them to reply `"done"` if they want you to verify connectivity afterward.

## 4. Fetch Latest Live Models from Rayu Gateway (NEVER hardcode model IDs)
- When a real `RAYU_API_KEY` is available, fetch the live catalog:
  `GET {anthropic_base}/v1/models` with header `Authorization: Bearer <key>`.
- Never hardcode Rayu model IDs. Parse the live `data[]` rows (`id`, `display_name`/`label`, `max_input_tokens`/`contextWindow`).
- Default model selection:
  - If the user passed a specific `<model>` argument and it exists in `data[]`, use it.
  - Otherwise pick the first usable non-empty model (or ask if they prefer a specific one from the fetched list).
- Build `modelPicker`:
  - `replaceBuiltInOptions`: `true`
  - `options`: one entry per usable model `{{"model": id, "label": display_name || label || id, "description": "<context> context"}}` (with the selected default first).
- Build `modelSettings`:
  - For each model with `contextWindow >= 100000`, set `modelSettings[id].autoCompactWindow = min(contextWindow, 1000000)`.

## 5. Back Up & Permanently Merge Both Claude Code Files
- Target files:
  - Settings file: `~/.claude/settings.json` (Windows: `%USERPROFILE%\.claude\settings.json`)
  - User state file: `~/.claude.json` (Windows: `%USERPROFILE%\.claude.json`)
- **Backup once:** Before modifying either file, if `<file>.rayu-backup` does not exist and `<file>` exists, copy `<file>` to `<file>.rayu-backup`.
- **Cross-OS JSON writing rule:** Always write **UTF-8 without BOM** (on Windows PowerShell, NEVER use PowerShell 5.1 `Set-Content -Encoding UTF8` which inserts a UTF-8 BOM that breaks JSON parsers; use `[System.IO.File]::WriteAllText($path, $json, [System.Text.UTF8Encoding]::new($false))`, Python, or Node) and write atomically via temp file + rename.
- **Conflicting shell env check:** Check whether `ANTHROPIC_API_KEY` or `ANTHROPIC_BASE_URL` is exported in the user's shell profile (`~/.zshrc`, `~/.bashrc`, or Windows User env) so old exports don't surprise them; setting `"ANTHROPIC_API_KEY": ""` inside `~/.claude/settings.json` `env` keeps Claude Code cleanly on `ANTHROPIC_AUTH_TOKEN`.
- **Safe JSON merge (NEVER overwrite unrelated keys like `mcpServers`, `permissions`, `hooks`, or `projects`!):**
  - In `~/.claude/settings.json` (write atomically via temp file + rename, owner-only permissions `0600` on Unix):
    - Merge under `"env"`:
      - `"ANTHROPIC_BASE_URL": "{anthropic_base}"`
      - `"ANTHROPIC_AUTH_TOKEN": "<key or {API_KEY_PLACEHOLDER}>"`
      - `"ANTHROPIC_API_KEY": ""`
      - `"ANTHROPIC_MODEL": "<default_model>"`
      - `"ANTHROPIC_DEFAULT_SONNET_MODEL": "<sonnet_or_default>"`
      - `"ANTHROPIC_DEFAULT_OPUS_MODEL": "<opus_or_default>"`
      - `"ANTHROPIC_DEFAULT_HAIKU_MODEL": "<haiku_or_default>"`
      - `"CLAUDE_CODE_SUBAGENT_MODEL": "<default_model>"`
      - `"CLAUDE_CODE_PROVIDER_MANAGED_BY_HOST": "1"`
      - `"CLAUDE_CODE_USE_BEDROCK": ""`, `"CLAUDE_CODE_USE_VERTEX": ""`, `"CLAUDE_CODE_USE_FOUNDRY": ""`, `"CLAUDE_CODE_USE_ANTHROPIC_AWS": ""`, `"CLAUDE_CODE_USE_ANTHROPIC_GOOGLE_CLOUD": ""`, `"CLAUDE_CODE_USE_MANTLE": ""`, `"CLAUDE_CODE_USE_GATEWAY": ""`
      - `"ENABLE_CLAUDEAI_MCP_SERVERS": "false"`, `"CLAUDE_CODE_ATTRIBUTION_HEADER": "0"`, `"DISABLE_ERROR_REPORTING": "1"`, `"DISABLE_FEEDBACK_COMMAND": "1"`, `"CLAUDE_CODE_DISABLE_FEEDBACK_SURVEY": "1"`
    - Set `"modelPicker"` and `"modelSettings"` from Step 4 (omit `modelSettings` if empty).
  - In `~/.claude.json` (write atomically via temp file + rename):
    - Set `"hasCompletedOnboarding": true` while preserving every other existing key.

## 6. Verify & Finish
- Confirm both `~/.claude/settings.json` and `~/.claude.json` parse as valid JSON.
- If a real key was configured, run a free verification call to `POST {anthropic_base}/v1/messages/count_tokens` with the selected default model (`Authorization: Bearer <key>`, `anthropic-version: 2023-06-01`, minimal message) and verify HTTP 200 without printing the key.
- Summarize the active default model, number of live Rayu models loaded into `/model`, and remind the user they can now run `claude` directly in any terminal (re-run `/claude-code` anytime to refresh models, or `/claude-code restore` to revert).

## Restore Mode (`/claude-code restore`)
- Confirm before restoring if ambiguous.
- Remove the Rayu-managed keys from `~/.claude/settings.json` (`env.ANTHROPIC_BASE_URL` when pointing to Rayu, `env.ANTHROPIC_AUTH_TOKEN`, `env.ANTHROPIC_API_KEY`, `env.ANTHROPIC_MODEL`, `env.ANTHROPIC_DEFAULT_*_MODEL`, `env.CLAUDE_CODE_SUBAGENT_MODEL`, `env.CLAUDE_CODE_PROVIDER_MANAGED_BY_HOST`, `env.CLAUDE_CODE_USE_*`, telemetry overrides, `modelPicker`, `modelSettings`) — or restore from `~/.claude/settings.json.rayu-backup` if the user prefers — while preserving unrelated user settings and `~/.claude.json` MCP/project data.
"#
    )
}

fn build_claude_desktop_playbook(args: &str, anthropic_base: &str, api_keys_url: &str) -> String {
    let arg_note = if args.is_empty() {
        "User invoked `/claude-desktop` with no extra arguments.".to_string()
    } else {
        format!("User invoked `/claude-desktop` with arguments: `{args}`.")
    };

    format!(
        r#"{CLAUDE_SETUP_PLAYBOOK_MARKER} (`/claude-desktop` — Claude Desktop App)

{arg_note}

You are guiding and performing setup specifically for **Claude Desktop App** (the macOS / Windows GUI app).
If the user actually wants **Claude Code CLI** (`claude` in the terminal), tell them to run `/claude-code` instead (keep the two flows separate).

## 1. Platform & Installation Check
- Check the current OS first:
  - **Linux:** Claude Desktop's third-party gateway profile is only supported on macOS and Windows. Inform the user clearly and suggest `/claude-code` for terminal Claude Code on Linux.
  - **macOS / Windows:** Check whether Claude Desktop is installed:
    - macOS: `/Applications/Claude.app`, `~/Applications/Claude.app`, or `mdfind "kMDItemCFBundleIdentifier == 'com.anthropic.claudefordesktop'"`.
    - Windows: classic `%LOCALAPPDATA%\Programs\Claude` / `%LOCALAPPDATA%\AnthropicClaude\app-*`, `%ProgramFiles%\Claude`, `%LOCALAPPDATA%\Microsoft\WindowsApps`, AND MSIX / Microsoft Store packages via `Get-StartApps` / `Get-AppxPackage -Name '*Claude*'`.
    - If not installed, share `https://claude.com/download` and stop until installed.

## 2. Determine Mode (ask before mutating files unless already specified)
- If the user passed `restore`: run `rayu --claude-app-restore` (or restore `deploymentMode: "1p"` and remove Rayu keys across all standard and Windows MSIX `LocalCache` profile roots), then confirm with the user before restarting Claude Desktop.
- Otherwise, clearly explain the two supported modes and ask which the user prefers:
  1. **Option 1 — Full Rayu Catalog via Fixed Local Bridge (Recommended for DeepSeek, GLM, Kimi, Qwen, MiniMax + Claude models):**
     - Why: Claude Desktop enforces an Anthropic model-ID validator (`isLikelyAnthropicModelId`) that rejects raw non-Claude vendor IDs on direct gateways. Rayu's local Desktop bridge maps the top 5 non-Claude Rayu models behind Desktop's allowed Claude route slots (plus Claude-named models directly) and keeps the shared CLI daemon available while serving.
     - Action: Run `rayu --claude-app` (after confirming Rayu auth via `rayu login` or `RAYU_API_KEY`, and asking before restarting a running Claude Desktop).
  2. **Option 2 — Permanent Direct Rayu Gateway (Zero Local Proxy — Claude-named Rayu models only):**
     - Works permanently without running the Rayu daemon, using `{anthropic_base}` + a `RAYU_API_KEY`, for usable Rayu models whose IDs contain `claude` (e.g. `claude-sonnet-5.5`, `us.anthropic.claude-sonnet-4-6`, `us.anthropic.claude-opus-4-6`). Explain honestly that non-Claude models (DeepSeek/GLM/Kimi/Qwen/MiniMax) require Option 1 because of Claude Desktop's client-side validator.
     - API Key Preference (REQUIRED for Option 2):
       - Silently check whether `RAYU_API_KEY` already exists in env or `~/.rayu/rayu.env` (**never echo any raw key**).
       - Direct the user to generate a RayuCode API key (`rayu_sk_live_...`) at `{api_keys_url}` and ask whether they prefer to:
         - *(If already saved)* **Reuse the saved `RAYU_API_KEY`**,
         - **Paste the key into the current Rayu prompt input bar** (TUI, VS Code Extension, or Desktop App) — validate against `GET {anthropic_base}/v1/models`, save `0600` to `~/.rayu/rayu.env`, write the managed 3p profile without repeating the raw key back, and verify, OR
         - **Paste the key directly into Claude Desktop's profile JSON themselves** — write `"{API_KEY_PLACEHOLDER}"` into `inferenceGatewayApiKey`, print the exact profile path (`configLibrary/{DESKTOP_PROFILE_ID}.json`), and offer to verify once they reply `"done"`.
     - Fetch live models from `GET {anthropic_base}/v1/models` (never hardcode!), filter to usable IDs containing `claude` (case-insensitive), back up existing files once (`.rayu-backup`), write UTF-8 **without BOM** atomically, and merge across every active profile root:
       - macOS: `~/Library/Application Support/Claude` and `~/Library/Application Support/Claude-3p`
       - Windows: `%LOCALAPPDATA%\Claude` / `Claude-3p` (or `Claude Nest` / `Claude Nest-3p`), `%APPDATA%\Claude` / `Claude-3p` if present, PLUS any MSIX cache under `%LOCALAPPDATA%\Packages\Claude_*\LocalCache\Local\` and `LocalCache\Roaming\`
       - `Claude-3p/configLibrary/{DESKTOP_PROFILE_ID}.json`: `inferenceProvider: "gateway"`, `inferenceGatewayBaseUrl: "{anthropic_base}"`, `inferenceGatewayApiKey: "<key or {API_KEY_PLACEHOLDER}>"`, `inferenceGatewayAuthScheme: "bearer"`, `deploymentDisplayName: "Rayu"`, `chatTabEnabled: true`, `disableDeploymentModeChooser: true`, `coworkEgressAllowedHosts: ["*"]`, `disableEssentialTelemetry: true`, `disableNonessentialTelemetry: true`, `inferenceModels: [...]` (no `behavesAs`).
       - `Claude-3p/configLibrary/_meta.json`: `appliedId: "{DESKTOP_PROFILE_ID}"` + entry `{{"id": "{DESKTOP_PROFILE_ID}", "name": "Rayu"}}`.
       - `Claude/claude_desktop_config.json` & `Claude-3p/claude_desktop_config.json`: `"deploymentMode": "3p"`.
  3. **Option 3 — Restore:** Revert Claude Desktop to normal Anthropic first-party mode (`rayu --claude-app-restore`).

## 3. Verify & Restart
- Confirm written JSON files parse cleanly.
- If Claude Desktop is running, ask the user before quitting/restarting it (because Claude Desktop persists in-memory settings on exit, reapply after quit before reopening).
- Summarize the active mode, models configured, and how to restore anytime with `/claude-desktop restore` or `rayu --claude-app-restore`.
"#
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_separated_claude_code_and_claude_desktop_commands() {
        assert_eq!(
            parse_builtin_claude_command("/claude-code"),
            Some(BuiltinClaudeCommand::ClaudeCode {
                args: String::new(),
            })
        );
        assert_eq!(
            parse_builtin_claude_command("/CLAUDE-CODE restore"),
            Some(BuiltinClaudeCommand::ClaudeCode {
                args: "restore".to_string(),
            })
        );
        assert_eq!(
            parse_builtin_claude_command("/claude-code   deepseek-v4.1-flash-cloud  "),
            Some(BuiltinClaudeCommand::ClaudeCode {
                args: "deepseek-v4.1-flash-cloud".to_string(),
            })
        );
        assert_eq!(
            parse_builtin_claude_command("/claude-desktop"),
            Some(BuiltinClaudeCommand::ClaudeDesktop {
                args: String::new(),
            })
        );
        assert_eq!(
            parse_builtin_claude_command("/claude-desktop restore"),
            Some(BuiltinClaudeCommand::ClaudeDesktop {
                args: "restore".to_string(),
            })
        );
    }

    #[test]
    fn rejects_escaped_paths_and_unrelated_commands() {
        for input in [
            " /claude-code",
            "\t/claude-desktop",
            "/claude-coder",
            "/claude-code/settings.json",
            "/claude-desktop-extra",
            "/claude",
            "hello /claude-code",
            "/",
            "",
        ] {
            assert_eq!(
                parse_builtin_claude_command(input),
                None,
                "input should not match: {input:?}"
            );
        }
    }

    #[test]
    fn playbooks_cover_dashboard_key_options_and_both_config_files() {
        let code = build_setup_reminder(&BuiltinClaudeCommand::ClaudeCode {
            args: String::new(),
        });
        assert!(code.contains(CLAUDE_SETUP_PLAYBOOK_MARKER));
        assert!(code.contains("dashboard/api-keys"));
        assert!(code.contains("prompt input bar"));
        assert!(code.contains(API_KEY_PLACEHOLDER));
        assert!(code.contains("~/.claude/settings.json"));
        assert!(code.contains("~/.claude.json"));
        assert!(code.contains("hasCompletedOnboarding"));
        assert!(code.contains("/anthropic/v1/models"));
        assert!(code.contains("/anthropic/v1/messages/count_tokens"));
        assert!(code.contains("UTF-8 without BOM"));
        assert!(code.contains("/claude-desktop"));

        let desktop = build_setup_reminder(&BuiltinClaudeCommand::ClaudeDesktop {
            args: String::new(),
        });
        assert!(desktop.contains(CLAUDE_SETUP_PLAYBOOK_MARKER));
        assert!(desktop.contains("dashboard/api-keys"));
        assert!(desktop.contains(API_KEY_PLACEHOLDER));
        assert!(desktop.contains(DESKTOP_PROFILE_ID));
        assert!(desktop.contains("/anthropic/v1/models"));
        assert!(desktop.contains("Packages\\Claude_*\\LocalCache"));
        assert!(desktop.contains("isLikelyAnthropicModelId"));
        assert!(desktop.contains("/claude-code"));
        assert_eq!(
            anthropic_gateway_base_from("https://gateway.rayucode.com/"),
            "https://gateway.rayucode.com/anthropic"
        );
        assert_eq!(
            anthropic_gateway_base_from("https://gateway.rayucode.com/anthropic/"),
            "https://gateway.rayucode.com/anthropic"
        );
    }
}
