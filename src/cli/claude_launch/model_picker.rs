//! The `modelPicker` lineup handed to Claude Code through `--settings`.
//!
//! Claude Code builds its `/model` picker from its own built-in aliases and only
//! then appends the rows its gateway advertised; it never reads the bridge's
//! `/v1/models` by default. The documented way to replace that lineup is the
//! `modelPicker` settings key (Claude Code >= 2.1.242), which also lets each
//! Rayu model carry its own label and context/output facts.
//!
//! Claude Code has no per-model *context window* setting. The closest documented
//! mechanism is `modelSettings.<model>.autoCompactWindow` (>= 2.1.288), the
//! per-model threshold at which the conversation compacts. We emit it from the
//! catalog's context windows so switching models in the picker moves the
//! compaction boundary with the model; the global
//! `CLAUDE_CODE_MAX_CONTEXT_TOKENS` still describes the launch model only.

use std::path::{Path, PathBuf};
use std::process::{Command as ProcessCommand, Stdio};

use anyhow::{Context, Result};
use serde_json::{Map, Value, json};

use super::common::{BridgeModel, BridgeModels};

/// First Claude Code release that reads `modelPicker`.
pub(crate) const MODEL_PICKER_MIN_VERSION: (u64, u64, u64) = (2, 1, 242);

/// First release that reads a per-model `autoCompactWindow`.
pub(crate) const PER_MODEL_WINDOW_MIN_VERSION: (u64, u64, u64) = (2, 1, 288);

/// The smallest auto-compact window Claude Code accepts, and our ceiling: a
/// larger declared window is clamped by Claude Code to the model's window and
/// only risks pushing compaction past the bridge's own limit.
const MIN_AUTO_COMPACT_WINDOW: u64 = 100_000;
const MAX_AUTO_COMPACT_WINDOW: u64 = 1_000_000;

/// One `/model` picker row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PickerOption {
    pub(crate) model: String,
    pub(crate) label: String,
    pub(crate) description: Option<String>,
}

/// Everything the settings file needs, before version gating.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct PickerPlan {
    pub(crate) options: Vec<PickerOption>,
    /// `(model id, auto-compact window)` for rows that declare a window.
    pub(crate) auto_compact: Vec<(String, u64)>,
}

/// Build the lineup from the same catalog rows `/v1/models` serves.
///
/// The catalog default comes first (falling back to the launch model, then the
/// first row) and the rest keep catalog order, so the picker mirrors what the
/// bridge advertises. Unusable ids and duplicates are skipped.
pub(crate) fn build_plan(models: &BridgeModels, selected: &str) -> PickerPlan {
    let mut rows: Vec<&BridgeModel> = Vec::new();
    for row in &models.models_with_usable_ids() {
        if !rows.iter().any(|seen| seen.id == row.id) {
            rows.push(row);
        }
    }

    let default = models
        .rayu_default_model
        .as_deref()
        .filter(|id| rows.iter().any(|row| row.id == *id))
        .unwrap_or(selected);
    if let Some(index) = rows.iter().position(|row| row.id == default) {
        let first = rows.remove(index);
        rows.insert(0, first);
    }

    let mut plan = PickerPlan::default();
    for row in rows {
        plan.options.push(PickerOption {
            model: row.id.clone(),
            label: row
                .display_name
                .as_deref()
                .filter(|name| !name.trim().is_empty() && *name != row.id)
                .unwrap_or(&row.id)
                .to_string(),
            description: describe(row),
        });
        if let Some(context) = row.max_input_tokens
            && context >= MIN_AUTO_COMPACT_WINDOW
        {
            plan.auto_compact
                .push((row.id.clone(), context.min(MAX_AUTO_COMPACT_WINDOW)));
        }
    }
    plan
}

/// "1M context · 128k output" from whatever the catalog declares.
fn describe(row: &BridgeModel) -> Option<String> {
    let mut facts = Vec::new();
    if let Some(context) = row.max_input_tokens {
        facts.push(format!("{} context", compact_tokens(context)));
    }
    if let Some(output) = row.max_tokens {
        facts.push(format!("{} output", compact_tokens(output)));
    }
    (!facts.is_empty()).then(|| facts.join(" · "))
}

/// Human-readable token counts: 200000 -> "200k", 1000000 -> "1M".
fn compact_tokens(tokens: u64) -> String {
    if tokens >= 1_000_000 {
        let millions = tokens as f64 / 1_000_000.0;
        if (millions - millions.round()).abs() < 0.05 {
            format!("{}M", millions.round())
        } else {
            format!("{millions:.1}M")
        }
    } else if tokens >= 1_000 {
        format!("{}k", (tokens as f64 / 1_000.0).round())
    } else {
        tokens.to_string()
    }
}

/// What the launcher should do with a settings file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SettingsAction {
    /// Write this document and pass `--settings <path>`.
    Inject(Value),
    /// The user passed their own `--settings`: theirs wins, say so once.
    SkipUserSettings,
    /// The installed Claude Code predates `modelPicker`: leave it alone.
    SkipUnsupported,
    /// Nothing to offer (no usable rows).
    SkipEmpty,
}

/// Decide what to inject for `version` and the user's passthrough arguments.
///
/// A `None` version (unparseable `claude --version`) still injects: an unknown
/// release is more likely new than old, and Claude Code ignores keys it does
/// not know.
pub(crate) fn plan_action(
    version: Option<(u64, u64, u64)>,
    user_settings: bool,
    plan: &PickerPlan,
) -> SettingsAction {
    if user_settings {
        return SettingsAction::SkipUserSettings;
    }
    if plan.options.is_empty() {
        return SettingsAction::SkipEmpty;
    }
    if version.is_some_and(|version| version < MODEL_PICKER_MIN_VERSION) {
        return SettingsAction::SkipUnsupported;
    }

    let mut document = Map::new();
    document.insert(
        "modelPicker".to_string(),
        json!({
            "options": plan.options.iter().map(|option| {
                let mut row = Map::new();
                row.insert("model".to_string(), json!(option.model));
                row.insert("label".to_string(), json!(option.label));
                if let Some(description) = &option.description {
                    row.insert("description".to_string(), json!(description));
                }
                Value::Object(row)
            }).collect::<Vec<_>>(),
            // Only our rows, Default, and the session's own model: the
            // Anthropic built-ins and the three alias rows disappear.
            "replaceBuiltInOptions": true,
        }),
    );

    // Per-model compaction only exists from 2.1.288; older releases keep the
    // global CLAUDE_CODE_AUTO_COMPACT_WINDOW the launcher already sets.
    if version.is_some_and(|version| version >= PER_MODEL_WINDOW_MIN_VERSION)
        && !plan.auto_compact.is_empty()
    {
        let mut windows = Map::new();
        for (model, window) in &plan.auto_compact {
            windows.insert(model.clone(), json!({ "autoCompactWindow": window }));
        }
        document.insert("modelSettings".to_string(), Value::Object(windows));
    }

    SettingsAction::Inject(Value::Object(document))
}

/// Whether an injected settings document carries per-model compaction windows.
pub(crate) fn carries_per_model_windows(document: &Value) -> bool {
    document.get("modelSettings").is_some()
}

/// The `--settings` flag Claude Code would receive from the passthrough args.
pub(crate) fn user_passed_settings(args: &[String]) -> bool {
    for arg in args {
        if arg == "--" {
            return false;
        }
        if arg == "--settings" || arg.starts_with("--settings=") {
            return true;
        }
    }
    false
}

/// Read `claude --version` and parse a `major.minor.patch` out of it.
///
/// Lenient by design: releases print `2.1.345 (Claude Code)` today, but the
/// parse only needs the first dotted triple, whatever else surrounds it.
pub(crate) fn claude_version(path: &Path) -> Option<(u64, u64, u64)> {
    let output = ProcessCommand::new(path)
        .arg("--version")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    parse_version(&String::from_utf8_lossy(&output.stdout))
}

fn parse_version(raw: &str) -> Option<(u64, u64, u64)> {
    for token in raw.split(|c: char| !(c.is_ascii_alphanumeric() || c == '.')) {
        let token = token.trim_start_matches(['v', 'V']);
        let mut parts = token.split('.');
        let (Some(major), Some(minor), Some(patch)) = (parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        let (Ok(major), Ok(minor), Ok(patch)) = (
            major.parse::<u64>(),
            minor.parse::<u64>(),
            patch.parse::<u64>(),
        ) else {
            continue;
        };
        return Some((major, minor, patch));
    }
    None
}

/// Write `document` to `path` atomically with owner-only permissions.
///
/// The document never contains the bridge token (only model ids and limits), and
/// the path is regenerated on every launch so a stale lineup cannot outlive the
/// catalog it came from.
pub(crate) fn write_settings(path: &Path, document: &Value) -> Result<()> {
    let encoded = format!(
        "{}\n",
        serde_json::to_string_pretty(document).context("encode the Claude Code settings")?
    );
    if std::fs::read_to_string(path).is_ok_and(|existing| existing == encoded) {
        return set_private(path);
    }

    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
    }
    let temp = path.with_extension(format!("json.{}.tmp", std::process::id()));
    std::fs::write(&temp, &encoded).with_context(|| format!("write {}", temp.display()))?;
    if let Err(error) = set_private(&temp) {
        let _ = std::fs::remove_file(&temp);
        return Err(error);
    }
    if let Err(error) = std::fs::rename(&temp, path) {
        let _ = std::fs::remove_file(&temp);
        return Err(error).with_context(|| format!("replace {}", path.display()));
    }
    set_private(path)
}

#[cfg(unix)]
fn set_private(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
        .with_context(|| format!("restrict {}", path.display()))
}

#[cfg(not(unix))]
fn set_private(_path: &Path) -> Result<()> {
    Ok(())
}

/// `<rayu-config-dir>/claude-code-settings.json`.
pub(crate) fn settings_path() -> PathBuf {
    crate::rayu::config_dir().join("claude-code-settings.json")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::claude_launch::common::BridgeTiers;

    fn row(id: &str, name: Option<&str>, input: Option<u64>, out: Option<u64>) -> BridgeModel {
        BridgeModel {
            id: id.to_string(),
            display_name: name.map(str::to_string),
            max_input_tokens: input,
            max_tokens: out,
        }
    }

    fn catalog() -> BridgeModels {
        BridgeModels {
            data: vec![
                row(
                    "rayu-sonnet-5",
                    Some("Rayu Sonnet 5"),
                    Some(1_000_000),
                    Some(64_000),
                ),
                row("", Some("Broken"), Some(123_000), None),
                row("-not-a-model", None, None, None),
                row("rayu-haiku-5", None, Some(100_000), Some(8_000)),
                row("rayu-tiny", Some("Tiny"), Some(32_000), None),
                row(
                    "rayu-opus-5",
                    Some("Rayu Opus 5"),
                    Some(1_500_000),
                    Some(256_000),
                ),
                // Duplicate of the first row: the picker gets one entry.
                row(
                    "rayu-sonnet-5",
                    Some("Rayu Sonnet 5"),
                    Some(1_000_000),
                    Some(64_000),
                ),
            ],
            rayu_default_model: Some("rayu-haiku-5".to_string()),
            rayu_tiers: BridgeTiers::default(),
        }
    }

    fn labels(plan: &PickerPlan) -> Vec<&str> {
        plan.options.iter().map(|row| row.model.as_str()).collect()
    }

    #[test]
    fn lineup_is_default_first_in_catalog_order_with_usable_rows_only() {
        let plan = build_plan(&catalog(), "rayu-sonnet-5");
        assert_eq!(
            labels(&plan),
            vec!["rayu-haiku-5", "rayu-sonnet-5", "rayu-tiny", "rayu-opus-5"]
        );
    }

    #[test]
    fn lineup_falls_back_to_the_launch_model_then_first_row() {
        let mut models = catalog();
        models.rayu_default_model = None;
        assert_eq!(
            labels(&build_plan(&models, "rayu-tiny")),
            vec!["rayu-tiny", "rayu-sonnet-5", "rayu-haiku-5", "rayu-opus-5"]
        );
        assert_eq!(
            labels(&build_plan(&models, "rayu-retired"))[0],
            "rayu-sonnet-5"
        );
        // A default the catalog no longer lists is ignored, not invented.
        models.rayu_default_model = Some("rayu-retired".to_string());
        assert_eq!(labels(&build_plan(&models, "rayu-tiny"))[0], "rayu-tiny");
    }

    #[test]
    fn rows_carry_display_names_and_limit_facts() {
        let plan = build_plan(&catalog(), "rayu-sonnet-5");
        let sonnet = &plan.options[1];
        assert_eq!(sonnet.label, "Rayu Sonnet 5");
        assert_eq!(
            sonnet.description.as_deref(),
            Some("1M context · 64k output")
        );

        let haiku = &plan.options[0];
        // No display name: the id is the label.
        assert_eq!(haiku.label, "rayu-haiku-5");
        assert_eq!(
            haiku.description.as_deref(),
            Some("100k context · 8k output")
        );

        let tiny = &plan.options[2];
        assert_eq!(tiny.description.as_deref(), Some("32k context"));
    }

    #[test]
    fn per_model_windows_follow_the_context_floor_and_ceiling() {
        let plan = build_plan(&catalog(), "rayu-sonnet-5");
        assert_eq!(
            plan.auto_compact,
            vec![
                ("rayu-haiku-5".to_string(), 100_000),
                ("rayu-sonnet-5".to_string(), 1_000_000),
                ("rayu-opus-5".to_string(), 1_000_000),
            ]
        );
    }

    #[test]
    fn parses_lenient_versions() {
        assert_eq!(parse_version("2.1.345 (Claude Code)"), Some((2, 1, 345)));
        assert_eq!(parse_version("v2.1.242"), Some((2, 1, 242)));
        assert_eq!(
            parse_version("Claude Code 2.1.242-dev+abc"),
            Some((2, 1, 242))
        );
        assert_eq!(parse_version("2.1"), None);
        assert_eq!(parse_version("not a version"), None);
        assert_eq!(parse_version(""), None);
    }

    #[test]
    fn version_gate_skips_only_the_picker_for_old_releases() {
        let plan = build_plan(&catalog(), "rayu-sonnet-5");

        assert!(matches!(
            plan_action(Some((2, 1, 241)), false, &plan),
            SettingsAction::SkipUnsupported
        ));
        // Exactly at the floor it is supported.
        assert!(matches!(
            plan_action(Some((2, 1, 242)), false, &plan),
            SettingsAction::Inject(_)
        ));
        // Unparseable: inject rather than hide the lineup.
        assert!(matches!(
            plan_action(None, false, &plan),
            SettingsAction::Inject(_)
        ));
    }

    #[test]
    fn settings_document_has_the_picker_shape_and_no_token() {
        let plan = build_plan(&catalog(), "rayu-sonnet-5");
        let SettingsAction::Inject(document) = plan_action(Some((2, 1, 345)), false, &plan) else {
            panic!("expected an injected document");
        };

        let picker = &document["modelPicker"];
        assert_eq!(picker["replaceBuiltInOptions"], true);
        let options = picker["options"].as_array().expect("options array");
        assert_eq!(options.len(), 4);
        assert_eq!(options[0]["model"], "rayu-haiku-5");
        assert_eq!(options[0]["label"], "rayu-haiku-5");
        assert_eq!(options[0]["description"], "100k context · 8k output");
        assert_eq!(options[1]["model"], "rayu-sonnet-5");
        assert_eq!(options[1]["label"], "Rayu Sonnet 5");

        let windows = &document["modelSettings"];
        assert_eq!(windows["rayu-haiku-5"]["autoCompactWindow"], 100_000);
        assert_eq!(windows["rayu-opus-5"]["autoCompactWindow"], 1_000_000);
        // 32k is below Claude Code's floor, so that model declares nothing.
        assert!(windows.get("rayu-tiny").is_none());

        let rendered = serde_json::to_string(&document).expect("serialize");
        assert!(!rendered.contains("token"), "{rendered}");
        assert!(!rendered.contains("ANTHROPIC_"), "{rendered}");
    }

    #[test]
    fn per_model_windows_need_their_own_version_floor() {
        let plan = build_plan(&catalog(), "rayu-sonnet-5");
        let SettingsAction::Inject(mid) = plan_action(Some((2, 1, 250)), false, &plan) else {
            panic!("expected an injected document");
        };
        assert!(mid.get("modelPicker").is_some());
        assert!(mid.get("modelSettings").is_none());
        assert!(!carries_per_model_windows(&mid));

        let SettingsAction::Inject(new) = plan_action(Some((2, 1, 288)), false, &plan) else {
            panic!("expected an injected document");
        };
        assert!(carries_per_model_windows(&new));
    }

    #[test]
    fn users_own_settings_flag_wins() {
        let plan = build_plan(&catalog(), "rayu-sonnet-5");
        assert_eq!(
            plan_action(Some((2, 1, 345)), true, &plan),
            SettingsAction::SkipUserSettings
        );

        let owned = |args: &[&str]| args.iter().map(|arg| arg.to_string()).collect::<Vec<_>>();
        assert!(user_passed_settings(&owned(&["--settings", "a.json"])));
        assert!(user_passed_settings(&owned(&["--settings={\"x\":1}"])));
        assert!(!user_passed_settings(&owned(&["--verbose"])));
        // Things after `--` belong to the prompt, not to claude's flags.
        assert!(!user_passed_settings(&owned(&[
            "--",
            "--settings",
            "a.json"
        ])));
    }

    #[test]
    fn an_empty_catalog_injects_nothing() {
        let plan = build_plan(&BridgeModels::default(), "rayu-sonnet-5");
        assert!(plan.options.is_empty());
        assert_eq!(
            plan_action(Some((2, 1, 345)), false, &plan),
            SettingsAction::SkipEmpty
        );
    }

    #[test]
    fn settings_file_is_written_privately_and_atomically() {
        let dir = std::env::temp_dir().join(format!("rayu-claude-picker-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("claude-code-settings.json");
        let document = json!({"modelPicker": {"options": [], "replaceBuiltInOptions": true}});

        write_settings(&path, &document).expect("write");
        let saved: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(saved, document);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }

        // A second write replaces the content rather than appending.
        write_settings(
            &path,
            &json!({"modelPicker": {"replaceBuiltInOptions": true}}),
        )
        .expect("rewrite");
        let saved: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert!(saved["modelPicker"]["options"].is_null());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
