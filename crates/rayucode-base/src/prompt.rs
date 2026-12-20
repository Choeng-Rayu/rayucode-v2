//! System prompt management

use std::path::{Path, PathBuf};
use std::process::Command;

/// Non-overridable engine security and instruction-hierarchy preamble.
/// Always prepended ahead of the base system prompt (even when a trusted
/// project or global `system-prompt.md` replaces the default base prompt).
pub const ENGINE_AUTHORITY_PROMPT: &str = include_str!("prompt/engine_authority.md");

/// Default system prompt for rayucode (embedded at compile time)
pub const DEFAULT_SYSTEM_PROMPT: &str = include_str!("prompt/system_prompt.md");

/// Load the base system prompt, allowing the user to replace the built-in
/// [`DEFAULT_SYSTEM_PROMPT`] while [`ENGINE_AUTHORITY_PROMPT`] stays active.
/// Precedence: trusted project `./.rayu/system-prompt.md`, then global
/// `~/.rayu/system-prompt.md`, then the built-in default.
///
/// This is a *replacement* hook for persona/workflow guidance. To merely add
/// guidance on top of the default, use `.rayu/prompt-overlay.md` instead.
pub fn load_base_system_prompt(working_dir: Option<&Path>) -> String {
    let project_dir = working_dir.unwrap_or(Path::new("."));
    let project_candidate = project_dir.join(".rayu").join("system-prompt.md");
    let project_trusted = crate::config::Config::is_project_prompts_trusted(project_dir);
    if !project_trusted && project_candidate.exists() {
        crate::logging::info(&format!(
            "Skipping untrusted project system prompt override at {} (trust workspace in [security] config to enable)",
            project_candidate.display()
        ));
    }
    let candidates = [
        project_trusted.then_some(project_candidate),
        crate::storage::rayu_dir()
            .ok()
            .map(|dir| dir.join("system-prompt.md")),
    ];
    for path in candidates.into_iter().flatten() {
        if let Ok(content) = std::fs::read_to_string(&path) {
            let trimmed = content.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
    }
    DEFAULT_SYSTEM_PROMPT.to_string()
}

/// Prompt guidance for the optional Mermaid rendering capability.
pub const MERMAID_PROMPT: &str = "# Mermaid\n\nOnly render fenced `mermaid` blocks when the user explicitly asks for a diagram. Do not add unsolicited diagrams.";

/// Harness capabilities that conditionally contribute prompt modules.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PromptCapabilities {
    pub mermaid: bool,
}

impl Default for PromptCapabilities {
    fn default() -> Self {
        Self { mermaid: true }
    }
}

impl PromptCapabilities {
    fn current() -> Self {
        Self {
            mermaid: crate::config::config().features.mermaid,
        }
    }
}

/// Snapshot of filesystem-backed static prompt guidance captured once per
/// session so mid-session edits to `.rayu/` files never invalidate the
/// provider KV cache prefix.
#[derive(Debug, Clone)]
pub struct PromptGuidanceSnapshot {
    pub base_prompt: String,
    pub overlay: (Option<String>, usize),
    pub preferred_tools: (Option<String>, usize),
}

impl Default for PromptGuidanceSnapshot {
    fn default() -> Self {
        Self {
            base_prompt: DEFAULT_SYSTEM_PROMPT.to_string(),
            overlay: (None, 0),
            preferred_tools: (None, 0),
        }
    }
}

/// Capture filesystem-backed prompt guidance (`.rayu/system-prompt.md`,
/// `.rayu/prompt-overlay.md`, `.rayu/preferred-tools.md`) once at a session
/// boundary.
pub fn load_prompt_guidance_snapshot(working_dir: Option<&Path>) -> PromptGuidanceSnapshot {
    PromptGuidanceSnapshot {
        base_prompt: load_base_system_prompt(working_dir),
        overlay: load_prompt_overlay_files_from_dir(working_dir),
        preferred_tools: load_preferred_tools_files_from_dir(working_dir),
    }
}

fn base_system_prompt_parts_from_base(
    base_prompt: String,
    capabilities: PromptCapabilities,
) -> Vec<String> {
    let mut parts = vec![ENGINE_AUTHORITY_PROMPT.trim().to_string(), base_prompt];
    if capabilities.mermaid {
        parts.push(MERMAID_PROMPT.to_string());
    }
    parts
}

fn base_system_prompt_parts(
    capabilities: PromptCapabilities,
    working_dir: Option<&Path>,
) -> Vec<String> {
    base_system_prompt_parts_from_base(load_base_system_prompt(working_dir), capabilities)
}

/// Built-in default swarm prompt: model-routing guidance for spawned swarm
/// agents (which model/effort to pick per task kind). Users can override it by
/// creating `~/.rayu/swarm-prompt.md` (global) or `./.rayu/swarm-prompt.md`
/// (trusted project). See [`load_swarm_prompt`].
pub const DEFAULT_SWARM_PROMPT: &str = include_str!("prompt/swarm_prompt.md");

/// Load the swarm prompt used to steer swarm model routing. Precedence:
/// trusted project `./.rayu/swarm-prompt.md`, then global `~/.rayu/swarm-prompt.md`,
/// then the built-in [`DEFAULT_SWARM_PROMPT`].
pub fn load_swarm_prompt(working_dir: Option<&Path>) -> String {
    let project_dir = working_dir.unwrap_or(Path::new("."));
    let project_candidate = project_dir.join(".rayu").join("swarm-prompt.md");
    let project_trusted = crate::config::Config::is_project_prompts_trusted(project_dir);
    if !project_trusted && project_candidate.exists() {
        crate::logging::info(&format!(
            "Skipping untrusted project swarm prompt override at {} (trust workspace in [security] config to enable)",
            project_candidate.display()
        ));
    }
    let candidates = [
        project_trusted.then_some(project_candidate),
        crate::storage::rayu_dir()
            .ok()
            .map(|dir| dir.join("swarm-prompt.md")),
    ];
    for path in candidates.into_iter().flatten() {
        if let Ok(content) = std::fs::read_to_string(&path) {
            let trimmed = content.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
    }
    DEFAULT_SWARM_PROMPT.trim().to_string()
}

/// Reasoning-effort sentinel that enables swarm mode. Providers translate this
/// to the configured root effort (low by default) when building API requests,
/// while the UI/session keep the literal `swarm` marker so the agent knows to
/// append [`SWARM_USER_MESSAGE_REMINDER`] to the user's message.
pub const SWARM_EFFORT: &str = "swarm";

/// Appended to each user message while swarm mode is active.
pub const SWARM_USER_MESSAGE_REMINDER: &str = "Use swarms to get things done in parallel.";

/// Returns true when `effort` is the swarm sentinel, case-insensitive.
pub fn is_swarm_effort(effort: &str) -> bool {
    effort.trim().eq_ignore_ascii_case(SWARM_EFFORT)
}

/// Configured root reasoning level for the swarm sentinel. Providers translate
/// this real level to their supported range while retaining the sentinel in
/// session state. Ordinary reasoning efforts are left untouched.
pub fn swarm_root_reasoning_effort(effort: &str) -> Option<&'static str> {
    is_swarm_effort(effort).then(|| crate::config::config().agents.root_effort_for_swarm())
}

/// True when an effort rung is swarm mode rather than a plain reasoning level.
/// Swarm mode must not be treated as a per-model effort variant.
pub fn is_swarm_mode_effort(effort: &str) -> bool {
    is_swarm_effort(effort)
}

/// Append the swarm reminder to a user message when swarm mode is active.
/// No-op otherwise, and idempotent.
pub fn with_swarm_user_message_reminder(message: &str, effort: Option<&str>) -> String {
    if !effort.is_some_and(is_swarm_effort) || message.contains(SWARM_USER_MESSAGE_REMINDER) {
        return message.to_string();
    }
    if message.trim().is_empty() {
        return SWARM_USER_MESSAGE_REMINDER.to_string();
    }
    format!("{}\n\n{}", message.trim_end(), SWARM_USER_MESSAGE_REMINDER)
}

/// Mission-continuation template (embedded at compile time). Consumed by the
/// `mission` module in the upper `rayucode-app-core` layer; the asset lives here
/// alongside the other prompt templates.
pub const MISSION_CONTINUATION_TEMPLATE: &str = include_str!("prompt/mission_continuation.md");
const SELFDEV_MODE_PROMPT: &str = include_str!("prompt/selfdev_mode.txt");
const DESKTOP_SELFDEV_MODE_PROMPT: &str = include_str!("prompt/desktop_selfdev_mode.txt");
const SELFDEV_FOCUS_TUI_PROMPT: &str = include_str!("prompt/selfdev_focus_tui.txt");
/// Split system prompt for efficient caching
/// Static content is cached, dynamic content is not
#[derive(Debug, Clone, Default)]
pub struct SplitSystemPrompt {
    /// Static content that should be cached (instruction files, base prompt, skills)
    pub static_part: String,
    /// Dynamic turn context that changes per request (memory, active skill, reminders)
    pub dynamic_part: String,
}

impl SplitSystemPrompt {
    pub fn chars(&self) -> usize {
        match (self.static_part.is_empty(), self.dynamic_part.is_empty()) {
            (true, true) => 0,
            (false, true) => self.static_part.len(),
            (true, false) => self.dynamic_part.len(),
            (false, false) => self.static_part.len() + 2 + self.dynamic_part.len(),
        }
    }

    pub fn estimated_tokens(&self) -> usize {
        crate::util::estimate_tokens(&if self.static_part.is_empty() {
            self.dynamic_part.clone()
        } else if self.dynamic_part.is_empty() {
            self.static_part.clone()
        } else {
            format!("{}\n\n{}", self.static_part, self.dynamic_part)
        })
    }
}

/// Skill info for system prompt
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SkillInfo {
    pub name: String,
    pub description: String,
    pub is_project_local: bool,
}

const SKILL_DESC_MAX_CHARS: usize = 120;
/// Combined character budget (~1,500 tokens) for the `# Available Skills`
/// listing in the session-frozen static prefix.
pub const SKILLS_SECTION_MAX_CHARS: usize = 6_000;

fn clip_skill_description(description: &str) -> String {
    let one_line = description.split_whitespace().collect::<Vec<_>>().join(" ");
    if one_line.chars().count() <= SKILL_DESC_MAX_CHARS {
        return one_line;
    }

    let mut clipped: String = one_line
        .chars()
        .take(SKILL_DESC_MAX_CHARS.saturating_sub(1))
        .collect();
    clipped.push('…');
    clipped
}

fn build_available_skills_section(available_skills: &[SkillInfo]) -> Option<String> {
    if available_skills.is_empty() {
        return None;
    }

    let header = "# Available Skills\n\nYou have access to the following skills that the user can invoke with `/skillname`:\n";
    let footer =
        "\n\nWhen a user asks about available skills or capabilities, mention these skills.";
    const OMISSION_RESERVE: usize = 96;

    // Deterministic order for KV-cache stability: project-local skills first
    // (alphabetical), then global skills (alphabetical).
    let mut ordered: Vec<&SkillInfo> = available_skills.iter().collect();
    ordered.sort_by(|a, b| {
        b.is_project_local
            .cmp(&a.is_project_local)
            .then_with(|| a.name.cmp(&b.name))
    });

    let mut section = header.to_string();
    let max_body = SKILLS_SECTION_MAX_CHARS.saturating_sub(footer.len());
    let mut included = 0usize;
    let total = ordered.len();

    for (idx, skill) in ordered.iter().enumerate() {
        let line = format!(
            "\n- `/{} ` - {}",
            skill.name,
            clip_skill_description(&skill.description)
        );
        let remaining_after = total.saturating_sub(idx + 1);
        let reserve = if remaining_after > 0 {
            OMISSION_RESERVE
        } else {
            0
        };
        if included > 0 && section.len() + line.len() + reserve > max_body {
            break;
        }
        section.push_str(&line);
        included += 1;
    }

    let omitted = total.saturating_sub(included);
    if omitted > 0 {
        section.push_str(&format!(
            "\n- ... and {omitted} more skills (use `skill_manage` action `list` to view all)"
        ));
    }
    section.push_str(footer);
    Some(section)
}

/// Information about what's loaded in the context window
#[derive(Debug, Clone, Default)]
pub struct ContextInfo {
    // === Static (System Prompt) ===
    /// Base system prompt size (chars)
    pub system_prompt_chars: usize,
    /// Immutable session context size (chars), when persisted in transcript history.
    pub session_context_chars: usize,
    /// Whether project AGENTS.md was loaded
    pub has_project_agents_md: bool,
    /// Project AGENTS.md size (chars)
    pub project_agents_md_chars: usize,
    /// Whether global ~/AGENTS.md was loaded
    pub has_global_agents_md: bool,
    /// Global AGENTS.md size (chars)
    pub global_agents_md_chars: usize,
    /// Skills section size (chars)
    pub skills_chars: usize,
    /// Self-dev section size (chars)
    pub selfdev_chars: usize,
    /// Memory section size (chars)
    pub memory_chars: usize,
    /// Prompt overlay section size (chars)
    pub prompt_overlay_chars: usize,
    /// Preferred tools section size (chars)
    pub preferred_tools_chars: usize,
    // === Dynamic (Conversation) ===
    /// Tool definitions sent to API (chars)
    pub tool_defs_chars: usize,
    /// Number of tool definitions
    pub tool_defs_count: usize,
    /// User messages total size (chars)
    pub user_messages_chars: usize,
    /// Number of user messages
    pub user_messages_count: usize,
    /// Assistant messages total size (chars)
    pub assistant_messages_chars: usize,
    /// Number of assistant messages
    pub assistant_messages_count: usize,
    /// Tool calls size (chars)
    pub tool_calls_chars: usize,
    /// Number of tool calls
    pub tool_calls_count: usize,
    /// Tool results size (chars)
    pub tool_results_chars: usize,
    /// Number of tool results
    pub tool_results_count: usize,

    /// Total system prompt size (chars)
    pub total_chars: usize,
}

impl ContextInfo {
    /// Rough estimate of tokens (chars / 4 is a common approximation)
    pub fn estimated_tokens(&self) -> usize {
        self.total_chars / 4
    }

    pub fn prompt_prefix_chars(&self) -> usize {
        self.system_prompt_chars
            + self.session_context_chars
            + self.project_agents_md_chars
            + self.global_agents_md_chars
            + self.skills_chars
            + self.selfdev_chars
            + self.memory_chars
            + self.prompt_overlay_chars
            + self.preferred_tools_chars
            + self.tool_defs_chars
    }

    pub fn prompt_prefix_tokens(&self) -> usize {
        self.prompt_prefix_chars() / 4
    }

    pub fn tool_definition_tokens(&self) -> usize {
        self.tool_defs_chars / 4
    }

    /// Get breakdown as (label, chars, icon) tuples for display
    pub fn breakdown(&self) -> Vec<(&'static str, usize, &'static str)> {
        let mut parts = vec![
            ("sys", self.system_prompt_chars, "⚙"),
            ("session", self.session_context_chars, "🌍"),
        ];
        if self.has_project_agents_md {
            parts.push(("agents", self.project_agents_md_chars, "📋"));
        }
        if self.has_global_agents_md {
            parts.push(("~agents", self.global_agents_md_chars, "📋"));
        }
        if self.skills_chars > 0 {
            parts.push(("skills", self.skills_chars, "🔧"));
        }
        if self.selfdev_chars > 0 {
            parts.push(("dev", self.selfdev_chars, "🛠"));
        }
        if self.memory_chars > 0 {
            parts.push(("mem", self.memory_chars, "🧠"));
        }
        if self.prompt_overlay_chars > 0 {
            parts.push(("overlay", self.prompt_overlay_chars, "🧩"));
        }
        if self.preferred_tools_chars > 0 {
            parts.push(("tools", self.preferred_tools_chars, "🧰"));
        }
        parts
    }
}

/// Build the full system prompt with static context.
pub fn build_system_prompt(skill_prompt: Option<&str>, available_skills: &[SkillInfo]) -> String {
    build_system_prompt_with_selfdev(skill_prompt, available_skills, false)
}

/// Build the full system prompt with optional self-dev tools
pub fn build_system_prompt_with_selfdev(
    skill_prompt: Option<&str>,
    available_skills: &[SkillInfo],
    is_selfdev: bool,
) -> String {
    let (prompt, _) = build_system_prompt_with_context(skill_prompt, available_skills, is_selfdev);
    prompt
}

/// Build the full system prompt and return context info about what was loaded
pub fn build_system_prompt_with_context(
    skill_prompt: Option<&str>,
    available_skills: &[SkillInfo],
    is_selfdev: bool,
) -> (String, ContextInfo) {
    build_system_prompt_with_context_and_memory(skill_prompt, available_skills, is_selfdev, None)
}

/// Build the full system prompt with optional memory section and return context info
pub fn build_system_prompt_with_context_and_memory(
    skill_prompt: Option<&str>,
    available_skills: &[SkillInfo],
    is_selfdev: bool,
    memory_prompt: Option<&str>,
) -> (String, ContextInfo) {
    build_system_prompt_full(
        skill_prompt,
        available_skills,
        is_selfdev,
        memory_prompt,
        None,
    )
}

/// Build the full system prompt with working directory support for loading context files
pub fn build_system_prompt_full(
    skill_prompt: Option<&str>,
    available_skills: &[SkillInfo],
    is_selfdev: bool,
    memory_prompt: Option<&str>,
    working_dir: Option<&Path>,
) -> (String, ContextInfo) {
    build_system_prompt_full_with_capabilities(
        skill_prompt,
        available_skills,
        is_selfdev,
        memory_prompt,
        working_dir,
        PromptCapabilities::current(),
    )
}

pub fn build_system_prompt_full_with_capabilities(
    skill_prompt: Option<&str>,
    available_skills: &[SkillInfo],
    is_selfdev: bool,
    memory_prompt: Option<&str>,
    working_dir: Option<&Path>,
    capabilities: PromptCapabilities,
) -> (String, ContextInfo) {
    let mut parts = base_system_prompt_parts(capabilities, working_dir);
    let mut info = ContextInfo {
        system_prompt_chars: parts.join("\n\n").len(),
        ..Default::default()
    };

    // Desktop checkout identity takes precedence over the CLI self-dev flag.
    if is_desktop_working_dir(working_dir) {
        info.selfdev_chars = DESKTOP_SELFDEV_MODE_PROMPT.len();
        parts.push(DESKTOP_SELFDEV_MODE_PROMPT.to_string());
    } else if is_selfdev {
        let selfdev_prompt = build_selfdev_prompt_for_working_dir(working_dir);
        info.selfdev_chars = selfdev_prompt.len();
        parts.push(selfdev_prompt);
    }

    // Add AGENTS.md instructions with tracking (from working_dir or cwd)
    let (md_content, md_info) = load_agents_md_files_from_dir(working_dir);
    if let Some(content) = md_content {
        parts.push(content);
    }
    // Merge file info
    info.has_project_agents_md = md_info.has_project_agents_md;
    info.project_agents_md_chars = md_info.project_agents_md_chars;
    info.has_global_agents_md = md_info.has_global_agents_md;
    info.global_agents_md_chars = md_info.global_agents_md_chars;

    // Add optional prompt overlays from ~/.rayu/ and ./.rayu/
    let (overlay_content, overlay_chars) = load_prompt_overlay_files_from_dir(working_dir);
    if let Some(content) = overlay_content {
        info.prompt_overlay_chars = overlay_chars;
        parts.push(content);
    }

    // Add optional preferred-tool guidance from ~/.rayu/ and ./.rayu/
    let (preferred_tools_content, preferred_tools_chars) =
        load_preferred_tools_files_from_dir(working_dir);
    if let Some(content) = preferred_tools_content {
        info.preferred_tools_chars = preferred_tools_chars;
        parts.push(content);
    }

    if let Some(memory) = memory_prompt {
        info.memory_chars = memory.len();
        parts.push(memory.to_string());
    }

    // Add available skills list
    if let Some(skills_section) = build_available_skills_section(available_skills) {
        info.skills_chars = skills_section.len();
        parts.push(skills_section);
    }

    // Add active skill prompt
    if let Some(skill) = skill_prompt {
        parts.push(format!("# Active Skill\n\n{}", skill));
    }

    let prompt = parts.join("\n\n");
    info.total_chars = prompt.len();

    (prompt, info)
}

/// Build system prompt split into static (cacheable) and dynamic parts
/// This improves cache hit rate by keeping frequently-changing content separate
pub fn build_system_prompt_split(
    skill_prompt: Option<&str>,
    available_skills: &[SkillInfo],
    is_selfdev: bool,
    memory_prompt: Option<&str>,
    working_dir: Option<&Path>,
) -> (SplitSystemPrompt, ContextInfo) {
    build_system_prompt_split_with_capabilities(
        skill_prompt,
        available_skills,
        is_selfdev,
        memory_prompt,
        working_dir,
        PromptCapabilities::current(),
    )
}

pub fn build_system_prompt_split_with_capabilities(
    skill_prompt: Option<&str>,
    available_skills: &[SkillInfo],
    is_selfdev: bool,
    memory_prompt: Option<&str>,
    working_dir: Option<&Path>,
    capabilities: PromptCapabilities,
) -> (SplitSystemPrompt, ContextInfo) {
    let agents_md = load_agents_md_files_from_dir(working_dir);
    build_system_prompt_split_with_capabilities_and_agents_md(
        skill_prompt,
        available_skills,
        is_selfdev,
        memory_prompt,
        working_dir,
        capabilities,
        agents_md,
    )
}

/// Build a split prompt using an already captured AGENTS.md snapshot.
///
/// Long-lived agents use this to keep their provider-cache prefix stable when a
/// tool edits AGENTS.md during the session. New sessions still capture the
/// latest instructions.
pub fn build_system_prompt_split_with_agents_md(
    skill_prompt: Option<&str>,
    available_skills: &[SkillInfo],
    is_selfdev: bool,
    memory_prompt: Option<&str>,
    working_dir: Option<&Path>,
    agents_md: (Option<String>, ContextInfo),
) -> (SplitSystemPrompt, ContextInfo) {
    build_system_prompt_split_with_capabilities_and_agents_md(
        skill_prompt,
        available_skills,
        is_selfdev,
        memory_prompt,
        working_dir,
        PromptCapabilities::current(),
        agents_md,
    )
}

/// Build a split prompt using already-captured `AGENTS.md` and `.rayu/` prompt
/// guidance snapshots so mid-session file edits never bust the provider cache.
pub fn build_system_prompt_split_with_snapshots(
    skill_prompt: Option<&str>,
    available_skills: &[SkillInfo],
    is_selfdev: bool,
    memory_prompt: Option<&str>,
    working_dir: Option<&Path>,
    agents_md: (Option<String>, ContextInfo),
    guidance: &PromptGuidanceSnapshot,
) -> (SplitSystemPrompt, ContextInfo) {
    build_system_prompt_split_with_capabilities_and_snapshots(
        skill_prompt,
        available_skills,
        is_selfdev,
        memory_prompt,
        working_dir,
        PromptCapabilities::current(),
        agents_md,
        guidance,
    )
}

fn build_system_prompt_split_with_capabilities_and_agents_md(
    skill_prompt: Option<&str>,
    available_skills: &[SkillInfo],
    is_selfdev: bool,
    memory_prompt: Option<&str>,
    working_dir: Option<&Path>,
    capabilities: PromptCapabilities,
    agents_md: (Option<String>, ContextInfo),
) -> (SplitSystemPrompt, ContextInfo) {
    let guidance = load_prompt_guidance_snapshot(working_dir);
    build_system_prompt_split_with_capabilities_and_snapshots(
        skill_prompt,
        available_skills,
        is_selfdev,
        memory_prompt,
        working_dir,
        capabilities,
        agents_md,
        &guidance,
    )
}

#[allow(clippy::too_many_arguments)]
fn build_system_prompt_split_with_capabilities_and_snapshots(
    skill_prompt: Option<&str>,
    available_skills: &[SkillInfo],
    is_selfdev: bool,
    memory_prompt: Option<&str>,
    working_dir: Option<&Path>,
    capabilities: PromptCapabilities,
    agents_md: (Option<String>, ContextInfo),
    guidance: &PromptGuidanceSnapshot,
) -> (SplitSystemPrompt, ContextInfo) {
    let mut static_parts =
        base_system_prompt_parts_from_base(guidance.base_prompt.clone(), capabilities);
    let mut dynamic_parts = Vec::new();
    let mut info = ContextInfo {
        system_prompt_chars: static_parts.join("\n\n").len(),
        ..Default::default()
    };

    // === STATIC CONTENT (cacheable) ===

    // Keep Desktop guidance cacheable and separate from CLI self-development.
    if is_desktop_working_dir(working_dir) {
        info.selfdev_chars = DESKTOP_SELFDEV_MODE_PROMPT.len();
        static_parts.push(DESKTOP_SELFDEV_MODE_PROMPT.to_string());
    } else if is_selfdev {
        let selfdev_prompt = build_selfdev_prompt_static_for_working_dir(working_dir);
        info.selfdev_chars = selfdev_prompt.len();
        static_parts.push(selfdev_prompt);
    }

    // Add AGENTS.md instructions (static per project)
    let (md_content, md_info) = agents_md;
    if let Some(content) = md_content {
        static_parts.push(content);
    }
    info.has_project_agents_md = md_info.has_project_agents_md;
    info.project_agents_md_chars = md_info.project_agents_md_chars;
    info.has_global_agents_md = md_info.has_global_agents_md;
    info.global_agents_md_chars = md_info.global_agents_md_chars;

    // Add optional prompt overlays from ~/.rayu/ and ./.rayu/ (snapshotted per session)
    if let Some(ref content) = guidance.overlay.0 {
        info.prompt_overlay_chars = guidance.overlay.1;
        static_parts.push(content.clone());
    }

    // Add optional preferred-tool guidance (snapshotted per session)
    if let Some(ref content) = guidance.preferred_tools.0 {
        info.preferred_tools_chars = guidance.preferred_tools.1;
        static_parts.push(content.clone());
    }

    // Add available skills list (fairly static)
    if let Some(skills_section) = build_available_skills_section(available_skills) {
        info.skills_chars = skills_section.len();
        static_parts.push(skills_section);
    }

    // === TURN CONTEXT (not cached) ===

    // Memory prompt (changes per conversation)
    if let Some(memory) = memory_prompt {
        info.memory_chars = memory.len();
        dynamic_parts.push(memory.to_string());
    }

    // Active skill prompt (changes per skill invocation)
    if let Some(skill) = skill_prompt {
        dynamic_parts.push(format!("# Active Skill\n\n{}", skill));
    }

    let static_part = static_parts.join("\n\n");
    let dynamic_part = dynamic_parts.join("\n\n");
    info.total_chars = static_part.len() + dynamic_part.len();

    (
        SplitSystemPrompt {
            static_part,
            dynamic_part,
        },
        info,
    )
}

/// Detect Desktop independently of the CLI self-development flag.
fn is_desktop_working_dir(working_dir: Option<&Path>) -> bool {
    working_dir
        .and_then(rayucode_selfdev_types::desktop_repo_root)
        .is_some()
}

/// Build self-dev tools prompt section (static version without dynamic socket path)
#[cfg(test)]
fn build_selfdev_prompt_static() -> String {
    build_selfdev_prompt_static_for_context(SelfDevProductContext::Tui)
}

/// Build self-dev tools prompt section
#[cfg(test)]
fn build_selfdev_prompt() -> String {
    build_selfdev_prompt_for_context(SelfDevProductContext::Tui)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SelfDevProductContext {
    Tui,
}

impl SelfDevProductContext {
    fn from_working_dir(_working_dir: Option<&Path>) -> Self {
        Self::Tui
    }

    fn prompt_block(self) -> &'static str {
        match self {
            Self::Tui => SELFDEV_FOCUS_TUI_PROMPT,
        }
    }
}

fn build_selfdev_prompt_static_for_working_dir(working_dir: Option<&Path>) -> String {
    build_selfdev_prompt_static_for_context(SelfDevProductContext::from_working_dir(working_dir))
}

fn build_selfdev_prompt_for_working_dir(working_dir: Option<&Path>) -> String {
    build_selfdev_prompt_for_context(SelfDevProductContext::from_working_dir(working_dir))
}

fn build_selfdev_prompt_static_for_context(context: SelfDevProductContext) -> String {
    build_selfdev_prompt_for_context(context).replace("__DEBUG_SOCKET_BLOCK__\n\n", "")
}

fn build_selfdev_prompt_for_context(context: SelfDevProductContext) -> String {
    SELFDEV_MODE_PROMPT.replace("__SELFDEV_PRODUCT_FOCUS__", context.prompt_block())
}

/// Build immutable session context captured once per session.
pub fn build_session_context(working_dir: Option<&Path>) -> String {
    let mut lines = vec!["# Session Context".to_string()];

    if is_desktop_working_dir(working_dir) {
        lines.push("Self-development mode: desktop".to_string());
    }

    lines.extend(session_datetime_lines());
    lines.push(format!("OS: {}", std::env::consts::OS));
    lines.push(format!("Architecture: {}", std::env::consts::ARCH));
    if let Some(shell) = current_shell_label() {
        lines.push(format!("Shell: {}", shell));
    }
    lines.push(format!(
        "RayuCode version: {} ({})",
        rayucode_build_meta::version(),
        rayucode_build_meta::git_hash()
    ));

    if let Ok(rayu_dir) = crate::storage::rayu_dir() {
        lines.push(format!(
            "Scratchpad directory: {}",
            rayu_dir.join("scratch").display()
        ));
    }

    if let Some(hardware) = hardware_context() {
        lines.push(hardware);
    }

    let cwd = working_dir.map(Path::to_path_buf);
    if let Some(cwd) = cwd.as_deref() {
        lines.push(format!("Working directory: {}", cwd.display()));
        if let Some(git_info) = get_git_info(Some(cwd)) {
            lines.push("Is git repository: true".to_string());
            lines.push(git_info);
        } else {
            lines.push("Is git repository: false".to_string());
        }
        let supplied = supplied_instruction_filenames(Some(cwd));
        if !supplied.is_empty() {
            lines.push(format!(
                "Supplied instruction files (already in prompt, do not re-read unless edited): {}",
                supplied.join(", ")
            ));
        }
        if let Some(project_map) = crate::project_map::render_session_project_map(cwd) {
            lines.push(project_map);
        }
    }

    lines.join("\n")
}

/// Build the initial session-context message with strict trust separation:
/// trusted harness metadata and manifest Project Map live inside
/// `<system-reminder>`, while Level-5 untrusted README excerpts live OUTSIDE
/// `</system-reminder>` inside `<untrusted_repo_readme>`.
pub fn build_session_context_message(working_dir: Option<&Path>) -> String {
    let trusted = build_session_context(working_dir);
    let mut wrapped = format!("<system-reminder>\n{}\n</system-reminder>", trusted.trim());
    if let Some(readme) = working_dir.and_then(crate::project_map::render_session_untrusted_readme)
    {
        wrapped.push_str("\n\n");
        wrapped.push_str(&readme);
    }
    wrapped
}

fn current_shell_label() -> Option<String> {
    #[cfg(windows)]
    {
        std::env::var("COMSPEC")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .or_else(|| Some("cmd.exe".to_string()))
    }
    #[cfg(not(windows))]
    {
        std::env::var("SHELL").ok().filter(|v| !v.trim().is_empty())
    }
}

fn session_datetime_lines() -> [String; 3] {
    std::panic::catch_unwind(|| format_session_datetime(chrono::Local::now()))
        .unwrap_or_else(|_| format_session_datetime(chrono::Utc::now()))
}

fn format_session_datetime<Tz>(now: chrono::DateTime<Tz>) -> [String; 3]
where
    Tz: chrono::TimeZone,
    Tz::Offset: std::fmt::Display,
{
    [
        format!("Date: {}", now.format("%Y-%m-%d")),
        format!("Time: {}", now.format("%H:%M:%S")),
        format!("Timezone: {}", now.format("%Z")),
    ]
}

/// Get git branch and status summary
///
/// Every connecting client builds a session context, and a reload reconnects
/// dozens at once, each forking three `git` processes for usually the same
/// repo (avg 0.8s, up to 2.4s under that storm). Share one probe per
/// directory across concurrent callers and reuse it briefly. The TTL is short
/// enough that a genuinely new session still sees current status.
fn get_git_info(working_dir: Option<&Path>) -> Option<String> {
    use std::collections::HashMap;
    use std::sync::{Arc, LazyLock, Mutex};
    use std::time::{Duration, Instant};

    const TTL: Duration = Duration::from_secs(3);
    type Slot = Arc<Mutex<Option<(Instant, Option<String>)>>>;
    static CACHE: LazyLock<Mutex<HashMap<Option<std::path::PathBuf>, Slot>>> =
        LazyLock::new(Default::default);

    let key = working_dir.map(Path::to_path_buf);
    let slot = CACHE
        .lock()
        .map(|mut cache| cache.entry(key).or_default().clone())
        .ok();
    let Some(slot) = slot else {
        return get_git_info_uncached(working_dir);
    };
    // Holding the per-directory lock while probing makes concurrent callers
    // for the same repo wait for one result instead of forking their own.
    let mut entry = slot.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some((at, info)) = entry.as_ref()
        && at.elapsed() < TTL
    {
        return info.clone();
    }
    let info = get_git_info_uncached(working_dir);
    *entry = Some((Instant::now(), info.clone()));
    info
}

fn get_git_info_uncached(working_dir: Option<&Path>) -> Option<String> {
    let git_cmd = || {
        let mut cmd = Command::new("git");
        if let Some(dir) = working_dir {
            cmd.current_dir(dir);
        }
        crate::platform::apply_no_console_window(&mut cmd);
        cmd
    };
    // Check if we're in a git repo
    let in_repo = git_cmd()
        .args(["rev-parse", "--is-inside-work-tree"])
        .output()
        .ok()
        .map(|o| o.status.success())
        .unwrap_or(false);

    if !in_repo {
        return None;
    }

    let mut info = vec!["Git:".to_string()];

    // Current branch
    if let Ok(output) = git_cmd().args(["branch", "--show-current"]).output()
        && output.status.success()
    {
        let branch = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if !branch.is_empty() {
            info.push(format!("  Branch: {}", branch));
        }
    }

    // Default / main branch if origin/HEAD is configured
    if let Ok(output) = git_cmd()
        .args(["symbolic-ref", "--short", "refs/remotes/origin/HEAD"])
        .output()
        && output.status.success()
    {
        let raw = String::from_utf8_lossy(&output.stdout).trim().to_string();
        let main_branch = raw.strip_prefix("origin/").unwrap_or(&raw);
        if !main_branch.is_empty() {
            info.push(format!("  Main branch: {}", main_branch));
        }
    }

    // Short status (modified files count)
    if let Ok(output) = git_cmd().args(["status", "--porcelain"]).output()
        && output.status.success()
    {
        let status = String::from_utf8_lossy(&output.stdout);
        let modified: Vec<&str> = status.lines().take(5).collect();
        if !modified.is_empty() {
            info.push(format!("  Modified: {} files", status.lines().count()));
            for file in modified {
                info.push(format!("    {}", file));
            }
            if status.lines().count() > 5 {
                info.push("    ...".to_string());
            }
        }
    }

    // Recent commits (last 5 one-line summaries for rapid repo orientation)
    if let Ok(output) = git_cmd()
        .args(["log", "-n", "5", "--oneline", "--no-decorate"])
        .output()
        && output.status.success()
    {
        let log_out = String::from_utf8_lossy(&output.stdout);
        let commits: Vec<&str> = log_out.lines().filter(|l| !l.trim().is_empty()).collect();
        if !commits.is_empty() {
            info.push("  Recent commits:".to_string());
            for line in commits {
                let clipped = crate::util::truncate_str(line, 120);
                info.push(format!("    {}", clipped));
            }
        }
    }

    if info.len() > 1 {
        Some(info.join("\n"))
    } else {
        Some("Git:\n  Status: clean (no commits yet)".to_string())
    }
}

fn hardware_context() -> Option<String> {
    // Hardware never changes for the life of the process, but this used to be
    // rebuilt for every session create/attach, forking `lspci` each time. On a
    // busy shared server that meant one subprocess per client connection.
    static HARDWARE_CONTEXT: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    HARDWARE_CONTEXT
        .get_or_init(hardware_context_uncached)
        .clone()
}

fn hardware_context_uncached() -> Option<String> {
    let mut lines = Vec::new();

    if let Some(machine) = machine_model() {
        lines.push(format!("  Machine: {}", machine));
    }
    if let Some(cpu) = cpu_model() {
        lines.push(format!("  CPU: {}", cpu));
    }
    if let Some(gpu) = gpu_summary() {
        lines.push(format!("  GPU: {}", gpu));
    }
    if let Some(memory) = memory_summary() {
        lines.push(format!("  Memory: {}", memory));
    }

    if lines.is_empty() {
        None
    } else {
        let mut out = vec!["Hardware:".to_string()];
        out.extend(lines);
        Some(out.join("\n"))
    }
}

fn read_trimmed_file(path: impl Into<PathBuf>) -> Option<String> {
    std::fs::read_to_string(path.into())
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

fn machine_model() -> Option<String> {
    let vendor = read_trimmed_file("/sys/devices/virtual/dmi/id/sys_vendor");
    let product = read_trimmed_file("/sys/devices/virtual/dmi/id/product_name");
    match (vendor, product) {
        (Some(vendor), Some(product)) if product.contains(&vendor) => Some(product),
        (Some(vendor), Some(product)) => Some(format!("{} {}", vendor, product)),
        (None, Some(product)) => Some(product),
        (Some(vendor), None) => Some(vendor),
        (None, None) => None,
    }
}

fn cpu_model() -> Option<String> {
    let cpuinfo = std::fs::read_to_string("/proc/cpuinfo").ok()?;
    cpuinfo.lines().find_map(|line| {
        let (_, value) = line.split_once(':')?;
        if line.trim_start().starts_with("model name") {
            let value = value.trim();
            if value.is_empty() {
                None
            } else {
                Some(value.to_string())
            }
        } else {
            None
        }
    })
}

fn memory_summary() -> Option<String> {
    let meminfo = std::fs::read_to_string("/proc/meminfo").ok()?;
    let kb = meminfo.lines().find_map(|line| {
        let rest = line.strip_prefix("MemTotal:")?.trim();
        rest.split_whitespace().next()?.parse::<u64>().ok()
    })?;
    let gib = kb as f64 / 1024.0 / 1024.0;
    Some(format!("{:.1} GiB", gib))
}

fn gpu_summary() -> Option<String> {
    let output = Command::new("lspci").output().ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let mut gpus: Vec<String> = text
        .lines()
        .filter(|line| {
            line.contains(" VGA compatible controller")
                || line.contains(" 3D controller")
                || line.contains(" Display controller")
        })
        .filter_map(|line| {
            line.split_once(':')
                .map(|(_, rest)| rest.trim().to_string())
        })
        .collect();
    gpus.dedup();
    if gpus.is_empty() {
        None
    } else {
        Some(gpus.join("; "))
    }
}

fn same_canonical_path(first: &Path, second: &Path) -> bool {
    match (std::fs::canonicalize(first), std::fs::canonicalize(second)) {
        (Ok(first), Ok(second)) => first == second,
        _ => false,
    }
}

#[cfg(test)]
fn load_agents_md_files_from_dirs(
    project_dir: &Path,
    global_agents_md: Option<&Path>,
) -> (Option<String>, ContextInfo) {
    load_instruction_files_from_dirs(project_dir, global_agents_md, None)
}

struct LoadedInstructionFiles {
    contents: Vec<String>,
    info: ContextInfo,
    supplied_names: Vec<String>,
    loaded_paths: Vec<PathBuf>,
    project_trimmed_texts: std::collections::HashSet<String>,
}

fn collect_instruction_files_from_dirs(
    project_dir: &Path,
    global_agents_md: Option<&Path>,
    global_rayu_md: Option<&Path>,
) -> LoadedInstructionFiles {
    let mut contents = vec![];
    let mut info = ContextInfo::default();
    let mut supplied_names = Vec::new();
    let mut loaded_paths: Vec<PathBuf> = Vec::new();
    let mut project_trimmed_texts: std::collections::HashSet<String> =
        std::collections::HashSet::new();

    // Helper to load a non-empty file if it exists, returning (formatted_content, trimmed, raw_size)
    let load_file = |path: &Path, label: &str| -> Option<(String, String, usize)> {
        if path.exists() {
            let content = match std::fs::read_to_string(path) {
                Ok(content) => content,
                Err(err) => {
                    crate::logging::debug(&format!(
                        "Failed to read instruction file {}: {err}",
                        path.display()
                    ));
                    return None;
                }
            };
            let trimmed = content.trim();
            if trimmed.is_empty() {
                return None;
            }
            let raw_size = content.len();
            let formatted = format!("# {}\n\n{}", label, trimmed);
            Some((formatted, trimmed.to_string(), raw_size))
        } else {
            None
        }
    };

    let is_duplicate_path = |candidate: &Path, seen: &[PathBuf]| -> bool {
        seen.iter()
            .any(|existing| same_canonical_path(existing, candidate))
    };

    for (rel, label) in [
        ("AGENTS.md", "Project Instructions (AGENTS.md)"),
        ("CLAUDE.md", "Project Instructions (CLAUDE.md)"),
        ("RAYU.md", "Project Instructions (RAYU.md)"),
        (".rayu/RAYU.md", "Project Instructions (.rayu/RAYU.md)"),
        ("RAYU.local.md", "Project Instructions (RAYU.local.md)"),
    ] {
        let candidate = project_dir.join(rel);
        if is_duplicate_path(&candidate, &loaded_paths) {
            continue;
        }
        let Some((content, trimmed, size)) = load_file(&candidate, label) else {
            continue;
        };
        // Content-level dedup matches Claude Code's `unseen-files.ts`: if a
        // project file duplicates an already-loaded project instruction file's
        // trimmed text (for example a copied CLAUDE.md/AGENTS.md pair), keep
        // only the first occurrence.
        if !project_trimmed_texts.insert(trimmed) {
            loaded_paths.push(candidate);
            continue;
        }
        info.has_project_agents_md = true;
        info.project_agents_md_chars += size;
        loaded_paths.push(candidate);
        supplied_names.push(rel.to_string());
        contents.push(content);
    }

    if let Some(global_agents_md) = global_agents_md
        && !is_duplicate_path(global_agents_md, &loaded_paths)
        && let Some((content, _trimmed, size)) =
            load_file(global_agents_md, "Global Instructions (~/AGENTS.md)")
    {
        info.has_global_agents_md = true;
        info.global_agents_md_chars += size;
        loaded_paths.push(global_agents_md.to_path_buf());
        supplied_names.push("~/AGENTS.md".to_string());
        contents.push(content);
    }

    if let Some(global_rayu_md) = global_rayu_md
        && !is_duplicate_path(global_rayu_md, &loaded_paths)
        && let Some((content, _trimmed, size)) =
            load_file(global_rayu_md, "Global Instructions (~/.rayu/RAYU.md)")
    {
        info.has_global_agents_md = true;
        info.global_agents_md_chars += size;
        loaded_paths.push(global_rayu_md.to_path_buf());
        supplied_names.push("~/.rayu/RAYU.md".to_string());
        contents.push(content);
    }

    LoadedInstructionFiles {
        contents,
        info,
        supplied_names,
        loaded_paths,
        project_trimmed_texts,
    }
}

fn load_instruction_files_from_dirs(
    project_dir: &Path,
    global_agents_md: Option<&Path>,
    global_rayu_md: Option<&Path>,
) -> (Option<String>, ContextInfo) {
    let mut loaded =
        collect_instruction_files_from_dirs(project_dir, global_agents_md, global_rayu_md);

    if loaded.contents.is_empty() {
        (None, loaded.info)
    } else if loaded.contents.len() == 1 {
        (Some(loaded.contents.remove(0)), loaded.info)
    } else {
        // Several files loaded: state how they combine so conflicts resolve
        // predictably. Load order is unchanged (project before global, and
        // within a scope AGENTS.md, CLAUDE.md, RAYU.md, .rayu/RAYU.md, RAYU.local.md).
        loaded
            .contents
            .insert(0, INSTRUCTION_PRECEDENCE_NOTE.to_string());
        (Some(loaded.contents.join("\n\n")), loaded.info)
    }
}

/// Short display names of root/global instruction files actually loaded into
/// the prompt for `working_dir` (post canonical-path and content dedup).
pub fn supplied_instruction_filenames(working_dir: Option<&Path>) -> Vec<String> {
    let project_dir = working_dir.unwrap_or(Path::new("."));
    let global_agents_md = crate::storage::user_home_path("AGENTS.md").ok();
    let global_rayu_md = crate::storage::rayu_dir().ok().map(|d| d.join("RAYU.md"));
    collect_instruction_files_from_dirs(
        project_dir,
        global_agents_md.as_deref(),
        global_rayu_md.as_deref(),
    )
    .supplied_names
}

/// Canonical paths and trimmed project instruction texts already loaded at the
/// session root, used by lazy nested instruction loading to avoid duplicates.
pub fn loaded_root_instruction_signatures(
    working_dir: Option<&Path>,
) -> (Vec<PathBuf>, std::collections::HashSet<String>) {
    let project_dir = working_dir.unwrap_or(Path::new("."));
    let global_agents_md = crate::storage::user_home_path("AGENTS.md").ok();
    let global_rayu_md = crate::storage::rayu_dir().ok().map(|d| d.join("RAYU.md"));
    let loaded = collect_instruction_files_from_dirs(
        project_dir,
        global_agents_md.as_deref(),
        global_rayu_md.as_deref(),
    );
    let canonical_paths = loaded
        .loaded_paths
        .into_iter()
        .map(|p| std::fs::canonicalize(&p).unwrap_or(p))
        .collect();
    (canonical_paths, loaded.project_trimmed_texts)
}

/// Precedence rule prepended when more than one instruction file loads.
const INSTRUCTION_PRECEDENCE_NOTE: &str = "# Instruction Precedence\n\n\
Several instruction files follow. When they conflict: the user's direct requests \
win, then project files over global files. Within the project, later and more \
specific files refine earlier ones (AGENTS.md, then CLAUDE.md, then RAYU.md, \
then .rayu/RAYU.md, then RAYU.local.md). Global files (~/AGENTS.md, ~/.rayu/RAYU.md) \
apply only where the project files are silent.";

/// Load instruction files from a working directory, in this order: project
/// `AGENTS.md`, `RAYU.md`, `.rayu/RAYU.md`, `RAYU.local.md`, then global
/// `~/AGENTS.md` and `~/.rayu/RAYU.md`. Files resolving to the same path load
/// once. With several files, an "Instruction Precedence" header is prepended.
pub fn load_agents_md_files_from_dir(working_dir: Option<&Path>) -> (Option<String>, ContextInfo) {
    let project_dir = working_dir.unwrap_or(Path::new("."));
    let global_agents_md = crate::storage::user_home_path("AGENTS.md").ok();
    let global_rayu_md = crate::storage::rayu_dir().ok().map(|d| d.join("RAYU.md"));
    load_instruction_files_from_dirs(
        project_dir,
        global_agents_md.as_deref(),
        global_rayu_md.as_deref(),
    )
}

/// Load optional prompt overlay markdown from ~/.rayu/ and ./.rayu/
fn load_prompt_overlay_files_from_dir(working_dir: Option<&Path>) -> (Option<String>, usize) {
    let mut contents = vec![];
    let mut total_chars = 0usize;

    let load_file = |path: &Path, label: &str| -> Option<(String, usize)> {
        if path.exists() {
            match std::fs::read_to_string(path) {
                Ok(content) => {
                    let raw_size = content.len();
                    let formatted = format!("# {}\n\n{}", label, content.trim());
                    Some((formatted, raw_size))
                }
                Err(err) => {
                    crate::logging::debug(&format!(
                        "Failed to read prompt overlay {}: {err}",
                        path.display()
                    ));
                    None
                }
            }
        } else {
            None
        }
    };

    let project_dir = working_dir.unwrap_or(Path::new("."));
    let project_overlay = project_dir.join(".rayu").join("prompt-overlay.md");
    let project_trusted = crate::config::Config::is_project_prompts_trusted(project_dir);
    let mut loaded_project = false;
    if project_trusted {
        if let Some((content, size)) = load_file(
            &project_overlay,
            "Project Prompt Overlay (.rayu/prompt-overlay.md)",
        ) {
            total_chars += size;
            contents.push(content);
            loaded_project = true;
        }
    } else if project_overlay.exists() {
        crate::logging::info(&format!(
            "Skipping untrusted project prompt overlay at {} (trust workspace in [security] config to enable)",
            project_overlay.display()
        ));
    }

    if let Ok(global_overlay) = crate::storage::rayu_dir().map(|dir| dir.join("prompt-overlay.md"))
        && !(loaded_project && same_canonical_path(&project_overlay, &global_overlay))
        && let Some((content, size)) = load_file(
            &global_overlay,
            "Global Prompt Overlay (~/.rayu/prompt-overlay.md)",
        )
    {
        total_chars += size;
        contents.push(content);
    }

    if contents.is_empty() {
        (None, 0)
    } else {
        (Some(contents.join("\n\n")), total_chars)
    }
}

/// Load optional preferred-tool guidance from ~/.rayu/ and ./.rayu/
fn load_preferred_tools_files_from_dir(working_dir: Option<&Path>) -> (Option<String>, usize) {
    let mut contents = vec![];
    let mut total_chars = 0usize;

    let load_file = |path: &Path, label: &str| -> Option<(String, usize)> {
        if path.exists() {
            match std::fs::read_to_string(path) {
                Ok(content) => {
                    let raw_size = content.len();
                    let formatted = format!("# {}\n\n{}", label, content.trim());
                    Some((formatted, raw_size))
                }
                Err(err) => {
                    crate::logging::debug(&format!(
                        "Failed to read prompt overlay {}: {err}",
                        path.display()
                    ));
                    None
                }
            }
        } else {
            None
        }
    };

    let project_dir = working_dir.unwrap_or(Path::new("."));
    let project_preferred_tools = project_dir.join(".rayu").join("preferred-tools.md");
    let project_trusted = crate::config::Config::is_project_prompts_trusted(project_dir);
    let mut loaded_project = false;
    if project_trusted {
        if let Some((content, size)) = load_file(
            &project_preferred_tools,
            "Project Preferred Tools (.rayu/preferred-tools.md)",
        ) {
            total_chars += size;
            contents.push(content);
            loaded_project = true;
        }
    } else if project_preferred_tools.exists() {
        crate::logging::info(&format!(
            "Skipping untrusted project preferred-tools override at {} (trust workspace in [security] config to enable)",
            project_preferred_tools.display()
        ));
    }

    if let Ok(global_preferred_tools) =
        crate::storage::rayu_dir().map(|dir| dir.join("preferred-tools.md"))
        && !(loaded_project
            && same_canonical_path(&project_preferred_tools, &global_preferred_tools))
        && let Some((content, size)) = load_file(
            &global_preferred_tools,
            "Global Preferred Tools (~/.rayu/preferred-tools.md)",
        )
    {
        total_chars += size;
        contents.push(content);
    }

    if contents.is_empty() {
        (None, 0)
    } else {
        (Some(contents.join("\n\n")), total_chars)
    }
}

#[cfg(test)]
#[path = "prompt_tests.rs"]
mod prompt_tests;
