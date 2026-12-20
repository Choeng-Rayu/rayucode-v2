use anyhow::Result;
use chrono::Utc;
use serde::Deserialize;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
#[cfg(not(test))]
use std::sync::OnceLock;
use tokio::sync::RwLock;

pub mod auto_activate;
pub mod install;
mod invocation;
pub use invocation::SkillInvocation;

/// A skill definition from SKILL.md
#[derive(Debug, Clone)]
pub struct Skill {
    pub name: String,
    pub description: String,
    pub allowed_tools: Option<Vec<String>>,
    pub content: String,
    pub path: PathBuf,
    /// True when loaded from workspace-local skill dirs (`.rayu/skills`,
    /// `.rayu/commands`, `.agents/skills`, `.claude/skills`).
    pub is_project_local: bool,
    /// Optional auto-activation metadata from frontmatter. Absent fields keep
    /// today's behavior (skill is eligible, no extra trigger words).
    pub activation: SkillActivation,
    /// Normalized search text, built on first use. Normalizing every skill
    /// body eagerly dominated `load_global` (the TUI loads it before its first
    /// frame), yet only memory-entry conversion ever reads it.
    search_text: std::sync::OnceLock<String>,
}

#[derive(Debug, Deserialize)]
struct SkillFrontmatter {
    name: String,
    description: String,
    #[serde(rename = "allowed-tools")]
    allowed_tools: Option<AllowedTools>,
    /// Claude Code compatible: the skill is user-invoked only (`/name`).
    #[serde(rename = "disable-model-invocation", default)]
    disable_model_invocation: bool,
    /// RayuCode extension: explicit opt in/out of engine auto-activation.
    #[serde(rename = "auto-activate", default)]
    auto_activate: Option<bool>,
    /// RayuCode extension: extra trigger words/phrases for auto-activation.
    #[serde(default)]
    triggers: Option<AllowedTools>,
}

/// Frontmatter-driven auto-activation metadata for a skill.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SkillActivation {
    /// `disable-model-invocation: true`: only an explicit `/name` activates it.
    pub disable_model_invocation: bool,
    /// `auto-activate`: `Some(false)` opts out, `Some(true)` opts in, `None`
    /// follows the engine default.
    pub auto_activate: Option<bool>,
    /// Extra trigger words or phrases (lowercased, trimmed).
    pub triggers: Vec<String>,
}

impl SkillActivation {
    /// Whether the engine may activate this skill without an explicit `/name`.
    pub fn allows_auto_activation(&self) -> bool {
        !self.disable_model_invocation && self.auto_activate != Some(false)
    }
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum AllowedTools {
    CommaDelimited(String),
    Sequence(Vec<String>),
}

/// Registry of available skills
#[derive(Debug, Default, Clone)]
pub struct SkillRegistry {
    skills: HashMap<String, Skill>,
}

/// Maximum directory depth scanned under a Claude Code plugin root when
/// looking for `skills/<name>/SKILL.md` entries. Plugin layouts vary across
/// Claude Code versions (`cache/<marketplace>/<plugin>/<version>/skills/...`,
/// `repos/<owner>/<repo>/skills/...`, nested `.claude/skills/...`), so we scan
/// defensively but with a bound to avoid walking arbitrarily deep trees.
const PLUGIN_SCAN_MAX_DEPTH: usize = 5;

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct CommandFrontmatter {
    name: Option<String>,
    description: Option<String>,
    #[serde(rename = "allowed-tools")]
    allowed_tools: Option<AllowedTools>,
}

const COMMAND_SCAN_MAX_DEPTH: usize = 8;
const COMMAND_FALLBACK_DESC_MAX_CHARS: usize = 160;

/// Outcome of importing one external skills directory.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct SkillCopyStats {
    copied: usize,
    skipped: usize,
    failed: usize,
}

impl SkillRegistry {
    /// Process-wide shared mutable registry used by both `skill_manage` and
    /// direct slash invocation paths. Keeping a single registry prevents slash
    /// commands from seeing a stale startup-only skill snapshot after reloads.
    ///
    /// Holds GLOBAL skills only (plugins, `~/.rayu/skills/`,
    /// `~/.agents/skills/`). Project-local skills are a per-session overlay
    /// composed at read time from the session's workspace root (issue #457);
    /// they must never enter this shared registry, and the daemon's startup
    /// cwd must never influence its contents.
    pub fn shared_registry() -> Arc<RwLock<Self>> {
        #[cfg(test)]
        {
            Arc::new(RwLock::new(Self::load_global().unwrap_or_default()))
        }

        #[cfg(not(test))]
        {
            static SHARED: OnceLock<Arc<RwLock<SkillRegistry>>> = OnceLock::new();
            SHARED
                .get_or_init(|| {
                    Arc::new(RwLock::new(
                        SkillRegistry::load_global().unwrap_or_default(),
                    ))
                })
                .clone()
        }
    }

    /// Load a process-wide shared immutable snapshot of global skills for
    /// startup paths that only need read access.
    pub fn shared_snapshot() -> Arc<Self> {
        #[cfg(test)]
        {
            Arc::new(Self::load_global().unwrap_or_default())
        }

        #[cfg(not(test))]
        {
            if let Ok(skills) = Self::shared_registry().try_read() {
                Arc::new(skills.clone())
            } else {
                Arc::new(SkillRegistry::load_global().unwrap_or_default())
            }
        }
    }

    /// Import skills from Claude Code and Codex CLI on first run.
    /// Only runs if ~/.rayu/skills/ doesn't exist yet.
    fn import_from_external() {
        let rayu_skills = match crate::storage::rayu_dir() {
            Ok(dir) => dir.join("skills"),
            Err(_) => return,
        };

        if rayu_skills.exists() {
            return; // Not first run
        }

        let mut sources = Vec::new();
        let mut copied = Vec::new();

        // Import from Claude Code (~/.claude/skills/)
        if let Ok(claude_skills) = crate::storage::user_home_path(".claude/skills")
            && claude_skills.is_dir()
        {
            let count = Self::copy_skills_dir(&claude_skills, &rayu_skills).copied;
            if count > 0 {
                sources.push(format!("{} from Claude Code", count));
                copied.extend(Self::list_skill_names(&rayu_skills));
            }
        }

        // Import from Codex CLI (~/.codex/skills/)
        if let Ok(codex_skills) = crate::storage::user_home_path(".codex/skills")
            && codex_skills.is_dir()
        {
            let count = Self::copy_skills_dir(&codex_skills, &rayu_skills).copied;
            if count > 0 {
                sources.push(format!("{} from Codex CLI", count));
                copied.extend(Self::list_skill_names(&rayu_skills));
            }
        }

        if !sources.is_empty() {
            // Deduplicate names
            copied.sort();
            copied.dedup();
            crate::logging::info(&format!(
                "Skills: Imported {} ({}) from {}",
                copied.len(),
                copied.join(", "),
                sources.join(" + "),
            ));
        }
    }

    /// Copy skill directories from src to dst.
    fn copy_skills_dir(src: &Path, dst: &Path) -> SkillCopyStats {
        let mut stats = SkillCopyStats::default();
        let entries = match std::fs::read_dir(src) {
            Ok(e) => e,
            Err(_) => return stats,
        };

        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let name = match path.file_name().and_then(|n| n.to_str()) {
                Some(n) => n.to_string(),
                None => continue,
            };

            // Skip Codex system skills
            if name.starts_with('.') {
                continue;
            }

            // Only copy if SKILL.md exists
            if !path.join("SKILL.md").exists() {
                continue;
            }

            let dest = dst.join(&name);
            // An earlier source (e.g. ~/.claude/skills) may already have imported
            // this skill, often because ~/.codex/skills links to the same
            // directory. Copying over it fails on read-only files such as
            // `.git/objects/**` (issue #1404), and the first copy wins anyway.
            if dest.exists() {
                stats.skipped += 1;
                continue;
            }
            if let Err(e) = Self::copy_dir_recursive(&path, &dest) {
                crate::logging::error(&format!("Failed to copy skill '{}': {}", name, e));
                stats.failed += 1;
                continue;
            }
            stats.copied += 1;
        }
        stats
    }

    /// Recursively copy a directory
    fn copy_dir_recursive(src: &Path, dst: &Path) -> std::io::Result<()> {
        std::fs::create_dir_all(dst)?;
        for entry in std::fs::read_dir(src)? {
            let entry = entry?;
            let src_path = entry.path();
            let dst_path = dst.join(entry.file_name());

            if src_path.is_dir() {
                Self::copy_dir_recursive(&src_path, &dst_path)?;
            } else if src_path.is_symlink() {
                // Resolve symlink and copy the target
                let target = std::fs::read_link(&src_path)?;
                // Try to create symlink, fall back to copying the file
                if crate::platform::symlink_or_copy(&target, &dst_path).is_err()
                    && let Ok(resolved) = std::fs::canonicalize(&src_path)
                {
                    std::fs::copy(&resolved, &dst_path)?;
                }
            } else {
                std::fs::copy(&src_path, &dst_path)?;
            }
        }
        Ok(())
    }

    /// List skill directory names
    fn list_skill_names(dir: &Path) -> Vec<String> {
        std::fs::read_dir(dir)
            .ok()
            .map(|entries| {
                entries
                    .flatten()
                    .filter(|e| e.path().is_dir())
                    .filter_map(|e| e.file_name().to_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Load skills from all standard locations
    pub fn load() -> Result<Self> {
        Self::load_for_working_dir(None)
    }

    /// Load all global skills WITHOUT filtering out `config.skills.disabled`.
    fn load_global_unfiltered() -> Result<Self> {
        // First-run import from Claude Code / Codex CLI
        Self::import_from_external();

        let mut registry = Self::default();

        // Load skills provided by Claude Code and legacy rayu-cli plugin
        // stores first, so commands, agents, and explicit rayu skills win below.
        if let Some(plugins_root) = Self::claude_plugins_root() {
            registry.load_plugin_skills_from_root(&plugins_root);
        }
        if let Some(plugins_root) = Self::rayu_plugins_root() {
            registry.load_plugin_skills_from_root(&plugins_root);
        }

        // Legacy single-file Markdown commands (~/.rayu/commands/*.md) stay
        // read-only and sit below explicit ~/.agents/skills and ~/.rayu/skills.
        if let Ok(rayu_dir) = crate::storage::rayu_dir() {
            let rayu_commands = rayu_dir.join("commands");
            if rayu_commands.is_dir() {
                registry.load_commands_from_dir(&rayu_commands);
            }
        }

        // Later inserts win: plugins < legacy commands < shared agents < explicit rayu skills.
        if let Ok(agents_skills) = crate::storage::user_home_path(".agents/skills")
            && agents_skills.exists()
        {
            registry.load_from_dir(&agents_skills)?;
        }

        // Load from ~/.rayu/skills/ (rayu's own global skills)
        if let Ok(rayu_dir) = crate::storage::rayu_dir() {
            let rayu_skills = rayu_dir.join("skills");
            if rayu_skills.exists() {
                registry.load_from_dir(&rayu_skills)?;
            }
        }

        Ok(registry)
    }

    fn apply_disabled_filter(&mut self) {
        // Cached config: this runs on every History reply, and reparsing
        // config.toml there was both wasted work and the deepest stack frame
        // on that path. `Config::save` invalidates the cache, so toggling a
        // skill still applies immediately.
        let disabled = &crate::config::config().skills;
        if disabled.disabled.is_empty() {
            return;
        }
        self.skills.retain(|name, skill| {
            !disabled.is_disabled(name) && !disabled.is_disabled(&skill.name)
        });
    }

    /// Load only the shared global skill sources: Claude Code plugin installs,
    /// `~/.rayu/skills/`, and `~/.agents/skills/`.
    ///
    /// Skills listed in `[skills] disabled` in `~/.rayu/config.toml` are filtered
    /// out so disabled skills are excluded from prompts and tool routing.
    pub fn load_global() -> Result<Self> {
        let mut registry = Self::load_global_unfiltered()?;
        registry.apply_disabled_filter();
        Ok(registry)
    }

    /// Load only the project-local skill overlay for a workspace root:
    /// `./.rayu/skills/`, `./.agents/skills/`, and `./.claude/skills/`.
    ///
    /// Cached by workspace root and directory/file mtime stamps (+ disabled
    /// config list) so repeated calls within a turn avoid redundant disk reads
    /// while edits, additions, or removals apply immediately without daemon
    /// restarts. `working_dir = None` resolves against the process cwd.
    pub fn load_project_overlay(working_dir: Option<&Path>) -> Result<Self> {
        let root_key = working_dir
            .map(Path::to_path_buf)
            .or_else(|| match std::env::current_dir() {
                Ok(dir) => Some(dir),
                Err(err) => {
                    crate::logging::debug(&format!(
                        "skill project overlay cwd lookup failed: {err}"
                    ));
                    None
                }
            })
            .map(|p| std::fs::canonicalize(&p).unwrap_or(p))
            .unwrap_or_else(|| PathBuf::from("."));
        let stamp = Self::compute_project_overlay_stamp(working_dir);
        if let Some(cached) = cached_project_overlay(&root_key, &stamp) {
            return Ok(cached);
        }

        let mut overlay = Self::default();
        overlay.load_project_local_dirs(working_dir)?;
        for skill in overlay.skills.values_mut() {
            skill.is_project_local = true;
        }
        overlay.apply_disabled_filter();
        store_project_overlay(root_key, stamp, overlay.clone());
        Ok(overlay)
    }

    fn compute_project_overlay_stamp(working_dir: Option<&Path>) -> ProjectOverlayStamp {
        let disabled = crate::config::config().skills.disabled.clone();
        let dirs = [
            Self::project_local_path(working_dir, ".claude", "skills"),
            Self::project_local_path(working_dir, ".agents", "skills"),
            Self::project_local_path(working_dir, ".rayu", "commands"),
            Self::project_local_path(working_dir, ".rayu", "skills"),
        ];
        let mut entries = Vec::new();
        for dir in dirs {
            let dir_mtime = match std::fs::metadata(&dir).and_then(|m| m.modified()) {
                Ok(ts) => Some(ts),
                Err(err) => {
                    if err.kind() != std::io::ErrorKind::NotFound {
                        crate::logging::debug(&format!(
                            "skill dir metadata failed for {}: {err}",
                            dir.display()
                        ));
                    }
                    None
                }
            };
            let mut children = Vec::new();
            if let Ok(read_dir) = std::fs::read_dir(&dir) {
                for entry in read_dir.flatten() {
                    let path = entry.path();
                    let name = entry.file_name().to_string_lossy().into_owned();
                    let meta_res = if path.is_dir() {
                        std::fs::metadata(path.join("SKILL.md"))
                            .or_else(|_| std::fs::metadata(&path))
                    } else {
                        std::fs::metadata(&path)
                    };
                    let stamp = match meta_res {
                        Ok(m) => {
                            let modified = match m.modified() {
                                Ok(ts) => Some(ts),
                                Err(err) => {
                                    crate::logging::debug(&format!(
                                        "skill entry mtime failed for {}: {err}",
                                        path.display()
                                    ));
                                    None
                                }
                            };
                            Some((modified, m.len()))
                        }
                        Err(err) => {
                            crate::logging::debug(&format!(
                                "skill entry metadata failed for {}: {err}",
                                path.display()
                            ));
                            None
                        }
                    };
                    children.push((name, stamp));
                }
                children.sort_by(|a, b| a.0.cmp(&b.0));
            }
            entries.push((dir_mtime, children));
        }
        ProjectOverlayStamp { entries, disabled }
    }

    /// Load ALL global + optional project-local skills including those disabled
    /// in `config.skills.disabled`, returning `(registry, disabled_names)` for
    /// management UIs and CLI listings.
    pub fn load_all_for_working_dir(working_dir: Option<&Path>) -> Result<(Self, Vec<String>)> {
        let mut registry = Self::load_global_unfiltered()?;
        if working_dir.is_some() {
            registry.load_project_local_dirs(working_dir)?;
        }
        let disabled = crate::config::Config::load().skills.disabled;
        Ok((registry, disabled))
    }

    /// Merge a project-local overlay into this registry. Overlay skills win
    /// over same-named global skills, mirroring the historical load order
    /// (project dirs loaded last).
    pub fn merge_overlay(&mut self, overlay: Self) {
        for skill in overlay.skills.into_values() {
            self.insert_loaded_skill(skill);
        }
    }

    /// Effective skills for a session: shared global skills plus the
    /// project-local overlay for the session's workspace root.
    pub fn effective_for_working_dir(base: &Self, working_dir: Option<&Path>) -> Self {
        let mut effective = base.clone();
        if let Ok(overlay) = Self::load_project_overlay(working_dir) {
            effective.merge_overlay(overlay);
        }
        effective
    }

    /// Load skills from all standard locations, with project-local locations
    /// resolved against an optional active session working directory.
    pub fn load_for_working_dir(working_dir: Option<&Path>) -> Result<Self> {
        let mut registry = Self::load_global()?;
        registry.load_project_local_dirs(working_dir)?;
        Ok(registry)
    }

    fn project_local_path(working_dir: Option<&Path>, name: &str, subdir: &str) -> PathBuf {
        let path = Path::new(name).join(subdir);
        working_dir.map(|dir| dir.join(&path)).unwrap_or(path)
    }

    fn load_project_local_dirs(&mut self, working_dir: Option<&Path>) -> Result<()> {
        // Later inserts win within the project: .rayu/skills > .rayu/commands > .agents > .claude.
        // Every project source still overrides global skills.
        for scope in [".claude", ".agents"] {
            let dir = Self::project_local_path(working_dir, scope, "skills");
            if dir.exists() {
                self.load_from_dir(&dir)?;
            }
        }

        let rayu_commands = Self::project_local_path(working_dir, ".rayu", "commands");
        if rayu_commands.is_dir() {
            self.load_commands_from_dir(&rayu_commands);
        }

        let rayu_skills = Self::project_local_path(working_dir, ".rayu", "skills");
        if rayu_skills.exists() {
            self.load_from_dir(&rayu_skills)?;
        }

        Ok(())
    }

    /// Root of the Claude Code plugin store (`~/.claude/plugins`), if present.
    fn claude_plugins_root() -> Option<PathBuf> {
        crate::storage::user_home_path(".claude/plugins")
            .ok()
            .filter(|p| p.is_dir())
    }

    /// Root of legacy `rayu-cli` plugin store (`~/.rayu/plugins`), if present.
    fn rayu_plugins_root() -> Option<PathBuf> {
        match crate::storage::rayu_dir() {
            Ok(dir) => {
                let plugins = dir.join("plugins");
                plugins.is_dir().then_some(plugins)
            }
            Err(_) => None,
        }
    }

    /// Directories that may hold skill or plugin packs shipping a
    /// `hooks/hooks.json` (used for read-only hook detection): the global
    /// and project skill dirs, each installed skill's pack root (so plugin
    /// installs like `<plugin>/<version>/skills/<name>` are covered), and
    /// the plugin stores.
    pub fn hook_detection_roots(&self, working_dir: Option<&Path>) -> Vec<PathBuf> {
        let mut roots: Vec<PathBuf> = Vec::new();
        let mut push = |path: PathBuf| {
            if path.is_dir() && !roots.contains(&path) {
                roots.push(path);
            }
        };
        if let Ok(dir) = crate::storage::rayu_dir() {
            push(dir.join("skills"));
        }
        if let Ok(dir) = crate::storage::user_home_path(".agents/skills") {
            push(dir);
        }
        for scope in [".rayu", ".agents", ".claude"] {
            push(Self::project_local_path(working_dir, scope, "skills"));
        }
        for skill in self.skills.values() {
            // `<pack>/skills/<name>/SKILL.md`: the pack root holds `hooks/`.
            if let Some(skills_dir) = skill.path.parent().and_then(Path::parent) {
                push(skills_dir.to_path_buf());
                if let Some(pack) = skills_dir.parent() {
                    push(pack.to_path_buf());
                }
            }
        }
        for plugins in [Self::claude_plugins_root(), Self::rayu_plugins_root()]
            .into_iter()
            .flatten()
        {
            push(plugins);
        }
        roots
    }

    /// Load skills provided by Claude Code plugins under `plugins_root`.
    /// Returns the number of skills loaded. Errors are skipped so a broken
    /// plugin never prevents rayu's own skills from loading.
    fn load_plugin_skills_from_root(&mut self, plugins_root: &Path) -> usize {
        let mut count = 0;
        for dir in Self::plugin_skill_dirs_under(plugins_root) {
            count += self.load_from_dir_count(&dir).unwrap_or(0);
        }
        count
    }

    /// Discover `skills/` directories provided by Claude Code plugins under
    /// the given plugins root (normally `~/.claude/plugins`).
    ///
    /// Sources, in order of trust:
    /// - `installed_plugins.json` install paths (current Claude Code layout,
    ///   pointing into `cache/<marketplace>/<plugin>/<version>/`).
    /// - `repos/` checkouts (legacy plugin layout).
    /// - `cache/` as a fallback only when the manifest is missing/unparsable,
    ///   since the cache holds installed plugins.
    ///
    /// `marketplaces/` is intentionally not scanned: it mirrors the full
    /// marketplace catalog, including plugins the user never installed.
    fn plugin_skill_dirs_under(plugins_root: &Path) -> Vec<PathBuf> {
        if !plugins_root.is_dir() {
            return Vec::new();
        }

        let mut roots: Vec<PathBuf> =
            Self::installed_plugin_paths(&plugins_root.join("installed_plugins.json"));
        if roots.is_empty() {
            let cache = plugins_root.join("cache");
            if cache.is_dir() {
                roots.push(cache);
            }
        }
        let repos = plugins_root.join("repos");
        if repos.is_dir() {
            roots.push(repos);
        }

        let mut dirs = std::collections::BTreeSet::new();
        for root in roots {
            Self::collect_plugin_skills_dirs(&root, PLUGIN_SCAN_MAX_DEPTH, &mut dirs);
        }
        dirs.into_iter().collect()
    }

    /// Parse install paths from a Claude Code `installed_plugins.json`
    /// manifest. Tolerates both a list of installs per plugin (version 2) and
    /// a single install object, and skips paths that no longer exist.
    fn installed_plugin_paths(manifest: &Path) -> Vec<PathBuf> {
        let Ok(raw) = std::fs::read_to_string(manifest) else {
            return Vec::new();
        };
        let Ok(value) = serde_json::from_str::<serde_json::Value>(&raw) else {
            return Vec::new();
        };
        let Some(plugins) = value.get("plugins").and_then(|p| p.as_object()) else {
            return Vec::new();
        };

        let mut paths = Vec::new();
        for installs in plugins.values() {
            let installs: Vec<&serde_json::Value> = match installs {
                serde_json::Value::Array(list) => list.iter().collect(),
                other => vec![other],
            };
            for install in installs {
                if let Some(path) = install.get("installPath").and_then(|p| p.as_str()) {
                    let path = PathBuf::from(path);
                    if path.is_dir() {
                        paths.push(path);
                    }
                }
            }
        }
        paths
    }

    /// Recursively collect directories named `skills` that contain at least
    /// one `<name>/SKILL.md`, up to `depth` levels below `root`.
    fn collect_plugin_skills_dirs(
        root: &Path,
        depth: usize,
        out: &mut std::collections::BTreeSet<PathBuf>,
    ) {
        if depth == 0 {
            return;
        }
        let Ok(entries) = std::fs::read_dir(root) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_dir() || path.is_symlink() {
                continue;
            }
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name == ".git" || name == "node_modules" {
                continue;
            }
            if name == "skills" && Self::dir_contains_skill(&path) {
                out.insert(path);
                continue;
            }
            Self::collect_plugin_skills_dirs(&path, depth - 1, out);
        }
    }

    /// True if `dir` has at least one immediate subdirectory with a SKILL.md.
    fn dir_contains_skill(dir: &Path) -> bool {
        std::fs::read_dir(dir).ok().is_some_and(|entries| {
            entries
                .flatten()
                .any(|e| e.path().join("SKILL.md").is_file())
        })
    }

    /// Load skills from a directory
    fn load_from_dir(&mut self, dir: &Path) -> Result<()> {
        if !dir.is_dir() {
            return Ok(());
        }

        for entry in std::fs::read_dir(dir)? {
            let entry = entry?;
            let path = entry.path();

            if path.is_dir() {
                let skill_file = path.join("SKILL.md");
                if skill_file.exists()
                    && let Ok(skill) = Self::parse_skill(&skill_file)
                {
                    self.insert_loaded_skill(skill);
                }
            }
        }

        Ok(())
    }

    /// Parse a SKILL.md file
    fn parse_skill(path: &Path) -> Result<Skill> {
        Self::parse_skill_inner(path).map_err(|error| {
            crate::logging::warn(&format!(
                "Failed to parse skill file '{}': {}",
                path.display(),
                error
            ));
            error
        })
    }

    fn parse_skill_inner(path: &Path) -> Result<Skill> {
        let content = std::fs::read_to_string(path)?;

        // Parse YAML frontmatter
        let (frontmatter, body) = Self::parse_frontmatter(&content)?;

        let SkillFrontmatter {
            name,
            description,
            allowed_tools,
            disable_model_invocation,
            auto_activate,
            triggers,
        } = frontmatter;

        let allowed_tools = Self::convert_allowed_tools(allowed_tools);
        let triggers = Self::convert_allowed_tools(triggers)
            .unwrap_or_default()
            .into_iter()
            .map(|trigger| trigger.trim().to_lowercase())
            .filter(|trigger| !trigger.is_empty())
            .collect();
        Ok(Skill {
            name,
            description,
            allowed_tools,
            content: body,
            path: path.to_path_buf(),
            is_project_local: false,
            activation: SkillActivation {
                disable_model_invocation,
                auto_activate,
                triggers,
            },
            search_text: std::sync::OnceLock::new(),
        })
    }

    fn convert_allowed_tools(allowed_tools: Option<AllowedTools>) -> Option<Vec<String>> {
        allowed_tools.map(|tools| match tools {
            AllowedTools::CommaDelimited(tools) => {
                tools.split(',').map(|t| t.trim().to_string()).collect()
            }
            AllowedTools::Sequence(tools) => tools,
        })
    }

    fn extract_command_description(body: &str, default_name: &str) -> String {
        for line in body.lines() {
            let trimmed = line.trim().trim_start_matches('#').trim();
            if !trimmed.is_empty() {
                return rayucode_core::util::truncate_str(trimmed, COMMAND_FALLBACK_DESC_MAX_CHARS)
                    .to_string();
            }
        }
        format!("Legacy command: {default_name}")
    }

    fn split_optional_frontmatter(content: &str) -> Result<Option<(&str, &str)>> {
        let trimmed = content.trim_start_matches('\u{feff}').trim_start();
        let Some(after_open) = trimmed.strip_prefix("---") else {
            return Ok(None);
        };
        let Some(rest) = after_open
            .strip_prefix("\r\n")
            .or_else(|| after_open.strip_prefix('\n'))
        else {
            return Ok(None);
        };
        let mut offset = 0usize;
        for line in rest.split_inclusive('\n') {
            if line.trim_end_matches(&['\r', '\n'][..]).trim() == "---" {
                return Ok(Some((&rest[..offset], rest[offset + line.len()..].trim())));
            }
            offset += line.len();
        }
        anyhow::bail!("Unclosed frontmatter")
    }

    fn parse_legacy_command(path: &Path, default_name: &str) -> Result<Skill> {
        let content = std::fs::read_to_string(path)?;
        let (fm, body) = match Self::split_optional_frontmatter(&content)? {
            Some((yaml, body)) => {
                let parsed: CommandFrontmatter = serde_yaml::from_str(yaml).map_err(|err| {
                    crate::logging::warn(&format!(
                        "Failed to parse legacy command '{}': {err}",
                        path.display()
                    ));
                    err
                })?;
                (parsed, body.to_string())
            }
            None => (CommandFrontmatter::default(), content.trim().to_string()),
        };
        fn non_empty(v: Option<&str>) -> Option<&str> {
            v.map(str::trim).filter(|s| !s.is_empty())
        }
        let name = non_empty(fm.name.as_deref())
            .unwrap_or(default_name)
            .to_string();
        let description = non_empty(fm.description.as_deref())
            .map(str::to_string)
            .unwrap_or_else(|| Self::extract_command_description(&body, &name));
        Ok(Skill {
            name,
            description,
            allowed_tools: Self::convert_allowed_tools(fm.allowed_tools),
            content: body,
            path: path.to_path_buf(),
            is_project_local: false,
            // Legacy commands are user-invoked slash commands by nature.
            activation: SkillActivation {
                disable_model_invocation: true,
                ..SkillActivation::default()
            },
            search_text: std::sync::OnceLock::new(),
        })
    }

    fn command_default_name(base_dir: &Path, file_path: &Path) -> Option<String> {
        let rel = match file_path.strip_prefix(base_dir) {
            Ok(rel) => rel,
            Err(_) => return None,
        };
        let parts: Vec<String> = rel
            .with_extension("")
            .components()
            .filter_map(|comp| match comp {
                std::path::Component::Normal(p) => {
                    let s = p.to_string_lossy();
                    (!s.is_empty()).then(|| s.into_owned())
                }
                _ => None,
            })
            .collect();
        (!parts.is_empty()).then(|| parts.join(":"))
    }

    fn collect_command_files(
        base_dir: &Path,
        dir: &Path,
        depth: usize,
        out: &mut Vec<(String, PathBuf)>,
    ) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        if depth == 0 {
            return;
        }
        let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
        paths.sort();
        for path in paths {
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if name.starts_with('.') || name == "node_modules" {
                continue;
            }
            if path.is_dir() {
                Self::collect_command_files(base_dir, &path, depth - 1, out);
            } else if path
                .extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("md"))
                && let Some(default_name) = Self::command_default_name(base_dir, &path)
            {
                out.push((default_name, path));
            }
        }
    }

    /// Read-only loader for legacy `~/.rayu/commands/*.md` and `<project>/.rayu/commands/*.md`.
    fn load_commands_from_dir(&mut self, dir: &Path) -> usize {
        let mut files = Vec::new();
        Self::collect_command_files(dir, dir, COMMAND_SCAN_MAX_DEPTH, &mut files);
        let mut count = 0;
        for (default_name, path) in files {
            if let Ok(skill) = Self::parse_legacy_command(&path, &default_name) {
                self.insert_loaded_skill(skill);
                count += 1;
            }
        }
        count
    }

    /// Parse YAML frontmatter from markdown
    fn parse_frontmatter(content: &str) -> Result<(SkillFrontmatter, String)> {
        let content = content.trim();

        if !content.starts_with("---") {
            anyhow::bail!("Missing YAML frontmatter");
        }

        let rest = &content[3..];
        let end = rest
            .find("---")
            .ok_or_else(|| anyhow::anyhow!("Unclosed frontmatter"))?;

        let yaml = &rest[..end];
        let body = rest[end + 3..].trim().to_string();

        let frontmatter: SkillFrontmatter = serde_yaml::from_str(yaml)?;

        Ok((frontmatter, body))
    }

    /// Get a skill by name
    pub fn get(&self, name: &str) -> Option<&Skill> {
        self.skills.get(name)
    }

    /// List all available skills.
    ///
    /// Sorted by skill name so the ordering is deterministic. The backing store
    /// is a `HashMap`, whose iteration order is randomized per instance; without
    /// this sort, two snapshots of the same skill set (e.g. the lock-contended
    /// `self.skills.clone()` fallback in `current_skills_snapshot`) could emit
    /// the "Available Skills" prompt section in different orders. That produces a
    /// system prompt with identical length but different bytes, silently busting
    /// the Anthropic strict-prefix KV cache mid-conversation.
    pub fn list(&self) -> Vec<&Skill> {
        let mut skills: Vec<&Skill> = self.skills.values().collect();
        skills.sort_by(|a, b| a.name.cmp(&b.name));
        skills
    }

    /// Reload a specific skill by name
    pub fn reload(&mut self, name: &str) -> Result<bool> {
        // Find the skill's path first
        let path = self.skills.get(name).map(|s| s.path.clone());

        if let Some(path) = path {
            if path.exists() {
                let skill = if path.file_name().and_then(|n| n.to_str()) == Some("SKILL.md") {
                    Self::parse_skill(&path)?
                } else {
                    Self::parse_legacy_command(&path, name)?
                };
                self.skills.insert(skill.name.clone(), skill);
                Ok(true)
            } else {
                // Skill file was deleted
                self.skills.remove(name);
                Ok(false)
            }
        } else {
            Ok(false)
        }
    }

    /// Reload all skills from all locations
    pub fn reload_all(&mut self) -> Result<usize> {
        self.reload_global()
    }

    /// Reload the shared global skill sources (plugins, `~/.rayu/skills/`,
    /// `~/.agents/skills/`) into this registry.
    ///
    /// Project-local skills are intentionally NOT loaded here: they are a
    /// per-session overlay composed at read time via
    /// [`Self::effective_for_working_dir`], so one session's `reload_all`
    /// can never leak its project skills into the shared registry that other
    /// sessions see (issue #457).
    pub fn reload_global(&mut self) -> Result<usize> {
        // The available-skills list is embedded in the static system prompt,
        // so a reload that changes it legitimately invalidates warm KV cache
        // prefixes. Document it so the miss is attributed instead of alarmed.
        crate::cache_invalidation::record(
            "skill reload",
            "reloaded all skills; the skills list in the system prompt may have changed",
        );
        self.skills.clear();

        let mut count = 0;

        // Load skills provided by Claude Code and legacy rayu-cli plugin
        // stores first, so commands, agents, and explicit rayu skills win below.
        if let Some(plugins_root) = Self::claude_plugins_root() {
            count += self.load_plugin_skills_from_root(&plugins_root);
        }
        if let Some(plugins_root) = Self::rayu_plugins_root() {
            count += self.load_plugin_skills_from_root(&plugins_root);
        }

        // Legacy single-file Markdown commands (~/.rayu/commands/*.md).
        if let Ok(rayu_dir) = crate::storage::rayu_dir() {
            let rayu_commands = rayu_dir.join("commands");
            if rayu_commands.is_dir() {
                count += self.load_commands_from_dir(&rayu_commands);
            }
        }

        // Keep the same precedence as load_global: plugins < commands < agents < rayu.
        if let Ok(agents_skills) = crate::storage::user_home_path(".agents/skills")
            && agents_skills.exists()
        {
            count += self.load_from_dir_count(&agents_skills)?;
        }

        // Load from ~/.rayu/skills/ (rayu's own global skills)
        if let Ok(rayu_dir) = crate::storage::rayu_dir() {
            let rayu_skills = rayu_dir.join("skills");
            if rayu_skills.exists() {
                count += self.load_from_dir_count(&rayu_skills)?;
            }
        }

        Ok(count)
    }

    /// Load skills from a directory and return count
    fn load_from_dir_count(&mut self, dir: &Path) -> Result<usize> {
        if !dir.is_dir() {
            return Ok(0);
        }

        let mut count = 0;
        for entry in std::fs::read_dir(dir)? {
            let entry = entry?;
            let path = entry.path();

            if path.is_dir() {
                let skill_file = path.join("SKILL.md");
                if skill_file.exists()
                    && let Ok(skill) = Self::parse_skill(&skill_file)
                {
                    self.insert_loaded_skill(skill);
                    count += 1;
                }
            }
        }

        Ok(count)
    }

    fn insert_loaded_skill(&mut self, skill: Skill) {
        if let Some(shadowed) = self.skills.get(&skill.name)
            && shadowed.path != skill.path
        {
            crate::logging::warn(&format!(
                "Skill '{}' from '{}' shadows '{}'",
                skill.name,
                skill.path.display(),
                shadowed.path.display()
            ));
        }
        self.skills.insert(skill.name.clone(), skill);
    }

    /// Parse `/skill-name` and `/skill-name prompt...` invocations.
    ///
    /// The trailing prompt is kept verbatim apart from surrounding whitespace.
    /// Quotes are intentionally not interpreted as shell syntax, so incomplete
    /// or literal quotes can never put the input path into a continuation state.
    /// Skill command tokens are limited to identifier-like names. In particular,
    /// path separators and filename punctuation are rejected so a terminal file
    /// drop such as `/tmp/screenshot.png` remains ordinary user input.
    pub fn parse_invocation(input: &str) -> Option<SkillInvocation<'_>> {
        let trimmed = input.trim();
        let invocation = trimmed.strip_prefix('/')?;
        let name_end = invocation
            .find(char::is_whitespace)
            .unwrap_or(invocation.len());
        let name = &invocation[..name_end];
        if name.is_empty()
            || name.starts_with(':')
            || name.ends_with(':')
            || !name
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | ':'))
        {
            return None;
        }

        let prompt = invocation[name_end..].trim();
        let prompt = match prompt.as_bytes() {
            [b'"', .., b'"'] | [b'\'', .., b'\''] if prompt.len() >= 2 => {
                &prompt[1..prompt.len() - 1]
            }
            _ => prompt,
        };
        Some(SkillInvocation {
            name,
            prompt: (!prompt.is_empty()).then_some(prompt),
        })
    }

    /// Return true if a skill with the given name is currently loaded.
    pub fn contains(&self, name: &str) -> bool {
        self.skills.contains_key(name)
    }
}

/// A skill recommended/curated by rayu that the user may want to install.
#[derive(Debug, Clone, Copy)]
pub struct EndorsedSkill {
    /// Skill name (matches the `name` field in SKILL.md and the slash command).
    pub name: &'static str,
    /// One-line description of what the skill does.
    pub description: &'static str,
    /// Grouping label used to organize the endorsed list (e.g. "rayu",
    /// "NVIDIA CUDA-X").
    pub category: &'static str,
    /// Where users can get the skill (repo path, URL, or short note).
    pub source: &'static str,
    /// Optional install command/hint shown when the skill is not installed.
    pub install: Option<&'static str>,
}

/// Curated list of skills endorsed by rayu. Used by the `/skills` command to
/// show users which recommended skills they have installed and which they are
/// missing. This is the single source of truth for endorsed skills.
///
/// The NVIDIA CUDA-X entries mirror the official NVIDIA-verified catalog at
/// <https://github.com/NVIDIA/skills>; install them with
/// `npx skills add nvidia/skills --skill <name> --yes`.
pub const ENDORSED_SKILLS: &[EndorsedSkill] = &[
    EndorsedSkill {
        name: "optimization",
        description: "Improve performance, latency, throughput, memory usage, or general efficiency by defining metrics, measuring, attributing bottlenecks, and prioritizing macro-optimizations.",
        category: "rayu",
        source: "bundled in rayu repo (.rayu/skills/optimization)",
        install: None,
    },
    EndorsedSkill {
        name: "todo-planning-skill",
        description: "Create thorough, well-structured todo lists for long tasks, including reflection, static analysis, verification, and next-step updates.",
        category: "rayu",
        source: "bundled with rayu / Claude Code skills",
        install: None,
    },
    EndorsedSkill {
        name: "firefox-browser",
        description: "Control the user's Firefox browser with their logins and cookies intact to browse, fill forms, click, screenshot, and read authenticated pages.",
        category: "rayu",
        source: "bundled with rayu / Claude Code skills",
        install: None,
    },
    // Anthropic official skills (github.com/anthropics/skills, Apache-2.0).
    EndorsedSkill {
        name: "frontend-design",
        description: "Create distinctive, production-grade frontend interfaces with high design quality (web components, pages, apps). Generates creative, polished code that avoids generic AI aesthetics.",
        category: "Anthropic Design",
        source: "anthropics/skills (official Anthropic catalog)",
        install: Some(
            "npx skills add anthropics/skills --skill frontend-design --yes (or Claude Code: /plugin marketplace add anthropics/skills)",
        ),
    },
    // Obsidian Connectors official skills (github.com/obsidianmd/obsidian-skills, MIT; https://obsidian.md/help/connectors).
    EndorsedSkill {
        name: "obsidian-markdown",
        description: "Create and edit Obsidian Flavored Markdown (.md) notes with wikilinks, embeds, callouts, properties, and Obsidian-specific syntax.",
        category: "Obsidian Connectors",
        source: "obsidianmd/obsidian-skills (https://obsidian.md/help/connectors)",
        install: Some(
            "rayu skills install obsidian-markdown (or install all 7: rayu skills install obsidian)",
        ),
    },
    EndorsedSkill {
        name: "obsidian-bases",
        description: "Create and edit Obsidian Bases (.base) with views, filters, formulas, and summaries.",
        category: "Obsidian Connectors",
        source: "obsidianmd/obsidian-skills (https://obsidian.md/help/connectors)",
        install: Some(
            "rayu skills install obsidian-bases (or install all 7: rayu skills install obsidian)",
        ),
    },
    EndorsedSkill {
        name: "json-canvas",
        description: "Create and edit Obsidian Canvas (.canvas) files using the JSON Canvas format with nodes, edges, groups, and connections.",
        category: "Obsidian Connectors",
        source: "obsidianmd/obsidian-skills (https://obsidian.md/help/connectors)",
        install: Some(
            "rayu skills install json-canvas (or install all 7: rayu skills install obsidian)",
        ),
    },
    EndorsedSkill {
        name: "obsidian-cli",
        description: "Interact with local Obsidian vaults via the Obsidian CLI, including searching, reading, managing notes, and plugin/theme development.",
        category: "Obsidian Connectors",
        source: "obsidianmd/obsidian-skills (https://obsidian.md/help/connectors)",
        install: Some(
            "rayu skills install obsidian-cli (or install all 7: rayu skills install obsidian)",
        ),
    },
    EndorsedSkill {
        name: "obsidian-headless",
        description: "Sync and publish Obsidian vaults from the command line using Obsidian Headless (ob) without the desktop app.",
        category: "Obsidian Connectors",
        source: "obsidianmd/obsidian-skills (https://obsidian.md/help/connectors)",
        install: Some(
            "rayu skills install obsidian-headless (or install all 7: rayu skills install obsidian)",
        ),
    },
    EndorsedSkill {
        name: "defuddle",
        description: "Extract clean Markdown from web pages using Defuddle, removing clutter to save tokens.",
        category: "Obsidian Connectors",
        source: "obsidianmd/obsidian-skills (https://obsidian.md/help/connectors)",
        install: Some(
            "rayu skills install defuddle (or install all 7: rayu skills install obsidian)",
        ),
    },
    EndorsedSkill {
        name: "knap",
        description: "Render Markdown templates from JSON or CSV data using Knap, including batch file generation.",
        category: "Obsidian Connectors",
        source: "obsidianmd/obsidian-skills (https://obsidian.md/help/connectors)",
        install: Some("rayu skills install knap (or install all 7: rayu skills install obsidian)"),
    },
    // NVIDIA CUDA-X / GPU accelerated-computing skills from the official
    // NVIDIA-verified catalog (github.com/NVIDIA/skills).
    EndorsedSkill {
        name: "cuopt-developer",
        description: "Modify, build, test, debug, and contribute to NVIDIA cuOpt (C++/CUDA, Python, server, CI) — solver internals, PRs, DCO, and code conventions.",
        category: "NVIDIA CUDA-X",
        source: "NVIDIA/skills (official NVIDIA-verified catalog)",
        install: Some("npx skills add nvidia/skills --skill cuopt-developer --yes"),
    },
    EndorsedSkill {
        name: "cuopt-install",
        description: "Install NVIDIA cuOpt for Python, C, or server via pip, conda, or Docker, and verify the install.",
        category: "NVIDIA CUDA-X",
        source: "NVIDIA/skills (official NVIDIA-verified catalog)",
        install: Some("npx skills add nvidia/skills --skill cuopt-install --yes"),
    },
    EndorsedSkill {
        name: "cuopt-numerical-optimization-api-c",
        description: "Solve LP, MILP, and QP (beta) with the cuOpt C API for embedding optimization in C/C++.",
        category: "NVIDIA CUDA-X",
        source: "NVIDIA/skills (official NVIDIA-verified catalog)",
        install: Some(
            "npx skills add nvidia/skills --skill cuopt-numerical-optimization-api-c --yes",
        ),
    },
    EndorsedSkill {
        name: "cuopt-numerical-optimization-api-cli",
        description: "Solve LP, MILP, and QP (beta) with cuOpt from MPS files via the cuopt_cli command line.",
        category: "NVIDIA CUDA-X",
        source: "NVIDIA/skills (official NVIDIA-verified catalog)",
        install: Some(
            "npx skills add nvidia/skills --skill cuopt-numerical-optimization-api-cli --yes",
        ),
    },
    EndorsedSkill {
        name: "cuopt-numerical-optimization-api-python",
        description: "Solve LP, MILP, and QP (beta) with the cuOpt Python API — linear/quadratic objectives, integer variables, scheduling, portfolio, and least squares.",
        category: "NVIDIA CUDA-X",
        source: "NVIDIA/skills (official NVIDIA-verified catalog)",
        install: Some(
            "npx skills add nvidia/skills --skill cuopt-numerical-optimization-api-python --yes",
        ),
    },
    EndorsedSkill {
        name: "cuopt-numerical-optimization-formulation",
        description: "LP, MILP, and QP concepts and formulation patterns (parameters, constraints, decisions, objective). Concepts only; no API.",
        category: "NVIDIA CUDA-X",
        source: "NVIDIA/skills (official NVIDIA-verified catalog)",
        install: Some(
            "npx skills add nvidia/skills --skill cuopt-numerical-optimization-formulation --yes",
        ),
    },
    EndorsedSkill {
        name: "cuopt-routing-api-python",
        description: "Solve vehicle routing (VRP, TSP, PDP) with the cuOpt Python API.",
        category: "NVIDIA CUDA-X",
        source: "NVIDIA/skills (official NVIDIA-verified catalog)",
        install: Some("npx skills add nvidia/skills --skill cuopt-routing-api-python --yes"),
    },
    EndorsedSkill {
        name: "cuopt-routing-formulation",
        description: "Vehicle routing (VRP, TSP, PDP) problem types and data requirements. Domain concepts; no API or interface.",
        category: "NVIDIA CUDA-X",
        source: "NVIDIA/skills (official NVIDIA-verified catalog)",
        install: Some("npx skills add nvidia/skills --skill cuopt-routing-formulation --yes"),
    },
    EndorsedSkill {
        name: "cuopt-server-api-python",
        description: "Run the cuOpt REST server — start it, call endpoints, and use Python/curl client examples.",
        category: "NVIDIA CUDA-X",
        source: "NVIDIA/skills (official NVIDIA-verified catalog)",
        install: Some("npx skills add nvidia/skills --skill cuopt-server-api-python --yes"),
    },
    EndorsedSkill {
        name: "cuopt-server-common",
        description: "Understand what the cuOpt REST server does and how requests flow. Concepts only; no deploy or client code.",
        category: "NVIDIA CUDA-X",
        source: "NVIDIA/skills (official NVIDIA-verified catalog)",
        install: Some("npx skills add nvidia/skills --skill cuopt-server-common --yes"),
    },
    EndorsedSkill {
        name: "cuopt-user-rules",
        description: "Base rules for end users calling NVIDIA cuOpt (routing/LP/MILP/QP/install/server).",
        category: "NVIDIA CUDA-X",
        source: "NVIDIA/skills (official NVIDIA-verified catalog)",
        install: Some("npx skills add nvidia/skills --skill cuopt-user-rules --yes"),
    },
    EndorsedSkill {
        name: "cupynumeric-install",
        description: "Install and verify NVIDIA cuPyNumeric (NumPy/SciPy on multi-node multi-GPU) for Python — requirements, commands, and verification.",
        category: "NVIDIA CUDA-X",
        source: "NVIDIA/skills (official NVIDIA-verified catalog)",
        install: Some("npx skills add nvidia/skills --skill cupynumeric-install --yes"),
    },
    EndorsedSkill {
        name: "cupynumeric-migration-readiness",
        description: "Assess NumPy code before porting to cuPyNumeric — which patterns scale on GPU, what must be refactored, and a READY/REFACTOR/NOT-RECOMMENDED verdict.",
        category: "NVIDIA CUDA-X",
        source: "NVIDIA/skills (official NVIDIA-verified catalog)",
        install: Some("npx skills add nvidia/skills --skill cupynumeric-migration-readiness --yes"),
    },
    EndorsedSkill {
        name: "cupynumeric-hdf5",
        description: "Read and write large cuPyNumeric arrays to HDF5 with Legate's parallel, distributed HDF5 I/O (legate.io.hdf5), including GPUDirect Storage.",
        category: "NVIDIA CUDA-X",
        source: "NVIDIA/skills (official NVIDIA-verified catalog)",
        install: Some("npx skills add nvidia/skills --skill cupynumeric-hdf5 --yes"),
    },
    EndorsedSkill {
        name: "cupynumeric-parallel-data-load",
        description: "Load sharded on-disk datasets (.npy, Parquet/Arrow, raw binary, sharded HDF5) into a distributed cuPyNumeric ndarray via manual partition + leaf task launch.",
        category: "NVIDIA CUDA-X",
        source: "NVIDIA/skills (official NVIDIA-verified catalog)",
        install: Some("npx skills add nvidia/skills --skill cupynumeric-parallel-data-load --yes"),
    },
    EndorsedSkill {
        name: "accelerated-computing-cudf",
        description: "Official NVIDIA guidance for cuDF GPU DataFrames, pandas acceleration, dask-cuDF, ETL, joins, groupby, CSV/Parquet I/O, and multi-GPU DataFrame workloads.",
        category: "NVIDIA CUDA-X",
        source: "NVIDIA/skills (official NVIDIA-verified catalog)",
        install: Some("npx skills add nvidia/skills --skill accelerated-computing-cudf --yes"),
    },
    EndorsedSkill {
        name: "cudaq-guide",
        description: "NVIDIA CUDA-Q (CUDA Quantum) onboarding guide for installation, test programs, GPU simulation, QPU hardware, and quantum applications.",
        category: "NVIDIA CUDA-X",
        source: "NVIDIA/skills (official NVIDIA-verified catalog)",
        install: Some("npx skills add nvidia/skills --skill cudaq-guide --yes"),
    },
    EndorsedSkill {
        name: "tilegym-adding-cutile-kernel",
        description: "Add a new cuTile GPU kernel operator to NVIDIA TileGym — dispatch registration, cuTile backend implementation, exports, tests, and benchmarks.",
        category: "NVIDIA CUDA-X",
        source: "NVIDIA/skills (official NVIDIA-verified catalog)",
        install: Some("npx skills add nvidia/skills --skill tilegym-adding-cutile-kernel --yes"),
    },
];

/// Return the curated list of skills endorsed by rayu.
pub fn endorsed_skills() -> &'static [EndorsedSkill] {
    ENDORSED_SKILLS
}

impl Skill {
    /// Get the full prompt content for this skill
    pub fn get_prompt(&self) -> String {
        format!(
            "# Skill: {}\n\n{}\n\n{}",
            self.name, self.description, self.content
        )
    }

    /// Load additional files from the skill directory
    pub fn load_file(&self, filename: &str) -> Result<String> {
        let skill_dir = self
            .path
            .parent()
            .ok_or_else(|| anyhow::anyhow!("No parent dir"))?;
        let file_path = skill_dir.join(filename);
        Ok(std::fs::read_to_string(file_path)?)
    }

    pub fn as_memory_entry(&self) -> crate::memory::MemoryEntry {
        let now = Utc::now() - chrono::Duration::days(365);
        let mut entry = crate::memory::MemoryEntry::new(
            crate::memory::MemoryCategory::Custom("Skills".to_string()),
            format!(
                "Use skill `/{} ` when relevant.\n\n{}",
                self.name,
                self.get_prompt()
            ),
        )
        .with_id(format!("skill:{}", self.name))
        .with_tags(vec!["skill".to_string(), self.name.clone()])
        .with_source("skill_registry")
        .with_trust(crate::memory::TrustLevel::Medium)
        .with_timestamps(now, now);
        // Use the precomputed skill search text rather than the tag-derived one.
        entry.search_text = self
            .search_text
            .get_or_init(|| build_skill_search_text(&self.name, &self.description, &self.content))
            .clone();
        entry
    }
}

fn build_skill_search_text(name: &str, description: &str, content: &str) -> String {
    normalize_skill_search_text(&format!("{}\n{}\n{}", name, description, content))
}

fn normalize_skill_search_text(text: &str) -> String {
    // Single pass: lowercase, map non-alphanumerics to separators, and
    // collapse whitespace runs. Equivalent to lowercase -> map -> split -> join.
    let mut out = String::with_capacity(text.len());
    let mut pending_space = false;
    for c in text.chars().flat_map(char::to_lowercase) {
        if c.is_ascii_alphanumeric() {
            if pending_space && !out.is_empty() {
                out.push(' ');
            }
            pending_space = false;
            out.push(c);
        } else {
            pending_space = true;
        }
    }
    out
}

type FileMtimeStamp = Option<(Option<std::time::SystemTime>, u64)>;
type DirChildStamp = (String, FileMtimeStamp);
type DirOverlayStamp = (Option<std::time::SystemTime>, Vec<DirChildStamp>);

#[derive(Debug, Clone, PartialEq, Eq)]
struct ProjectOverlayStamp {
    entries: Vec<DirOverlayStamp>,
    disabled: Vec<String>,
}

struct CachedProjectOverlay {
    stamp: ProjectOverlayStamp,
    registry: SkillRegistry,
}

static PROJECT_SKILL_OVERLAY_CACHE: std::sync::OnceLock<
    std::sync::Mutex<HashMap<PathBuf, CachedProjectOverlay>>,
> = std::sync::OnceLock::new();

fn project_overlay_cache() -> &'static std::sync::Mutex<HashMap<PathBuf, CachedProjectOverlay>> {
    PROJECT_SKILL_OVERLAY_CACHE.get_or_init(|| std::sync::Mutex::new(HashMap::new()))
}

fn cached_project_overlay(
    root: &Path,
    stamp: &ProjectOverlayStamp,
) -> Option<SkillRegistry> {
    let Ok(cache) = project_overlay_cache().lock() else {
        return None;
    };
    let entry = cache.get(root)?;
    if &entry.stamp == stamp {
        Some(entry.registry.clone())
    } else {
        None
    }
}

fn store_project_overlay(root: PathBuf, stamp: ProjectOverlayStamp, registry: SkillRegistry) {
    if let Ok(mut cache) = project_overlay_cache().lock() {
        if cache.len() >= 64 && !cache.contains_key(&root) {
            cache.clear();
        }
        cache.insert(root, CachedProjectOverlay { stamp, registry });
    }
}

#[cfg(test)]
#[path = "skill_tests.rs"]
mod tests;
