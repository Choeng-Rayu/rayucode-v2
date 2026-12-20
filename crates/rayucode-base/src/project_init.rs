//! Deterministic `RAYU.md` project initializer for both explicit `/init`
//! commands (CLI, TUI, Desktop, VS Code) and automatic first-authorized-edit
//! initialization.
//!
//! Safety and cache invariants:
//! - Never overwrites existing `RAYU.md` without explicit `--force` (or
//!   `--refresh` updating only the bounded managed markers while preserving
//!   all custom user sections verbatim).
//! - Auto-init skips ONLY when an existing Rayu instruction file (`RAYU.md`,
//!   `.rayu/RAYU.md`, or `RAYU.local.md`) already exists; when `AGENTS.md` or
//!   `CLAUDE.md` exists, auto-init creates a concise complementary `RAYU.md`
//!   without duplicating prose from those files.
//! - Uses atomic `OpenOptions::create_new(true)` for creation so concurrent
//!   agents can never clobber an existing file.
//! - Never mutates an active session's frozen `static_part` mid-conversation.

use crate::project_map::{ProjectSnapshot, inspect_project};
use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{LazyLock, Mutex};

pub const MANAGED_START: &str = "<!-- rayu:managed-start -->";
pub const MANAGED_END: &str = "<!-- rayu:managed-end -->";

const SHALLOW_MAX_CHARS: usize = 2_400;
const DEEP_MAX_CHARS: usize = 4_200;
const MAX_PERSISTED_INIT_RECORDS: usize = 1_000;

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
struct ProjectInitRecord {
    #[serde(default)]
    initialized_at: u64,
    #[serde(default)]
    suppressed_by_deletion: bool,
}

#[derive(Default)]
struct ProjectInitStateCache {
    loaded_path: Option<PathBuf>,
    records: HashMap<String, ProjectInitRecord>,
}

static PROJECT_INIT_STATE: LazyLock<Mutex<ProjectInitStateCache>> =
    LazyLock::new(|| Mutex::new(ProjectInitStateCache::default()));

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

fn project_init_state_path() -> PathBuf {
    crate::storage::durable_state_dir().join("project_init_state.json")
}

fn canonical_project_key(project_root: &Path) -> String {
    std::fs::canonicalize(project_root)
        .unwrap_or_else(|_| project_root.to_path_buf())
        .to_string_lossy()
        .into_owned()
}

fn prune_init_records(records: &mut HashMap<String, ProjectInitRecord>) {
    if records.len() <= MAX_PERSISTED_INIT_RECORDS {
        return;
    }
    let mut ages: Vec<u64> = records.values().map(|r| r.initialized_at).collect();
    ages.sort_unstable_by(|a, b| b.cmp(a));
    let cutoff = ages[MAX_PERSISTED_INIT_RECORDS - 1];
    records.retain(|_, r| r.initialized_at >= cutoff);
}

fn with_init_state<T>(f: impl FnOnce(&mut HashMap<String, ProjectInitRecord>) -> (T, bool)) -> T {
    let path = project_init_state_path();
    let mut guard = PROJECT_INIT_STATE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if guard.loaded_path.as_ref() != Some(&path) {
        guard.records = if path.is_file() {
            match crate::storage::read_json(&path) {
                Ok(records) => records,
                Err(err) => {
                    crate::logging::debug(&format!(
                        "project_init: failed to read state {}: {err}",
                        path.display()
                    ));
                    HashMap::new()
                }
            }
        } else {
            HashMap::new()
        };
        guard.loaded_path = Some(path.clone());
    }
    let (result, dirty) = f(&mut guard.records);
    if dirty {
        prune_init_records(&mut guard.records);
        if let Some(dir) = path.parent()
            && let Err(err) = crate::storage::ensure_dir(dir)
        {
            crate::logging::debug(&format!(
                "project_init: failed to create state dir {}: {err}",
                dir.display()
            ));
        }
        if let Err(err) = crate::storage::write_json(&path, &guard.records) {
            crate::logging::debug(&format!(
                "project_init: failed to persist state {}: {err}",
                path.display()
            ));
        }
    }
    result
}

/// Record that `project_root` now has an initialized `RAYU.md` (clearing any
/// prior deletion suppression when triggered by explicit `/init`).
fn record_project_initialized(project_root: &Path) {
    let key = canonical_project_key(project_root);
    let ts = now_secs();
    with_init_state(|records| {
        records.insert(
            key,
            ProjectInitRecord {
                initialized_at: ts,
                suppressed_by_deletion: false,
            },
        );
        ((), true)
    });
}

/// Explicitly record that a Rayu instruction file in `project_root` was
/// intentionally deleted so future edits do not automatically resurrect it.
pub fn mark_rayu_md_intentionally_deleted(project_root: &Path) {
    let key = canonical_project_key(project_root);
    let ts = now_secs();
    with_init_state(|records| {
        let entry = records.entry(key).or_default();
        if entry.initialized_at == 0 {
            entry.initialized_at = ts;
        }
        entry.suppressed_by_deletion = true;
        ((), true)
    });
}

/// True if `path` resolves to one of the root Rayu instruction files
/// (`RAYU.md`, `.rayu/RAYU.md`, `RAYU.local.md`) inside `project_root`.
pub fn is_root_rayu_instruction_path(project_root: &Path, path: &Path) -> bool {
    let root_canon =
        std::fs::canonicalize(project_root).unwrap_or_else(|_| project_root.to_path_buf());
    let resolved = if path.is_absolute() {
        path.to_path_buf()
    } else {
        project_root.join(path)
    };
    let target_canon = std::fs::canonicalize(&resolved).unwrap_or_else(|_| {
        if let (Some(parent), Some(file_name)) = (resolved.parent(), resolved.file_name())
            && let Ok(parent_canon) = std::fs::canonicalize(parent)
        {
            parent_canon.join(file_name)
        } else {
            resolved
        }
    });
    let Ok(rel) = target_canon.strip_prefix(&root_canon) else {
        return false;
    };
    let rel_str = rel.to_string_lossy().replace('\\', "/");
    matches!(
        rel_str.as_str(),
        "RAYU.md" | ".rayu/RAYU.md" | "RAYU.local.md"
    )
}

/// Check git status and recent history to detect an intentional deletion of
/// `RAYU.md` or `.rayu/RAYU.md` even on a fresh machine with no local state.
fn was_rayu_md_deleted_in_git(project_root: &Path) -> bool {
    if !project_root.join(".git").exists() {
        return false;
    }
    // 1. Staged or unstaged deletion in the current working tree/index.
    if let Ok(out) = Command::new("git")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .args([
            "-C",
            &project_root.to_string_lossy(),
            "status",
            "--porcelain",
            "--",
            "RAYU.md",
            ".rayu/RAYU.md",
        ])
        .output()
        && out.status.success()
    {
        let stdout = String::from_utf8_lossy(&out.stdout);
        for line in stdout.lines() {
            let bytes = line.as_bytes();
            if bytes.len() >= 2 && (bytes[0] == b'D' || bytes[1] == b'D') {
                return true;
            }
        }
    }
    // 2. Most recent commit touching RAYU.md or .rayu/RAYU.md deleted it.
    if let Ok(out) = Command::new("git")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .args([
            "-C",
            &project_root.to_string_lossy(),
            "log",
            "-n",
            "1",
            "--name-status",
            "--format=",
            "--",
            "RAYU.md",
            ".rayu/RAYU.md",
        ])
        .output()
        && out.status.success()
    {
        let stdout = String::from_utf8_lossy(&out.stdout);
        if stdout.lines().any(|line| line.starts_with("D\t")) {
            return true;
        }
    }
    false
}

/// True when automatic `RAYU.md` initialization should be suppressed for
/// `project_root` because a previously created or tracked `RAYU.md` was
/// intentionally deleted. Explicit `/init` bypasses this suppression.
pub fn is_auto_init_suppressed_by_deletion(project_root: &Path) -> bool {
    if !existing_rayu_instruction_files(project_root).is_empty() {
        return false;
    }
    let key = canonical_project_key(project_root);
    let suppressed_in_state = with_init_state(|records| {
        if let Some(rec) = records.get_mut(&key) {
            if rec.suppressed_by_deletion {
                return (true, false);
            }
            if rec.initialized_at > 0 {
                // RayuCode previously initialized RAYU.md here and it is now
                // absent -> user intentionally deleted it.
                rec.suppressed_by_deletion = true;
                return (true, true);
            }
        }
        (false, false)
    });
    if suppressed_in_state {
        return true;
    }
    if was_rayu_md_deleted_in_git(project_root) {
        mark_rayu_md_intentionally_deleted(project_root);
        return true;
    }
    false
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InitMode {
    CreateOnly,
    RefreshManaged,
    ForceOverwrite,
    DryRun,
    Status,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InitOptions {
    pub mode: InitMode,
    pub deep: bool,
}

impl Default for InitOptions {
    fn default() -> Self {
        Self {
            mode: InitMode::CreateOnly,
            deep: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct InitOutcome {
    /// One of `"created"`, `"refreshed"`, `"overwritten"`, `"skipped"`, `"dry_run"`, `"status"`.
    pub action: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    pub deep: bool,
    pub existing_rayu_files: Vec<String>,
    pub existing_peer_files: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub has_managed_markers: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub up_to_date: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview: Option<String>,
}

impl InitOutcome {
    pub fn summary_message(&self) -> String {
        match self.action.as_str() {
            "created" => format!(
                "Created {}{} (applies to future sessions; active session prompt cache unchanged).",
                self.path.as_deref().unwrap_or("RAYU.md"),
                if self.deep { " (deep)" } else { "" }
            ),
            "refreshed" => format!(
                "Refreshed managed section in {}{} (custom notes preserved).",
                self.path.as_deref().unwrap_or("RAYU.md"),
                if self.deep { " (deep)" } else { "" }
            ),
            "overwritten" => format!(
                "Overwrote {}{}.",
                self.path.as_deref().unwrap_or("RAYU.md"),
                if self.deep { " (deep)" } else { "" }
            ),
            "skipped" => format!(
                "Skipped RAYU.md initialization: {}",
                self.reason
                    .as_deref()
                    .unwrap_or("an existing Rayu instruction file is already present")
            ),
            "dry_run" => format!(
                "Dry run preview for {}{}:\n\n{}",
                self.path.as_deref().unwrap_or("RAYU.md"),
                if self.deep { " (deep)" } else { "" },
                self.preview.as_deref().unwrap_or("")
            ),
            "status" => {
                let rayu = if self.existing_rayu_files.is_empty() {
                    "none".to_string()
                } else {
                    self.existing_rayu_files.join(", ")
                };
                let peers = if self.existing_peer_files.is_empty() {
                    "none".to_string()
                } else {
                    self.existing_peer_files.join(", ")
                };
                let state = match (self.has_managed_markers, self.up_to_date) {
                    (Some(true), Some(true)) => "managed block up to date".to_string(),
                    (Some(true), Some(false)) => {
                        "managed block differs from current manifests (run /init --refresh)"
                            .to_string()
                    }
                    (Some(false), _) => format!(
                        "custom {} without managed markers",
                        self.path.as_deref().unwrap_or("RAYU.md")
                    ),
                    _ if !self.existing_rayu_files.is_empty() => format!(
                        "initialized via {} (root RAYU.md not created)",
                        self.existing_rayu_files.join(", ")
                    ),
                    _ if let Some(reason) = &self.reason => reason.clone(),
                    _ => "not initialized (run /init or /init --deep)".to_string(),
                };
                format!(
                    "Project init status:\n- Rayu instruction files: {rayu}\n- Peer instruction files: {peers}\n- State: {state}"
                )
            }
            _ => self.reason.clone().unwrap_or_else(|| self.action.clone()),
        }
    }
}

/// Parse slash/runtime arguments for `/init`.
pub fn parse_init_args(args: &[String]) -> Result<InitOptions> {
    let mut opts = InitOptions::default();
    let mut explicit_mode: Option<InitMode> = None;

    for raw in args {
        let token = raw.trim();
        if token.is_empty() {
            continue;
        }
        match token.to_ascii_lowercase().as_str() {
            "--deep" | "deep" => opts.deep = true,
            "--refresh" | "refresh" => {
                set_mode(&mut explicit_mode, InitMode::RefreshManaged)?;
            }
            "--force" | "force" => {
                set_mode(&mut explicit_mode, InitMode::ForceOverwrite)?;
            }
            "--dry-run" | "dry-run" | "preview" => {
                set_mode(&mut explicit_mode, InitMode::DryRun)?;
            }
            "--status" | "status" | "show" => {
                set_mode(&mut explicit_mode, InitMode::Status)?;
            }
            other => bail!(
                "Unknown /init argument '{other}'. Supported: --deep, --refresh, --force, --dry-run, --status"
            ),
        }
    }

    if let Some(mode) = explicit_mode {
        opts.mode = mode;
    }
    Ok(opts)
}

fn set_mode(slot: &mut Option<InitMode>, next: InitMode) -> Result<()> {
    if let Some(prev) = *slot
        && prev != next
    {
        bail!(
            "Conflicting /init modes: specify only one of --status, --dry-run, --refresh, or --force"
        );
    }
    *slot = Some(next);
    Ok(())
}

/// Whether automatic first-edit `RAYU.md` creation is enabled.
pub fn auto_init_rayu_md_enabled() -> bool {
    if let Ok(raw) = std::env::var("RAYU_AUTO_INIT_RAYU_MD") {
        let lower = raw.trim().to_ascii_lowercase();
        if matches!(lower.as_str(), "0" | "false" | "off" | "no") {
            return false;
        }
        if matches!(lower.as_str(), "1" | "true" | "on" | "yes") {
            return true;
        }
    }
    crate::config::config().agents.auto_init_rayu_md
}

pub fn existing_rayu_instruction_files(project_root: &Path) -> Vec<String> {
    ["RAYU.md", ".rayu/RAYU.md", "RAYU.local.md"]
        .into_iter()
        .filter(|rel| project_root.join(rel).is_file())
        .map(str::to_string)
        .collect()
}

pub fn existing_peer_instruction_files(project_root: &Path) -> Vec<String> {
    ["AGENTS.md", "CLAUDE.md"]
        .into_iter()
        .filter(|rel| project_root.join(rel).is_file())
        .map(str::to_string)
        .collect()
}

/// Reject system/home/temp directories so auto-init only writes inside genuine
/// projects with `.git` or a recognized manifest.
pub fn is_eligible_auto_init_root(project_root: &Path) -> bool {
    if !project_root.is_dir() {
        return false;
    }
    let canon = std::fs::canonicalize(project_root).unwrap_or_else(|_| project_root.to_path_buf());
    if canon.parent().is_none() {
        return false;
    }
    if let Some(home) = dirs::home_dir() {
        let home_canon = std::fs::canonicalize(&home).unwrap_or(home);
        if canon == home_canon {
            return false;
        }
    }
    let temp_canon =
        std::fs::canonicalize(std::env::temp_dir()).unwrap_or_else(|_| std::env::temp_dir());
    if canon == temp_canon || canon == Path::new("/tmp") || canon == Path::new("/var/tmp") {
        return false;
    }
    inspect_project(&canon, false).is_project_root
}

/// Whether `edited_path` is an eligible workspace source edit (inside
/// `project_root`, outside `.git/` and `.rayu/`, and not an instruction file).
pub fn is_eligible_source_edit(project_root: &Path, edited_path: &Path) -> bool {
    let root_canon =
        std::fs::canonicalize(project_root).unwrap_or_else(|_| project_root.to_path_buf());
    let resolved = if edited_path.is_absolute() {
        edited_path.to_path_buf()
    } else {
        project_root.join(edited_path)
    };
    let target_canon = std::fs::canonicalize(&resolved).unwrap_or_else(|_| {
        // Handle deleted/not-yet-materialized targets (e.g. symlinked workspace
        // root + deleted file in apply_patch) by canonicalizing the parent dir.
        if let (Some(parent), Some(file_name)) = (resolved.parent(), resolved.file_name())
            && let Ok(parent_canon) = std::fs::canonicalize(parent)
        {
            parent_canon.join(file_name)
        } else {
            resolved
        }
    });
    let Ok(rel) = target_canon.strip_prefix(&root_canon) else {
        return false;
    };
    if rel.as_os_str().is_empty() {
        return false;
    }
    for comp in rel.components() {
        if let std::path::Component::Normal(name) = comp
            && let Some(s) = name.to_str()
            && matches!(s, ".git" | ".rayu" | ".hg" | ".svn")
        {
            return false;
        }
    }
    if let Some(file_name) = rel.file_name().and_then(|s| s.to_str())
        && matches!(
            file_name,
            "AGENTS.md" | "CLAUDE.md" | "RAYU.md" | "RAYU.local.md"
        )
    {
        return false;
    }
    true
}

/// Build the managed section (between `MANAGED_START` and `MANAGED_END`).
///
/// When peer instruction files (`AGENTS.md`, `CLAUDE.md`) already exist,
/// generates a concise complementary snapshot pointing to them and avoiding
/// duplicating their prose.
pub fn render_managed_block(
    project_root: &Path,
    snap: &ProjectSnapshot,
    peer_files: &[String],
    deep: bool,
) -> String {
    let mut lines = vec![MANAGED_START.to_string()];

    if let Some(ref name) = snap.project_name {
        lines.push(format!("- Project: `{name}`"));
    } else if let Some(dir_name) = project_root.file_name().and_then(|n| n.to_str()) {
        lines.push(format!("- Project: `{dir_name}`"));
    }
    if !snap.ecosystems.is_empty() {
        lines.push(format!("- Stack: {}", snap.ecosystems.join(", ")));
    }
    if !peer_files.is_empty() {
        lines.push(format!(
            "- Complementary scope: existing root instructions (`{}`) remain authoritative for workflow/policy; keep this file focused on Rayu-specific orientation and verification commands without duplicating them.",
            peer_files.join("`, `")
        ));
    }
    if !snap.top_level_dirs.is_empty() {
        lines.push(format!(
            "- Top-level directories: `{}`",
            snap.top_level_dirs.join("`, `")
        ));
    }
    if !snap.workspace_members.is_empty() {
        let cap = if deep { 40 } else { 14 };
        let shown: Vec<&str> = snap
            .workspace_members
            .iter()
            .take(cap)
            .map(String::as_str)
            .collect();
        let suffix = if snap.workspace_members.len() > cap {
            format!(" (+{} more)", snap.workspace_members.len() - cap)
        } else {
            String::new()
        };
        lines.push(format!(
            "- Workspaces/packages: `{}`{suffix}",
            shown.join("`, `")
        ));
    }
    if deep && !snap.deep_entries.is_empty() {
        lines.push(format!(
            "- Key entry points: `{}`",
            snap.deep_entries.join("`, `")
        ));
    }
    if !snap.verify_hints.is_empty() {
        lines.push("- Targeted verification:".to_string());
        for hint in snap.verify_hints.iter().take(6) {
            lines.push(format!("  - `{hint}`"));
        }
    }
    // Trust boundary: never copy Level-5 untrusted README prose into Level-3
    // trusted `RAYU.md` instructions. README excerpts stay isolated inside
    // `<untrusted_repo_readme>` in session context only.

    lines.push(MANAGED_END.to_string());

    let max_chars = if deep {
        DEEP_MAX_CHARS
    } else {
        SHALLOW_MAX_CHARS
    };
    let mut body = lines.join("\n");
    if body.len() > max_chars {
        let room = max_chars.saturating_sub(MANAGED_END.len() + 2);
        let clipped = crate::util::truncate_str(&body, room);
        let safe = clipped.rfind('\n').map_or(clipped, |nl| &clipped[..nl]);
        body = format!("{safe}\n{MANAGED_END}");
    }
    body
}

pub fn render_full_rayu_md(project_root: &Path, deep: bool) -> String {
    let snap = inspect_project(project_root, deep);
    let peers = existing_peer_instruction_files(project_root);
    let managed = render_managed_block(project_root, &snap, &peers, deep);
    format!(
        "# RayuCode Project Context\n\n\
         {managed}\n\n\
         ## Project Notes\n\n\
         <!-- Add RayuCode-specific notes below; `/init --refresh` preserves everything outside the managed markers. -->\n"
    )
}

fn replace_managed_section(existing: &str, new_managed: &str) -> Option<String> {
    let start = existing.find(MANAGED_START)?;
    let after_start = start + MANAGED_START.len();
    let end_rel = existing[after_start..].find(MANAGED_END)?;
    let end = after_start + end_rel + MANAGED_END.len();
    let mut updated = String::with_capacity(existing.len() + new_managed.len());
    updated.push_str(&existing[..start]);
    updated.push_str(new_managed);
    updated.push_str(&existing[end..]);
    Some(updated)
}

fn extract_managed_section(existing: &str) -> Option<&str> {
    let start = existing.find(MANAGED_START)?;
    let after_start = start + MANAGED_START.len();
    let end_rel = existing[after_start..].find(MANAGED_END)?;
    let end = after_start + end_rel + MANAGED_END.len();
    Some(&existing[start..end])
}

/// Run explicit `/init` against `project_root`.
pub fn run_init(project_root: &Path, opts: InitOptions) -> Result<InitOutcome> {
    if !project_root.is_dir() {
        bail!(
            "Project directory does not exist: {}",
            project_root.display()
        );
    }

    let rayu_path = project_root.join("RAYU.md");
    let existing_rayu = existing_rayu_instruction_files(project_root);
    let existing_peers = existing_peer_instruction_files(project_root);
    let snap = inspect_project(project_root, opts.deep);
    let expected_managed = render_managed_block(project_root, &snap, &existing_peers, opts.deep);

    match opts.mode {
        InitMode::Status => {
            let inspect_rel = if rayu_path.is_file() {
                Some("RAYU.md")
            } else if project_root.join(".rayu/RAYU.md").is_file() {
                Some(".rayu/RAYU.md")
            } else {
                None
            };
            let (has_markers, up_to_date) = if let Some(rel) = inspect_rel {
                let raw = match std::fs::read_to_string(project_root.join(rel)) {
                    Ok(content) => content,
                    Err(err) => {
                        crate::logging::debug(&format!(
                            "project_init: failed to read {}: {err}",
                            project_root.join(rel).display()
                        ));
                        String::new()
                    }
                };
                match extract_managed_section(&raw) {
                    Some(current) => (Some(true), Some(current.trim() == expected_managed.trim())),
                    None => (Some(false), None),
                }
            } else {
                (None, None)
            };
            let reason =
                if existing_rayu.is_empty() && is_auto_init_suppressed_by_deletion(project_root) {
                    Some("auto-init suppressed after deletion (run /init to recreate)".to_string())
                } else {
                    None
                };
            Ok(InitOutcome {
                action: "status".to_string(),
                path: inspect_rel
                    .map(str::to_string)
                    .or_else(|| existing_rayu.first().cloned()),
                deep: opts.deep,
                existing_rayu_files: existing_rayu,
                existing_peer_files: existing_peers,
                has_managed_markers: has_markers,
                up_to_date,
                reason,
                preview: None,
            })
        }
        InitMode::DryRun => {
            let preview = render_full_rayu_md(project_root, opts.deep);
            Ok(InitOutcome {
                action: "dry_run".to_string(),
                path: Some("RAYU.md".to_string()),
                deep: opts.deep,
                existing_rayu_files: existing_rayu,
                existing_peer_files: existing_peers,
                has_managed_markers: None,
                up_to_date: None,
                reason: None,
                preview: Some(preview),
            })
        }
        InitMode::CreateOnly => {
            if !existing_rayu.is_empty() {
                return Ok(InitOutcome {
                    action: "skipped".to_string(),
                    path: Some(existing_rayu[0].clone()),
                    deep: opts.deep,
                    existing_rayu_files: existing_rayu.clone(),
                    existing_peer_files: existing_peers,
                    has_managed_markers: None,
                    up_to_date: None,
                    reason: Some(format!(
                        "existing Rayu instruction file found ({}); use /init --refresh or /init --force",
                        existing_rayu.join(", ")
                    )),
                    preview: None,
                });
            }
            let content = render_full_rayu_md(project_root, opts.deep);
            match OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&rayu_path)
            {
                Ok(mut file) => {
                    file.write_all(content.as_bytes())?;
                    record_project_initialized(project_root);
                    Ok(InitOutcome {
                        action: "created".to_string(),
                        path: Some("RAYU.md".to_string()),
                        deep: opts.deep,
                        existing_rayu_files: vec!["RAYU.md".to_string()],
                        existing_peer_files: existing_peers,
                        has_managed_markers: Some(true),
                        up_to_date: Some(true),
                        reason: None,
                        preview: None,
                    })
                }
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => Ok(InitOutcome {
                    action: "skipped".to_string(),
                    path: Some("RAYU.md".to_string()),
                    deep: opts.deep,
                    existing_rayu_files: vec!["RAYU.md".to_string()],
                    existing_peer_files: existing_peers,
                    has_managed_markers: None,
                    up_to_date: None,
                    reason: Some(
                        "RAYU.md already exists; use /init --refresh or /init --force".to_string(),
                    ),
                    preview: None,
                }),
                Err(err) => Err(err.into()),
            }
        }
        InitMode::RefreshManaged => {
            if !rayu_path.is_file() {
                return run_init(
                    project_root,
                    InitOptions {
                        mode: InitMode::CreateOnly,
                        deep: opts.deep,
                    },
                );
            }
            let existing = std::fs::read_to_string(&rayu_path)?;
            let Some(updated) = replace_managed_section(&existing, &expected_managed) else {
                return Ok(InitOutcome {
                    action: "skipped".to_string(),
                    path: Some("RAYU.md".to_string()),
                    deep: opts.deep,
                    existing_rayu_files: existing_rayu,
                    existing_peer_files: existing_peers,
                    has_managed_markers: Some(false),
                    up_to_date: None,
                    reason: Some(
                        "RAYU.md has no managed markers; refusing to overwrite custom file without /init --force"
                            .to_string(),
                    ),
                    preview: None,
                });
            };
            std::fs::write(&rayu_path, updated)?;
            Ok(InitOutcome {
                action: "refreshed".to_string(),
                path: Some("RAYU.md".to_string()),
                deep: opts.deep,
                existing_rayu_files: existing_rayu,
                existing_peer_files: existing_peers,
                has_managed_markers: Some(true),
                up_to_date: Some(true),
                reason: None,
                preview: None,
            })
        }
        InitMode::ForceOverwrite => {
            let content = render_full_rayu_md(project_root, opts.deep);
            std::fs::write(&rayu_path, content)?;
            record_project_initialized(project_root);
            Ok(InitOutcome {
                action: "overwritten".to_string(),
                path: Some("RAYU.md".to_string()),
                deep: opts.deep,
                existing_rayu_files: vec!["RAYU.md".to_string()],
                existing_peer_files: existing_peers,
                has_managed_markers: Some(true),
                up_to_date: Some(true),
                reason: None,
                preview: None,
            })
        }
    }
}

/// Automatically create a complementary `RAYU.md` on the first eligible
/// authorized source edit in a project.
///
/// - Skips ONLY when an existing Rayu instruction file (`RAYU.md`,
///   `.rayu/RAYU.md`, or `RAYU.local.md`) already exists.
/// - Creates a concise, non-duplicating `RAYU.md` even when `AGENTS.md` or
///   `CLAUDE.md` exists.
/// - Uses atomic `create_new(true)` and rejects non-project roots or
///   out-of-workspace/internal edits.
pub fn maybe_auto_init_rayu_md_on_edit(project_root: &Path, edited_path: &Path) -> Option<PathBuf> {
    if !auto_init_rayu_md_enabled() {
        return None;
    }
    if !is_eligible_auto_init_root(project_root) {
        return None;
    }
    if !is_eligible_source_edit(project_root, edited_path) {
        return None;
    }
    if !existing_rayu_instruction_files(project_root).is_empty() {
        return None;
    }
    if is_auto_init_suppressed_by_deletion(project_root) {
        return None;
    }

    let rayu_path = project_root.join("RAYU.md");
    let content = render_full_rayu_md(project_root, false);
    let Ok(mut file) = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&rayu_path)
    else {
        return None;
    };
    if let Err(err) = file.write_all(content.as_bytes()) {
        crate::logging::warn(&format!(
            "Auto-init failed writing {}: {err}",
            rayu_path.display()
        ));
        if let Err(rm_err) = std::fs::remove_file(&rayu_path) {
            crate::logging::debug(&format!(
                "Auto-init cleanup remove failed for {}: {rm_err}",
                rayu_path.display()
            ));
        }
        return None;
    }
    record_project_initialized(project_root);
    crate::logging::info(&format!(
        "Auto-initialized complementary RAYU.md on first authorized edit at {}",
        rayu_path.display()
    ));
    Some(rayu_path)
}

#[cfg(test)]
#[path = "project_init_tests.rs"]
mod tests;
