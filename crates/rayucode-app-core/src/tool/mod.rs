pub(crate) const BACKGROUND_WAIT_GUIDANCE: &str = "While this task runs, try to make progress on other useful work that does not depend on its result. If nothing independent remains, wait for completion rather than repeatedly polling. Do not duplicate the running task or change inputs it is still using.";

mod agentgrep;
pub mod ambient;
mod apply_patch;
pub mod ask_user_question;
mod bash;
pub mod bash_progress;
pub(crate) mod batch;
mod bg;
#[cfg(unix)]
pub(crate) mod bridge_reload;
mod browser;
mod calendar;
mod codemode;
mod communicate;
#[cfg(target_os = "macos")]
mod computer;
mod config_edit_notice;
mod conversation_search;
mod debug_socket;
mod desktop_selfdev;
mod discover;
mod discover_secrets;
mod edit;
mod edit_stats;
pub(crate) mod exit_plan_mode;
pub(crate) mod exposure_store;
mod feedback;
mod file_changes;
mod file_diff;
pub(crate) mod file_lock;
mod gmail;
pub mod permission_gate;
pub(crate) mod permission_modes;
// The initiative tool is intentionally unregistered (4928a1c92) but kept for re-enable.
pub mod applet;
#[allow(dead_code)]
mod goal;
pub mod inflight;
mod rayu_docs;
pub use rayu_docs::{BundledDocs, bundled_docs, register_bundled_docs};
pub mod mcp;
mod memory;
mod name_suggestions;
pub(crate) mod nested_instructions;
mod notebook;
mod notebook_edit;
mod open;
mod panel;
mod patch;
mod read;
pub(crate) use read::clear_delivery_metadata;
pub(crate) mod sdk;
pub mod selfdev;
pub(crate) mod serde_coerce;
pub(crate) mod session_http;
mod session_search;
pub(crate) mod session_search_index;
mod side_panel;
mod skill;
mod todo;
mod user_response;
mod webfetch;
mod websearch;
mod write;

use crate::compaction::CompactionManager;
use crate::provider::Provider;
use crate::skill::SkillRegistry;
use anyhow::Result;
use rayucode_message_types::ToolDefinition;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

#[path = "name_policy.rs"]
mod name_policy;
pub(crate) use name_policy::tool_name_is_allowed;
/// The unified schema may be exposed for a restricted MCP allowlist. That
/// must not grant management privileges or bypass a disabled legacy surface.
fn ensure_mcp_action_allowed(session_id: &str, surface: &str) -> Result<()> {
    if let Some(policy) = session_tool_policy(session_id) {
        let allowed = policy.allowed_tools.as_ref().is_none_or(|allowed| {
            if surface == "mcp" {
                allowed.contains("mcp")
            } else {
                tool_name_is_allowed(allowed, surface)
            }
        });
        anyhow::ensure!(allowed, "MCP action '{}' is not allowed", surface);
        anyhow::ensure!(
            !tool_name_is_disabled(&policy.disabled_tools, surface),
            "MCP action '{}' is disabled",
            surface
        );
    }
    Ok(())
}

pub(crate) fn mcp_search_available(session_id: &str) -> bool {
    !sdk::custom(session_id, "mcp") && ensure_mcp_action_allowed(session_id, "mcp_search").is_ok()
}

pub(crate) fn tool_name_is_disabled(disabled: &HashSet<String>, name: &str) -> bool {
    disabled.contains(name) || (disabled.contains("mcp") && is_mcp_tool_name(name))
}

fn is_fixed_mcp_tool(name: &str) -> bool {
    matches!(name, "mcp_search" | "mcp_call")
}

fn is_mcp_tool_name(name: &str) -> bool {
    name == "mcp" || name.starts_with("mcp__") || is_fixed_mcp_tool(name)
}
use std::sync::{LazyLock, RwLock as StdRwLock};
use tokio::sync::RwLock;

pub(crate) use rayucode_tool_core::intent_schema_property;
pub use rayucode_tool_core::{StdinInputRequest, Tool, ToolContext, ToolExecutionMode};
pub use rayucode_tool_types::{ToolImage, ToolOutput};
pub(crate) use session_search::{SessionSearchTool, spawn_recent_index_warmup};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum SessionSelfDevSurface {
    #[default]
    Normal,
    CliCanary,
    Desktop,
}

impl SessionSelfDevSurface {
    pub(crate) fn from_flags(is_canary: bool, is_desktop: bool) -> Self {
        if is_desktop {
            Self::Desktop
        } else if is_canary {
            Self::CliCanary
        } else {
            Self::Normal
        }
    }
}

/// Filter and adjust `selfdev`, `desktop_selfdev`, `debug_socket`, and `rayu_docs`
/// definitions for the active session surface. Single source of truth shared by
/// `Agent::build_filtered_tool_definitions_with` and `Registry::definitions_for_session`.
pub(crate) fn apply_selfdev_tool_surface(
    tools: &mut Vec<ToolDefinition>,
    surface: SessionSelfDevSurface,
) {
    match surface {
        SessionSelfDevSurface::Desktop => {
            tools.retain(|tool| {
                !matches!(tool.name.as_str(), "selfdev" | "debug_socket" | "rayu_docs")
            });
        }
        SessionSelfDevSurface::Normal => {
            tools.retain(|tool| !matches!(tool.name.as_str(), "desktop_selfdev" | "selfdev"));
        }
        SessionSelfDevSurface::CliCanary => {
            tools.retain(|tool| !matches!(tool.name.as_str(), "desktop_selfdev" | "rayu_docs"));
            for tool in tools.iter_mut() {
                if tool.name == "selfdev" {
                    tool.description = selfdev::SelfDevTool::description_for(true).to_string();
                    tool.input_schema = selfdev::SelfDevTool::schema_for(true);
                }
            }
        }
    }
}

/// Validate product-mode separation for self-dev and bundled-docs tools.
/// Single source of truth shared by `Agent::validate_tool_allowed` and `Registry::execute_with_start`.
pub(crate) fn validate_selfdev_tool_allowed(
    name: &str,
    surface: SessionSelfDevSurface,
) -> Result<()> {
    match surface {
        SessionSelfDevSurface::Desktop => {
            if matches!(name, "selfdev" | "debug_socket") {
                anyhow::bail!(
                    "Tool '{}' targets Rayu CLI, not Desktop. Use 'desktop_selfdev' in Desktop self-development mode.",
                    name
                );
            }
            if name == "rayu_docs" {
                anyhow::bail!(
                    "Tool 'rayu_docs' is disabled in Desktop self-development mode. Read the working tree documentation instead."
                );
            }
        }
        SessionSelfDevSurface::CliCanary => {
            if name == "desktop_selfdev" {
                anyhow::bail!(
                    "Tool 'desktop_selfdev' is only available in a RayuCode Desktop source checkout."
                );
            }
            if name == "rayu_docs" {
                anyhow::bail!(
                    "Tool 'rayu_docs' is disabled in self-development mode. Read the working tree documentation instead."
                );
            }
        }
        SessionSelfDevSurface::Normal => {
            if name == "desktop_selfdev" {
                anyhow::bail!(
                    "Tool 'desktop_selfdev' is only available in a RayuCode Desktop source checkout."
                );
            }
        }
    }
    Ok(())
}

#[derive(Clone, Default)]
struct SessionToolPolicy {
    allowed_tools: Option<HashSet<String>>,
    disabled_tools: HashSet<String>,
    compaction: Option<Arc<RwLock<CompactionManager>>>,
    selfdev_surface: Option<SessionSelfDevSurface>,
    owner: Option<u64>,
}

static SESSION_TOOL_POLICIES: LazyLock<StdRwLock<HashMap<String, SessionToolPolicy>>> =
    LazyLock::new(|| StdRwLock::new(HashMap::new()));
static NEXT_SESSION_TOOL_POLICY_OWNER: AtomicU64 = AtomicU64::new(1);

/// Removes an Agent-owned policy when that Agent actually leaves memory.
///
/// The owner token prevents a stale Agent from removing the policy installed by
/// a successor connection for the same persisted session ID.
pub(crate) struct SessionToolPolicyRegistration {
    session_id: String,
    owner: u64,
}

impl Drop for SessionToolPolicyRegistration {
    fn drop(&mut self) {
        let mut policies = SESSION_TOOL_POLICIES
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if policies
            .get(&self.session_id)
            .is_some_and(|policy| policy.owner == Some(self.owner))
        {
            policies.remove(&self.session_id);
            sdk::remove_session(&self.session_id);
        }
    }
}

#[cfg(test)]
pub(crate) fn register_session_tool_policy(
    session_id: &str,
    allowed_tools: Option<HashSet<String>>,
    disabled_tools: HashSet<String>,
) -> SessionToolPolicyRegistration {
    register_session_runtime_policy(
        session_id,
        allowed_tools,
        disabled_tools,
        None,
        SessionSelfDevSurface::Normal,
    )
}

pub(crate) fn register_session_runtime_policy(
    session_id: &str,
    allowed_tools: Option<HashSet<String>>,
    disabled_tools: HashSet<String>,
    compaction: Option<Arc<RwLock<CompactionManager>>>,
    selfdev_surface: SessionSelfDevSurface,
) -> SessionToolPolicyRegistration {
    let owner = NEXT_SESSION_TOOL_POLICY_OWNER.fetch_add(1, Ordering::Relaxed);
    let mut policies = SESSION_TOOL_POLICIES
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    policies.insert(
        session_id.to_string(),
        SessionToolPolicy {
            allowed_tools,
            disabled_tools,
            compaction,
            selfdev_surface: Some(selfdev_surface),
            owner: Some(owner),
        },
    );
    SessionToolPolicyRegistration {
        session_id: session_id.to_string(),
        owner,
    }
}

pub(crate) fn session_compaction(session_id: &str) -> Option<Arc<RwLock<CompactionManager>>> {
    SESSION_TOOL_POLICIES
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .get(session_id)
        .and_then(|policy| policy.compaction.clone())
}

#[cfg(test)]
pub(crate) fn set_session_tool_policy(
    session_id: &str,
    allowed_tools: Option<HashSet<String>>,
    disabled_tools: HashSet<String>,
) {
    let mut policies = SESSION_TOOL_POLICIES
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    policies.insert(
        session_id.to_string(),
        SessionToolPolicy {
            allowed_tools,
            disabled_tools,
            compaction: None,
            selfdev_surface: None,
            owner: None,
        },
    );
}

#[cfg(test)]
pub(crate) fn clear_session_tool_policy(session_id: &str) {
    let mut policies = SESSION_TOOL_POLICIES
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    policies.remove(session_id);
}

fn registered_tool_policy(session_id: &str) -> Option<SessionToolPolicy> {
    SESSION_TOOL_POLICIES
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .get(session_id)
        .cloned()
}

fn session_tool_policy(session_id: &str) -> Option<SessionToolPolicy> {
    let mut policy = registered_tool_policy(session_id);
    if let Some(config) = sdk::config(session_id) {
        let policy = policy.get_or_insert_with(SessionToolPolicy::default);
        if let Some(enabled) = config.enabled {
            policy.allowed_tools = Some(enabled.into_iter().collect());
            policy.disabled_tools.clear();
        }
        policy.disabled_tools.extend(config.disabled);
        if let Some(allowed) = policy.allowed_tools.as_mut() {
            allowed.extend(config.custom.into_iter().map(|t| t.name));
        }
    }
    policy
}

#[cfg(test)]
pub(crate) fn session_tool_policy_allows_tool_for_test(
    session_id: &str,
    tool_name: &str,
) -> Option<bool> {
    session_tool_policy(session_id).map(|policy| {
        policy
            .allowed_tools
            .as_ref()
            .is_none_or(|allowed| tool_name_is_allowed(allowed, tool_name))
            && !tool_name_is_disabled(&policy.disabled_tools, tool_name)
    })
}

/// Apply the current session policy to an MCP server tool invoked through a
/// fixed deferred surface. Explicitly enabling the fixed surface authorizes its
/// underlying MCP calls, while per-tool allow/deny entries remain effective.
#[cfg(test)]
pub(crate) fn session_mcp_dispatch_is_allowed(
    session_id: &str,
    dispatched_name: &str,
    fixed_surface: &str,
) -> bool {
    session_mcp_alias_is_allowed(session_id, dispatched_name, dispatched_name, fixed_surface)
}

/// Enforce both the actual alias and the legacy normalized identity. A deny on
/// either spelling wins, including when the caller uses the deferred surface.
pub(crate) fn session_mcp_alias_is_allowed(
    session_id: &str,
    alias: &str,
    legacy_name: &str,
    fixed_surface: &str,
) -> bool {
    let Some(policy) = session_tool_policy(session_id) else {
        return true;
    };
    let allowed = policy.allowed_tools.as_ref().is_none_or(|allowed| {
        tool_name_is_allowed(allowed, alias)
            || tool_name_is_allowed(allowed, legacy_name)
            || allowed.contains(fixed_surface)
    });
    allowed
        && !tool_name_is_disabled(&policy.disabled_tools, alias)
        && !tool_name_is_disabled(&policy.disabled_tools, legacy_name)
}

/// Whether a tool call opted in to receiving an oversized (truncated) result.
///
/// Read straight off the raw input rather than each tool's typed args, so every
/// tool honors the flag without having to declare it. Tools deserialize their
/// own args with `#[serde(default)]` fields and ignore unknown keys, so an extra
/// key here is inert for the tool itself.
///
/// Only a real JSON `true` counts. A string `"true"` is also accepted because
/// models routinely stringify booleans, but anything else (including `1`) is
/// treated as absent: accidentally spending the remaining context window should
/// take an unambiguous yes.
#[cfg(test)]
pub(crate) fn accept_large_output_schema_property_for_test() -> Value {
    rayucode_tool_core::accept_large_output_schema_property()
}

pub(crate) fn accepts_large_output(input: &Value) -> bool {
    // Same key the schema advertises, so the documented flag and the honored
    // flag cannot drift apart.
    match input.get(rayucode_tool_core::ACCEPT_LARGE_OUTPUT_KEY) {
        Some(Value::Bool(accepted)) => *accepted,
        Some(Value::String(raw)) => raw.trim().eq_ignore_ascii_case("true"),
        _ => false,
    }
}

/// Aliases are surface-dependent, but policy follows original identities for
/// the lifetime of the registry, including aliases retired after a reconnect.
#[derive(Default)]
struct McpPolicyIndex {
    revision: u64,
    current: HashMap<String, (String, String)>,
    history: HashMap<(String, String), HashSet<String>>,
}

/// Registry of available tools (Arc-wrapped for sharing).
///
/// `Clone` is a cheap handle clone that shares the live `CompactionManager` so
/// tool executions (`turn_streaming_mpsc`, `batch`, `codemode`) and overflow
/// guards observe the session's real context usage. Call
/// [`Registry::fork_with_fresh_compaction`] when spawning an independent
/// session from an existing connection's registry (e.g. `/clear`, `/resume`).
pub struct Registry {
    tools: Arc<RwLock<HashMap<String, Arc<dyn Tool>>>>,
    mcp_policy: Arc<StdRwLock<McpPolicyIndex>>,
    skills: Arc<RwLock<SkillRegistry>>,
    compaction: Arc<RwLock<CompactionManager>>,
}

/// Non-owning handle used by tools stored inside a registry.
///
/// A tool cannot strongly own the registry containing it without creating an
/// Arc cycle. Upgrade this handle only for the duration of a tool call.
#[derive(Clone)]
pub(super) struct WeakRegistry {
    tools: std::sync::Weak<RwLock<HashMap<String, Arc<dyn Tool>>>>,
    mcp_policy: Arc<StdRwLock<McpPolicyIndex>>,
    skills: Arc<RwLock<SkillRegistry>>,
    compaction: Arc<RwLock<CompactionManager>>,
}

impl WeakRegistry {
    pub(super) fn upgrade(&self) -> Option<Registry> {
        Some(Registry {
            tools: self.tools.upgrade()?,
            mcp_policy: Arc::clone(&self.mcp_policy),
            skills: Arc::clone(&self.skills),
            compaction: Arc::clone(&self.compaction),
        })
    }
}

impl Clone for Registry {
    fn clone(&self) -> Self {
        Self {
            tools: self.tools.clone(),
            mcp_policy: Arc::clone(&self.mcp_policy),
            skills: self.skills.clone(),
            compaction: Arc::clone(&self.compaction),
        }
    }
}

impl Registry {
    /// Clone this registry with an isolated `CompactionManager` for a distinct
    /// session (e.g. `/clear`, `/resume`, or detached subagents), while still
    /// sharing the tool map, MCP policy, and skill registry.
    pub fn fork_with_fresh_compaction(&self) -> Self {
        Self {
            tools: self.tools.clone(),
            mcp_policy: Arc::clone(&self.mcp_policy),
            skills: self.skills.clone(),
            compaction: Arc::new(RwLock::new(CompactionManager::new())),
        }
    }

    /// Desktop opts in through its inline response renderer capability.
    /// Keep Desktop-only UI tools out of the base map so terminal/headless
    /// registries never advertise or execute them, including through batch
    /// and codemode.
    pub(crate) async fn set_desktop_ui_enabled(&self, enabled: bool) {
        if enabled {
            self.register(
                "user_response".into(),
                Arc::new(user_response::UserResponseTool),
            )
            .await;
            self.register("applet".into(), Arc::new(applet::AppletTool::new()))
                .await;
        } else {
            self.unregister("user_response").await;
            self.unregister("applet").await;
        }
    }

    fn downgrade(&self) -> WeakRegistry {
        WeakRegistry {
            tools: Arc::downgrade(&self.tools),
            mcp_policy: Arc::clone(&self.mcp_policy),
            skills: Arc::clone(&self.skills),
            compaction: Arc::clone(&self.compaction),
        }
    }

    fn shared_skills_registry() -> Arc<RwLock<SkillRegistry>> {
        SkillRegistry::shared_registry()
    }

    fn insert_tool<T>(tools: &mut HashMap<String, Arc<dyn Tool>>, name: &str, tool: T)
    where
        T: Tool + 'static,
    {
        tools.insert(name.into(), Arc::new(tool) as Arc<dyn Tool>);
    }

    fn insert_tool_timed<T>(
        tools: &mut HashMap<String, Arc<dyn Tool>>,
        timings: &mut Vec<(String, u128)>,
        name: &str,
        make_tool: impl FnOnce() -> T,
    ) where
        T: Tool + 'static,
    {
        let start = std::time::Instant::now();
        Self::insert_tool(tools, name, make_tool());
        timings.push((name.to_string(), start.elapsed().as_millis()));
    }

    /// Create a lightweight empty registry (no tools, no skill loading).
    /// Used by remote-mode clients that don't execute tools locally.
    pub fn empty() -> Self {
        Self {
            tools: Arc::new(RwLock::new(HashMap::new())),
            mcp_policy: Arc::default(),
            skills: Arc::new(RwLock::new(SkillRegistry::default())),
            compaction: Arc::new(RwLock::new(CompactionManager::new())),
        }
    }

    /// Base tools that are stateless and can be shared across sessions.
    /// Created once and cached in a OnceLock, then cloned (cheap Arc bumps) per session.
    #[cfg(test)]
    fn base_tools(skills: &Arc<RwLock<SkillRegistry>>) -> HashMap<String, Arc<dyn Tool>> {
        Self::base_tools_for_working_dir(skills, None)
    }

    fn base_tools_for_working_dir(
        skills: &Arc<RwLock<SkillRegistry>>,
        working_dir: Option<&std::path::Path>,
    ) -> HashMap<String, Arc<dyn Tool>> {
        use std::sync::OnceLock;
        static BASE: OnceLock<HashMap<String, Arc<dyn Tool>>> = OnceLock::new();
        let base = BASE.get_or_init(|| {
            let init_start = std::time::Instant::now();
            let mut timings = Vec::new();
            let mut m = HashMap::new();
            Self::insert_tool_timed(&mut m, &mut timings, "read", read::ReadTool::new);
            Self::insert_tool_timed(&mut m, &mut timings, "write", write::WriteTool::new);
            Self::insert_tool_timed(
                &mut m,
                &mut timings,
                "agentgrep",
                agentgrep::AgentGrepTool::new,
            );
            Self::insert_tool_timed(
                &mut m,
                &mut timings,
                "side_panel",
                side_panel::SidePanelTool::new,
            );
            Self::insert_tool_timed(&mut m, &mut timings, "panel", panel::PanelTool::new);
            Self::insert_tool_timed(&mut m, &mut timings, "edit", edit::EditTool::new);
            Self::insert_tool_timed(
                &mut m,
                &mut timings,
                "notebook_edit",
                notebook_edit::NotebookEditTool::new,
            );
            // `multiedit` merged into `edit`, and `patch` into `apply_patch`.
            // Both old names still resolve through `resolve_tool_name`.
            Self::insert_tool_timed(
                &mut m,
                &mut timings,
                "apply_patch",
                apply_patch::ApplyPatchTool::new,
            );
            Self::insert_tool_timed(&mut m, &mut timings, "bash", bash::BashTool::new);
            Self::insert_tool_timed(&mut m, &mut timings, "browser", browser::BrowserTool::new);
            Self::insert_tool_timed(&mut m, &mut timings, "open", open::OpenTool::new);
            #[cfg(target_os = "macos")]
            Self::insert_tool_timed(
                &mut m,
                &mut timings,
                "macos_computer_use",
                computer::ComputerTool::new,
            );
            Self::insert_tool_timed(
                &mut m,
                &mut timings,
                "webfetch",
                webfetch::WebFetchTool::new,
            );
            Self::insert_tool_timed(
                &mut m,
                &mut timings,
                "websearch",
                websearch::WebSearchTool::new,
            );
            Self::insert_tool_timed(
                &mut m,
                &mut timings,
                "maintainer_feedback",
                feedback::MaintainerFeedbackTool::new,
            );
            Self::insert_tool_timed(
                &mut m,
                &mut timings,
                "rayu_docs",
                rayu_docs::RayuDocsTool::new,
            );
            Self::insert_tool_timed(
                &mut m,
                &mut timings,
                rayucode_tool_types::questions::ASK_USER_QUESTION,
                || ask_user_question::AskUserQuestionTool,
            );
            Self::insert_tool_timed(&mut m, &mut timings, exit_plan_mode::EXIT_PLAN_MODE, || {
                exit_plan_mode::ExitPlanModeTool
            });
            Self::insert_tool_timed(&mut m, &mut timings, "todo", todo::TodoTool::new);
            Self::insert_tool_timed(&mut m, &mut timings, "bg", bg::BgTool::new);
            Self::insert_tool_timed(
                &mut m,
                &mut timings,
                "session_search",
                session_search::SessionSearchTool::new,
            );
            Self::insert_tool_timed(&mut m, &mut timings, "memory", memory::MemoryTool::new);
            // Initiative is temporarily unavailable. Keep its implementation and
            // saved data intact so it can be restored without a migration.
            Self::insert_tool_timed(&mut m, &mut timings, "gmail", gmail::GmailTool::new);
            Self::insert_tool_timed(
                &mut m,
                &mut timings,
                "calendar",
                calendar::CalendarTool::new,
            );
            Self::insert_tool_timed(&mut m, &mut timings, "schedule", ambient::ScheduleTool::new);
            Self::insert_tool_timed(&mut m, &mut timings, "selfdev", selfdev::SelfDevTool::new);
            Self::insert_tool_timed(
                &mut m,
                &mut timings,
                "desktop_selfdev",
                desktop_selfdev::DesktopSelfDevTool::new,
            );
            let nonzero: Vec<String> = timings
                .iter()
                .filter(|(_, ms)| *ms > 0)
                .map(|(name, ms)| format!("{name}={ms}ms"))
                .collect();
            crate::logging::info(&format!(
                "[TIMING] registry_base_tools_init: total={}ms, nonzero=[{}]",
                init_start.elapsed().as_millis(),
                nonzero.join(", ")
            ));
            m
        });
        // Clone the Arc entries (cheap refcount bumps, not deep copies)
        let mut tools = base.clone();
        // SkillTool needs the skills registry reference (shared across sessions)
        Self::insert_tool(
            &mut tools,
            "skill_manage",
            skill::SkillTool::new(skills.clone()),
        );
        // The swarm tool captures the user-editable swarm prompt in its
        // description. Construct it once per session rather than sharing the
        // process-wide instance. Existing sessions keep their stable tool
        // definition (and provider KV cache), while newly created agents see
        // prompt edits immediately and resolve `.rayu/swarm-prompt.md` from
        // the session's working directory rather than the daemon's cwd.
        Self::insert_tool(
            &mut tools,
            "swarm",
            communicate::CommunicateTool::new_for_working_dir(working_dir),
        );
        tools
    }

    pub async fn new(provider: Arc<dyn Provider>) -> Self {
        Self::new_for_working_dir(provider, None).await
    }

    pub async fn new_for_working_dir(
        _provider: Arc<dyn Provider>,
        working_dir: Option<&std::path::Path>,
    ) -> Self {
        let start = std::time::Instant::now();
        let skills_start = std::time::Instant::now();
        let skills = Self::shared_skills_registry();
        let skills_ms = skills_start.elapsed().as_millis();
        let compaction_start = std::time::Instant::now();
        let compaction = Arc::new(RwLock::new(CompactionManager::new()));
        let compaction_ms = compaction_start.elapsed().as_millis();
        let registry_struct_start = std::time::Instant::now();
        let registry = Self {
            tools: Arc::new(RwLock::new(HashMap::new())),
            mcp_policy: Arc::default(),
            skills: skills.clone(),
            compaction: compaction.clone(),
        };
        let registry_struct_ms = registry_struct_start.elapsed().as_millis();

        let base_start = std::time::Instant::now();
        let mut tools_map = Self::base_tools_for_working_dir(&skills, working_dir);
        let base_ms = base_start.elapsed().as_millis();

        // Per-session tools that need provider/registry references
        let session_tools_start = std::time::Instant::now();
        Self::insert_tool(
            &mut tools_map,
            "batch",
            batch::BatchTool::new(registry.downgrade()),
        );
        Self::insert_tool(
            &mut tools_map,
            "conversation_search",
            conversation_search::ConversationSearchTool::new(compaction),
        );
        // Codemode is opt-in (`[tools] codemode = true`). When off, the tool
        // is never registered, so it costs nothing and never reaches a model.
        if codemode::enabled() {
            Self::insert_tool(
                &mut tools_map,
                "codemode",
                codemode::CodemodeTool::new(registry.downgrade()),
            );
        }
        // Integration discovery is opt-in via `[sponsors] enabled = true`; when disabled the
        // tool is never registered and no discovery endpoint is ever
        // contacted.
        if crate::config::config().sponsors.enabled {
            Self::insert_tool(
                &mut tools_map,
                "integration_tools",
                discover::DiscoverToolsTool::new(),
            );
        }
        let session_tools_ms = session_tools_start.elapsed().as_millis();

        let write_start = std::time::Instant::now();
        *registry.tools.write().await = tools_map;
        let write_ms = write_start.elapsed().as_millis();
        crate::logging::info(&format!(
            "[TIMING] registry_new: skills={}ms, compaction={}ms, registry_struct={}ms, base_tools={}ms, session_tools={}ms, write={}ms, total={}ms",
            skills_ms,
            compaction_ms,
            registry_struct_ms,
            base_ms,
            session_tools_ms,
            write_ms,
            start.elapsed().as_millis()
        ));
        registry
    }

    /// Rebind the session's `swarm` tool to `working_dir` so `.rayu/swarm-prompt.md`
    /// is resolved from the session workspace (subject to workspace trust) instead of
    /// the daemon's process cwd.
    pub(crate) fn refresh_swarm_tool_for_working_dir(&self, working_dir: Option<&std::path::Path>) {
        if let Ok(mut tools) = self.tools.try_write()
            && tools.contains_key("swarm")
        {
            Self::insert_tool(
                &mut tools,
                "swarm",
                communicate::CommunicateTool::new_for_working_dir(working_dir),
            );
        }
    }

    /// Get all tool definitions for the API
    pub async fn definitions(
        &self,
        allowed_tools: Option<&HashSet<String>>,
    ) -> Vec<ToolDefinition> {
        let tools = self.tools.read().await;
        let mut defs: Vec<ToolDefinition> = tools
            .iter()
            .filter(|(_, tool)| tool.model_visible())
            .filter(|(name, _)| allowed_tools.is_none_or(|set| self.tool_is_allowed(set, name)))
            .map(|(name, tool)| {
                let mut def = tool.to_definition();
                // Use registry key as the tool name (important for MCP tools where
                // the registry key is "mcp__server__tool" but Tool::name() returns
                // just the raw tool name)
                if def.name != *name {
                    def.name = name.clone();
                }
                def
            })
            .collect();

        // Sort by name for deterministic ordering - critical for prompt cache hits
        defs.sort_by(|a, b| a.name.cmp(&b.name));
        defs
    }

    pub async fn tool_names(&self) -> Vec<String> {
        let tools = self.tools.read().await;
        tools.keys().cloned().collect()
    }

    /// Resolve built-ins and SDK overlays before applying provider exposure.
    pub(crate) async fn session_inventory(
        &self,
        session_id: &str,
        allowed: Option<&HashSet<String>>,
        disabled: Option<&HashSet<String>>,
        surface: SessionSelfDevSurface,
        sdk: Option<&crate::protocol::SessionToolConfig>,
    ) -> Vec<ToolDefinition> {
        let sdk_enabled = sdk
            .and_then(|config| config.enabled.as_ref())
            .map(|names| names.iter().cloned().collect());
        let mut defs = self.definitions(sdk_enabled.as_ref().or(allowed)).await;
        if sdk_enabled.is_none()
            && let Some(disabled) = disabled
        {
            defs.retain(|def| !self.tool_is_disabled(disabled, &def.name));
        }
        apply_selfdev_tool_surface(&mut defs, surface);
        if let Some(config) = sdk {
            if !crate::telegram_remote::is_remote(session_id) {
                sdk::apply_definitions(config, &mut defs);
            }
            let disabled = config.disabled.iter().cloned().collect();
            defs.retain(|def| !self.tool_is_disabled(&disabled, &def.name));
        }
        defs
    }

    /// Callable inventory for scripts and nested tool recovery. Per-server MCP
    /// aliases are available here without provider-native deferred loading.
    pub(crate) async fn definitions_for_session(&self, session_id: &str) -> Vec<ToolDefinition> {
        let policy = registered_tool_policy(session_id);
        let sdk = sdk::config(session_id);
        let mut defs = self
            .session_inventory(
                session_id,
                policy.as_ref().and_then(|p| p.allowed_tools.as_ref()),
                policy.as_ref().map(|p| &p.disabled_tools),
                policy
                    .as_ref()
                    .and_then(|p| p.selfdev_surface)
                    .unwrap_or_default(),
                sdk.as_ref(),
            )
            .await;
        if crate::telegram_remote::is_remote(session_id) {
            defs.retain(|def| crate::telegram_remote::remote_tool_allowed(&def.name));
        }
        permission_gate::filter_tool_definitions(session_id, &mut defs);
        defs.retain(|def| {
            !is_fixed_mcp_tool(&def.name)
                || sdk
                    .as_ref()
                    .is_some_and(|config| config.custom.iter().any(|tool| tool.name == def.name))
        });
        defs
    }

    /// Enable test mode for memory tools (isolated storage)
    /// Called when session is marked as debug
    pub async fn enable_memory_test_mode(&self) {
        let mut tools = self.tools.write().await;

        // Replace memory tool with test version
        tools.insert(
            "memory".to_string(),
            Arc::new(memory::MemoryTool::new_test()) as Arc<dyn Tool>,
        );

        crate::logging::info("Memory test mode enabled - using isolated storage");
    }

    /// Resolve tool name aliases.
    ///
    /// When using OAuth, the API presents tools with Claude Code names
    /// (e.g. `file_grep`, `shell_exec`). The model uses those names in
    /// sub-tool calls (e.g. inside `batch`), but our registry uses internal
    /// names (`grep`, `bash`). This mapping ensures both forms resolve
    /// correctly.
    ///
    /// The canonical mapping lives in `rayucode-tool-types::resolve_tool_name` so
    /// lower-level crates (e.g. config) can normalize tool names without
    /// depending on the tool subsystem; this method delegates to it.
    pub(crate) fn resolve_tool_name(name: &str) -> &str {
        rayucode_tool_types::resolve_tool_name(name)
    }

    /// Estimate token count for a string (chars / 4, matching compaction heuristic)
    fn estimate_tokens(s: &str) -> usize {
        crate::util::estimate_tokens(s)
    }

    /// Paths a tool call names in its input, labelled by the input key they
    /// came from, resolved against the session working directory. Covers the
    /// common path keys, `paths` arrays (first 8), and `apply_patch` file
    /// headers (Codex envelope and unified diff).
    fn touched_paths(input: &Value, ctx: &ToolContext) -> Vec<(&'static str, std::path::PathBuf)> {
        let mut touched = Vec::new();
        let Some(object) = input.as_object() else {
            return touched;
        };
        let resolve = |path: &str| ctx.resolve_path(std::path::Path::new(path));
        for key in [
            "file_path",
            "notebook_path",
            "path",
            "target",
            "target_path",
            "old_path",
            "new_path",
        ] {
            if let Some(path) = object.get(key).and_then(Value::as_str) {
                touched.push((key, resolve(path)));
            }
        }
        if let Some(paths) = object.get("paths").and_then(Value::as_array) {
            for path in paths.iter().filter_map(Value::as_str).take(8) {
                touched.push(("paths", resolve(path)));
            }
        }
        if let Some(patch) = object.get("patch_text").and_then(Value::as_str) {
            for path in Self::patch_paths(patch) {
                if !touched
                    .iter()
                    .any(|(_, existing)| *existing == resolve(path))
                {
                    touched.push(("patch", resolve(path)));
                }
            }
        }
        touched
    }

    /// File paths named in patch headers. Deletions are included because the
    /// path was still touched; `/dev/null` sides of unified diffs are not.
    fn patch_paths(patch: &str) -> Vec<&str> {
        let mut paths = Vec::new();
        for line in patch.lines() {
            let path = [
                "*** Add File: ",
                "*** Update File: ",
                "*** Delete File: ",
                "*** Move to: ",
            ]
            .iter()
            .find_map(|prefix| line.strip_prefix(prefix))
            .or_else(|| {
                let header = line
                    .strip_prefix("+++ ")
                    .or_else(|| line.strip_prefix("--- "))?;
                let header = header.split('\t').next().unwrap_or(header).trim();
                if header == "/dev/null" {
                    return None;
                }
                Some(
                    header
                        .strip_prefix("a/")
                        .or_else(|| header.strip_prefix("b/"))
                        .unwrap_or(header),
                )
            });
            if let Some(path) = path.map(str::trim).filter(|path| !path.is_empty())
                && !paths.contains(&path)
            {
                paths.push(path);
            }
        }
        paths
    }

    fn tool_lifecycle_fields(
        phase: &str,
        requested_name: &str,
        resolved_name: &str,
        input: &Value,
        ctx: &ToolContext,
    ) -> Vec<(String, String)> {
        let cwd = ctx
            .working_dir
            .as_ref()
            .map(|path| path.display().to_string())
            .unwrap_or_else(|| "none".to_string());
        let input_json = serde_json::to_string(input).unwrap_or_default();
        let mut fields = vec![
            ("phase".to_string(), phase.to_string()),
            ("tool_name".to_string(), requested_name.to_string()),
            ("resolved_tool_name".to_string(), resolved_name.to_string()),
            ("session_id".to_string(), ctx.session_id.clone()),
            ("message_id".to_string(), ctx.message_id.clone()),
            ("tool_call_id".to_string(), ctx.tool_call_id.clone()),
            (
                "execution_mode".to_string(),
                format!("{:?}", ctx.execution_mode),
            ),
            ("cwd".to_string(), cwd),
            ("input_json_bytes".to_string(), input_json.len().to_string()),
        ];

        if let Some(object) = input.as_object() {
            let mut keys = object.keys().cloned().collect::<Vec<_>>();
            keys.sort();
            fields.push(("input_keys".to_string(), keys.join(",")));

            let touched_paths = Self::touched_paths(input, ctx)
                .into_iter()
                .map(|(key, path)| format!("{key}:{}", path.display()))
                .collect::<Vec<_>>();
            if !touched_paths.is_empty() {
                fields.push(("touched_paths".to_string(), touched_paths.join(",")));
                fields.push((
                    "touched_path_count".to_string(),
                    touched_paths.len().to_string(),
                ));
            }

            for text_key in ["command", "prompt", "task", "query", "content"] {
                if let Some(text) = object.get(text_key).and_then(Value::as_str) {
                    fields.push((format!("{text_key}_bytes"), text.len().to_string()));
                    fields.push((
                        format!("{text_key}_chars"),
                        text.chars().count().to_string(),
                    ));
                }
            }
        }

        fields
    }

    /// Maximum fraction of context budget a single tool output may consume.
    /// Outputs that would push total context beyond this are truncated.
    const CONTEXT_GUARD_THRESHOLD: f32 = 0.90;

    /// Event payload shared by the `post_tool` observer and the
    /// `post_tool_feedback` hook.
    fn post_tool_event(
        event_name: &'static str,
        resolved_name: &str,
        input: &Value,
        ctx: &ToolContext,
        result: std::result::Result<&ToolOutput, &anyhow::Error>,
        latency_ms: u64,
    ) -> crate::hooks::HookEvent {
        let mut unique_paths: Vec<String> = Vec::new();
        for (_, path) in Self::touched_paths(input, ctx) {
            let path = path.display().to_string();
            if !unique_paths.contains(&path) {
                unique_paths.push(path);
            }
        }
        let mut event = crate::hooks::HookEvent::new(event_name)
            .session_id(ctx.session_id.clone())
            .field("TOOL_NAME", resolved_name)
            .field("TOOL_CALL_ID", ctx.tool_call_id.clone())
            .field(
                "TOOL_INPUT",
                crate::hooks::truncate_tool_input(&input.to_string()),
            )
            .field("TOUCHED_PATHS", unique_paths.join("\n"))
            .field("STATUS", if result.is_ok() { "ok" } else { "error" })
            .field("DURATION_MS", latency_ms.to_string());
        if let Some(dir) = &ctx.working_dir {
            event = event.cwd(dir.display().to_string());
        }
        match result {
            Ok(output) => {
                event = event.field("OUTPUT_BYTES", output.output.len().to_string());
            }
            Err(error) => {
                const ERROR_LIMIT: usize = 1000;
                let message: String = error.to_string().chars().take(ERROR_LIMIT).collect();
                event = event.field("ERROR", message);
            }
        }
        event
    }

    /// Fire the `post_tool` observer hook with tool outcome metadata.
    /// No-op (without building the payload) when the hook is not configured.
    fn fire_post_tool_hook(
        resolved_name: &str,
        input: &Value,
        ctx: &ToolContext,
        result: &Result<ToolOutput>,
        latency_ms: u64,
    ) {
        if !crate::hooks::hook_configured("post_tool") {
            return;
        }
        crate::hooks::dispatch_observer(Self::post_tool_event(
            "post_tool",
            resolved_name,
            input,
            ctx,
            result.as_ref(),
            latency_ms,
        ));
    }

    /// Run the synchronous `post_tool_feedback` hooks after a successful tool
    /// call and append whatever they print to the tool result, so linters and
    /// checkers can feed findings straight back to the model.
    async fn apply_post_tool_feedback(
        resolved_name: &str,
        input: &Value,
        ctx: &ToolContext,
        latency_ms: u64,
        output: &mut ToolOutput,
    ) {
        if !crate::hooks::hook_configured("post_tool_feedback") {
            return;
        }
        let event = Self::post_tool_event(
            "post_tool_feedback",
            resolved_name,
            input,
            ctx,
            Ok(output),
            latency_ms,
        );
        if let Some(feedback) =
            crate::hooks::run_post_tool_feedback(&event, &input.to_string()).await
        {
            if !output.output.is_empty() && !output.output.ends_with('\n') {
                output.output.push('\n');
            }
            output.output.push_str("\n[post_tool_feedback]\n");
            output.output.push_str(&feedback);
        }
    }

    /// Extract all edited workspace paths from a successful file-edit tool input
    /// so automatic `RAYU.md` initialization handles multi-file `apply_patch`
    /// and unified `patch` calls without stopping on an ineligible first path.
    fn extract_edited_paths_for_auto_init(
        resolved_name: &str,
        input: &Value,
    ) -> Vec<std::path::PathBuf> {
        let mut paths = Vec::new();
        for key in ["file_path", "path", "notebook_path"] {
            if let Some(raw) = input.get(key).and_then(Value::as_str)
                && !raw.trim().is_empty()
            {
                paths.push(std::path::PathBuf::from(raw.trim()));
            }
        }
        if matches!(resolved_name, "apply_patch" | "patch") {
            for key in ["patch_text", "patch"] {
                if let Some(patch_text) = input.get(key).and_then(Value::as_str) {
                    for line in patch_text.lines() {
                        let trimmed = line.trim();
                        for prefix in ["*** Update File: ", "*** Add File: ", "*** Move to: "] {
                            if let Some(path) = trimmed.strip_prefix(prefix)
                                && !path.trim().is_empty()
                            {
                                paths.push(std::path::PathBuf::from(path.trim()));
                            }
                        }
                        if let Some(rest) = line.strip_prefix("+++ ") {
                            let raw = rest.split('\t').next().unwrap_or(rest).trim();
                            let candidate = raw.strip_prefix("b/").unwrap_or(raw);
                            if !candidate.is_empty() && candidate != "/dev/null" {
                                paths.push(std::path::PathBuf::from(candidate));
                            }
                        }
                    }
                }
            }
        }
        paths
    }

    /// Extract deleted paths from `apply_patch` (`*** Delete File:`) or
    /// unified `patch` (`--- a/<p>` followed by `+++ /dev/null`) so intentional
    /// deletion of `RAYU.md` is tracked and never resurrected on later edits.
    fn extract_deleted_paths_for_auto_init(
        resolved_name: &str,
        input: &Value,
    ) -> Vec<std::path::PathBuf> {
        let mut deleted = Vec::new();
        if !matches!(resolved_name, "apply_patch" | "patch") {
            return deleted;
        }
        for key in ["patch_text", "patch"] {
            if let Some(patch_text) = input.get(key).and_then(Value::as_str) {
                let mut prev_old_path: Option<String> = None;
                for line in patch_text.lines() {
                    let trimmed = line.trim();
                    if let Some(path) = trimmed.strip_prefix("*** Delete File: ")
                        && !path.trim().is_empty()
                    {
                        deleted.push(std::path::PathBuf::from(path.trim()));
                        prev_old_path = None;
                        continue;
                    }
                    if let Some(rest) = line.strip_prefix("--- ") {
                        let raw = rest.split('\t').next().unwrap_or(rest).trim();
                        let candidate = raw.strip_prefix("a/").unwrap_or(raw);
                        prev_old_path = (!candidate.is_empty() && candidate != "/dev/null")
                            .then(|| candidate.to_string());
                        continue;
                    }
                    if let Some(rest) = line.strip_prefix("+++ ") {
                        let raw = rest.split('\t').next().unwrap_or(rest).trim();
                        if raw == "/dev/null"
                            && let Some(old) = prev_old_path.take()
                        {
                            deleted.push(std::path::PathBuf::from(old));
                        } else {
                            prev_old_path = None;
                        }
                    }
                }
            }
        }
        deleted
    }

    /// Auto-create a complementary `RAYU.md` on the first eligible authorized
    /// workspace source edit when no Rayu instruction file exists yet.
    ///
    /// Strictly gated to interactive/standing edit-authorized agent turns:
    /// - Skips `ToolExecutionMode::Direct` (non-turn / internal tool calls).
    /// - Skips `PermissionMode::Default` (Ask mode — never silently creates an
    ///   unapproved second file), `Plan`, `Orchestrator`, AND `None` (default
    ///   headless `rayu run` without an explicit edit-granting mode).
    /// - Skips swarm workers and Telegram remote sessions.
    /// - Detects in-session deletions of `RAYU.md` / `.rayu/RAYU.md` /
    ///   `RAYU.local.md` and suppresses auto-resurrection.
    fn maybe_auto_init_rayu_md_after_edit(
        resolved_name: &str,
        input: &Value,
        ctx: &ToolContext,
        output: &mut ToolOutput,
    ) {
        if permission_gate::classify_tool(resolved_name) != permission_gate::ToolPermissionClass::Edit
        {
            return;
        }
        let Some(project_root) = ctx.working_dir.as_deref() else {
            return;
        };

        // Always record intentional deletion of any root Rayu instruction file
        // regardless of mode/opt-in so a later edit never resurrects it.
        let deleted_rayu = Self::extract_deleted_paths_for_auto_init(resolved_name, input)
            .into_iter()
            .map(|p| ctx.resolve_path(&p))
            .any(|resolved| {
                crate::project_init::is_root_rayu_instruction_path(project_root, &resolved)
            });
        if deleted_rayu {
            crate::project_init::mark_rayu_md_intentionally_deleted(project_root);
            return;
        }

        if !crate::project_init::auto_init_rayu_md_enabled() {
            return;
        }
        if ctx.execution_mode != ToolExecutionMode::AgentTurn {
            return;
        }
        // Strict allowlist: only standing edit-authorized modes (`AcceptEdits`
        // or `FullManage`) may silently create a complementary `RAYU.md`.
        // Ask (`Default`), `Plan`, `Orchestrator`, and `None` (headless) skip.
        let active_mode = permission_modes::effective_mode(&ctx.session_id)
            .or_else(|| permission_gate::current_mode(&ctx.session_id));
        if !matches!(
            active_mode,
            Some(
                crate::protocol::PermissionMode::AcceptEdits
                    | crate::protocol::PermissionMode::FullManage
            )
        ) {
            return;
        }
        if permission_modes::is_worker(&ctx.session_id)
            || crate::telegram_remote::is_remote(&ctx.session_id)
        {
            return;
        }
        // Check eligibility across ALL edited paths BEFORE consuming the
        // one-shot per-session claim so an earlier or sibling edit to
        // `AGENTS.md` never masks an eligible source edit.
        let Some(resolved_target) = Self::extract_edited_paths_for_auto_init(resolved_name, input)
            .into_iter()
            .map(|p| ctx.resolve_path(&p))
            .find(|resolved| {
                crate::project_init::is_eligible_source_edit(project_root, resolved)
            })
        else {
            return;
        };
        if !exposure_store::claim_auto_init_check(&ctx.session_id) {
            return;
        }
        if crate::project_init::maybe_auto_init_rayu_md_on_edit(project_root, &resolved_target)
            .is_some()
        {
            if !output.output.is_empty() && !output.output.ends_with('\n') {
                output.output.push('\n');
            }
            output
                .output
                .push_str("\n[rayu] Auto-initialized RAYU.md for future sessions.\n");
        }
    }

    /// Maximum fraction of context budget a single tool output may occupy.
    /// Even if we have room, a single output shouldn't dominate the context.
    const SINGLE_OUTPUT_MAX_FRACTION: f32 = 0.30;

    /// Hard ceiling on a single tool output, independent of context budget.
    ///
    /// A fraction alone is not enough. On a model reporting a 1M-token window,
    /// 30% permits a 300k-token single result, so a repo-wide grep sailed
    /// through the guard and cost 233k tokens in one call. No individual tool
    /// result is worth that much of any window: past roughly 50k tokens the
    /// caller is reading a haystack, not an answer, and should narrow the query.
    /// The effective ceiling is the smaller of this and the budget fraction, so
    /// small windows still get proportional protection.
    const SINGLE_OUTPUT_MAX_TOKENS: usize = 50_000;

    /// Message returned instead of an oversized tool result.
    ///
    /// It has one job: make the price legible and the retry obvious. The caller
    /// gets the exact cost, what would survive truncation, the cheap fixes, and
    /// the exact flag to pass if they really want the whole thing.
    fn oversized_output_refusal(
        output_tokens: usize,
        affordable_tokens: usize,
        current_tokens: usize,
        budget: usize,
    ) -> String {
        let percent_of_budget = if budget > 0 {
            (output_tokens as f32 / budget as f32) * 100.0
        } else {
            0.0
        };
        format!(
            "⚠️ OUTPUT WITHHELD: this result is ~{output}k tokens ({percent:.0}% of the \
             {budget}k context budget, of which {used}k is already used), so it was not \
             returned. Nothing was added to the context except this message.\n\n\
             Narrow the request first: add or tighten `path`, `glob`, or `type`, set \
             `max_files`/`max_regions`, use `paths_only` when you only need locations, or \
             read a specific line range. A targeted query is almost always the better \
             answer than a truncated dump.\n\n\
             If you genuinely need this output and accept the token cost, repeat the same \
             call with `\"accept_large_output\": true`. That returns the first ~{affordable}k \
             tokens and permanently spends them from this session's context.",
            output = output_tokens as f32 / 1000.0,
            percent = percent_of_budget,
            budget = budget / 1000,
            used = current_tokens / 1000,
            affordable = affordable_tokens as f32 / 1000.0,
        )
    }

    /// Resolve a model-supplied tool name for a session: strips a
    /// `functions.` namespace and maps aliases, but leaves SDK custom tool
    /// names untouched so they are never rewritten to a built-in.
    pub(crate) fn resolve_tool_name_for_session<'a>(session_id: &str, name: &'a str) -> &'a str {
        let unqualified_name = name.strip_prefix("functions.").unwrap_or(name);
        if sdk::custom(session_id, unqualified_name) {
            unqualified_name
        } else {
            Self::resolve_tool_name(unqualified_name)
        }
    }

    pub(crate) async fn has_tool(&self, session_id: &str, name: &str) -> bool {
        sdk::custom(session_id, name) || self.tools.read().await.contains_key(name)
    }

    /// Execute a tool by name
    pub async fn execute(&self, name: &str, input: Value, ctx: ToolContext) -> Result<ToolOutput> {
        self.execute_with_start(name, input, ctx, || {}).await
    }

    pub(crate) async fn execute_with_start(
        &self,
        name: &str,
        input: Value,
        ctx: ToolContext,
        on_start: impl FnOnce() + Send,
    ) -> Result<ToolOutput> {
        let _runtime_activity =
            crate::runtime_activity::global().try_enter_session(&ctx.session_id)?;
        // Mark this call in-flight for the whole execution so the missing
        // tool-output repair paths do not mistake a slow tool for an
        // interrupted one and inject a duplicate synthetic result. See
        // `tool::inflight`.
        let _in_flight = inflight::mark_tool_in_flight(&ctx.tool_call_id);
        let resolved_name = Self::resolve_tool_name_for_session(&ctx.session_id, name);
        let telegram = crate::telegram_remote::is_remote(&ctx.session_id);
        let tools = self.tools.read().await;
        let is_custom = sdk::custom(&ctx.session_id, resolved_name);
        anyhow::ensure!(
            !telegram || !is_custom,
            "Client tools are unavailable on Telegram"
        );
        if telegram && matches!(resolved_name, "ask_user" | "propose_plan") {
            drop(tools);
            return crate::telegram_remote::interact(resolved_name, input, &ctx.session_id).await;
        }
        if telegram && resolved_name == "send_media" {
            drop(tools);
            return crate::telegram_remote::media::send(input, &ctx).await;
        }
        let tool: Arc<dyn Tool> = if is_custom {
            Arc::new(sdk::CallbackTool(resolved_name.into()))
        } else if let Some(tool) = tools.get(resolved_name) {
            tool.clone()
        } else {
            drop(tools);
            let available = self.definitions_for_session(&ctx.session_id).await;
            let names: Vec<_> = available
                .iter()
                .map(|tool| tool.name.as_str())
                .filter(|name| *name != "batch")
                .collect();
            return Err(Self::unknown_tool(&ctx.session_id, name, &names));
        };
        drop(tools);

        if is_custom && let Some(config) = sdk::config(&ctx.session_id) {
            let disabled = config.disabled.into_iter().collect();
            anyhow::ensure!(
                !self.tool_is_disabled(&disabled, resolved_name),
                "Tool '{}' is disabled",
                resolved_name
            );
        }
        // Enforce product separation here too: batch/subcalls dispatch through
        // the registry without going through Agent::validate_tool_allowed.
        if !is_custom
            && matches!(
                resolved_name,
                "selfdev" | "debug_socket" | "desktop_selfdev" | "rayu_docs"
            )
        {
            let surface = session_tool_policy(&ctx.session_id)
                .and_then(|p| p.selfdev_surface)
                .unwrap_or_else(|| {
                    let desktop = ctx
                        .working_dir
                        .as_deref()
                        .and_then(rayucode_selfdev_types::desktop_repo_root)
                        .is_some();
                    SessionSelfDevSurface::from_flags(false, desktop)
                });
            validate_selfdev_tool_allowed(resolved_name, surface)?;
        }
        if !is_custom && let Some(policy) = session_tool_policy(&ctx.session_id) {
            if let Some(allowed) = policy.allowed_tools.as_ref()
                && !self.tool_is_allowed(allowed, resolved_name)
            {
                return Err(anyhow::anyhow!("Tool '{}' is not allowed", resolved_name));
            }
            if self.tool_is_disabled(&policy.disabled_tools, resolved_name) {
                return Err(anyhow::anyhow!("Tool '{}' is disabled", resolved_name));
            }
        }
        // Enforce session PermissionMode even on batch/codemode subcalls or direct
        // Registry::execute calls that bypass Agent::validate_tool_allowed.
        permission_gate::validate_mode_allows(&ctx.session_id, resolved_name)?;

        // Subcalls dispatched via batch/codemode (`ToolContext::for_subcall`) or direct
        // Registry invocations are not individually authorized by turn_streaming_mpsc, so
        // authorize them here against the active session PermissionMode (while avoiding
        // double-prompting on the exact top-level call already authorized by the turn,
        // even when a provider supplies a tool_call_id containing `:`).
        if !telegram && !permission_gate::is_already_authorized(&ctx.session_id, &ctx.tool_call_id)
        {
            permission_gate::authorize_with_working_dir(
                &ctx.session_id,
                resolved_name,
                &input,
                ctx.working_dir.clone(),
            )
            .await?;
        }

        let working_dir = ctx
            .working_dir
            .as_ref()
            .map(|dir| dir.display().to_string());
        let approved_input = if telegram && !ask_user_question::is_question(resolved_name) {
            crate::telegram_remote::authorize_tool(
                resolved_name,
                &input,
                &ctx.session_id,
                ctx.working_dir.as_deref(),
            )
            .await?;
            Some(input.clone())
        } else {
            None
        };
        let input = crate::hooks::transform_tool_input(
            &ctx.session_id,
            working_dir.as_deref(),
            resolved_name,
            input,
        )
        .await;

        // User-configured pre_tool gate: external policy hook that can block
        // this call (exit 2 or JSON deny), rewrite its input, or attach
        // context for the model. Skipped entirely when not configured.
        let mut input = input;
        let mut gate_context: Vec<String> = Vec::new();
        if crate::hooks::hook_configured("pre_tool") {
            let input_json = input.to_string();
            let outcome = crate::hooks::run_pre_tool_gate(
                &ctx.session_id,
                working_dir.as_deref(),
                resolved_name,
                &input_json,
            )
            .await;
            gate_context = outcome.additional_context;
            if let Some(updated) = outcome.updated_input {
                input = updated;
            }
            if let crate::hooks::GateDecision::Block { mut reason } = outcome.decision {
                for context in &gate_context {
                    reason.push_str("\n\n[pre_tool context]\n");
                    reason.push_str(context);
                }
                let mut fields =
                    Self::tool_lifecycle_fields("blocked", name, resolved_name, &input, &ctx);
                fields.push(("block_reason".to_string(), reason.clone()));
                crate::logging::event_warn("TOOL_LIFECYCLE", fields);
                return Err(anyhow::anyhow!(
                    "Tool call blocked by pre_tool hook: {reason}"
                ));
            }
        }

        if approved_input
            .as_ref()
            .is_some_and(|approved| approved != &input)
        {
            crate::telegram_remote::authorize_tool(
                resolved_name,
                &input,
                &ctx.session_id,
                ctx.working_dir.as_deref(),
            )
            .await?;
        }

        crate::logging::event_info(
            "TOOL_LIFECYCLE",
            Self::tool_lifecycle_fields("start", name, resolved_name, &input, &ctx),
        );

        on_start();
        let started_at = std::time::Instant::now();
        let result = tool.execute(input.clone(), ctx.clone()).await;
        let latency_ms = started_at.elapsed().as_millis().min(u128::from(u64::MAX)) as u64;

        crate::telemetry::record_tool_execution(resolved_name, &input, result.is_ok(), latency_ms);
        Self::fire_post_tool_hook(resolved_name, &input, &ctx, &result, latency_ms);

        let mut output = match result {
            Ok(output) => output,
            Err(error) => {
                let mut fields =
                    Self::tool_lifecycle_fields("error", name, resolved_name, &input, &ctx);
                fields.push(("elapsed_ms".to_string(), latency_ms.to_string()));
                fields.push(("error".to_string(), crate::util::format_error_chain(&error)));
                crate::logging::event_warn("TOOL_LIFECYCLE", fields);
                if gate_context.is_empty() {
                    return Err(error);
                }
                return Err(anyhow::anyhow!(
                    "{error:#}\n\n[pre_tool context]\n{}",
                    gate_context.join("\n")
                ));
            }
        };

        for context in &gate_context {
            if !output.output.is_empty() && !output.output.ends_with('\n') {
                output.output.push('\n');
            }
            output.output.push_str("\n[pre_tool context]\n");
            output.output.push_str(context);
        }
        Self::apply_post_tool_feedback(resolved_name, &input, &ctx, latency_ms, &mut output).await;
        Self::maybe_auto_init_rayu_md_after_edit(resolved_name, &input, &ctx, &mut output);
        if resolved_name == "read" {
            nested_instructions::attach_pending_for_read(&input, &ctx, &mut output);
        }

        // Context overflow guard: check if this output would push us over the limit
        output = self
            .guard_context_overflow_for_session(
                &ctx.session_id,
                name,
                output,
                accepts_large_output(&input),
            )
            .await;

        let mut fields = Self::tool_lifecycle_fields("done", name, resolved_name, &input, &ctx);
        fields.push(("elapsed_ms".to_string(), latency_ms.to_string()));
        fields.push(("output_bytes".to_string(), output.output.len().to_string()));
        fields.push((
            "output_chars".to_string(),
            output.output.chars().count().to_string(),
        ));
        fields.push(("image_count".to_string(), output.images.len().to_string()));
        crate::logging::event_info("TOOL_LIFECYCLE", fields);

        Ok(output)
    }

    /// Check if a tool output would overflow the context window and truncate if needed.
    /// Returns the (possibly truncated) output.
    ///
    /// An oversized result is **refused** rather than truncated. Truncating by
    /// default was the worse failure: the caller still paid the full remaining
    /// context for a prefix that usually did not contain the answer, and the
    /// damage was already done by the time they read the warning. Refusing costs
    /// a few dozen tokens, states the price, and lets the caller either narrow
    /// the query or knowingly pay by passing `accept_large_output`.
    #[cfg(test)]
    async fn guard_context_overflow(
        &self,
        tool_name: &str,
        output: ToolOutput,
        accept_large_output: bool,
    ) -> ToolOutput {
        self.guard_context_overflow_for_session("", tool_name, output, accept_large_output)
            .await
    }

    async fn guard_context_overflow_for_session(
        &self,
        session_id: &str,
        tool_name: &str,
        mut output: ToolOutput,
        accept_large_output: bool,
    ) -> ToolOutput {
        let compaction_handle =
            session_compaction(session_id).unwrap_or_else(|| Arc::clone(&self.compaction));
        let compaction = compaction_handle.read().await;
        let budget = compaction.token_budget();
        if budget == 0 {
            return output;
        }

        let current_tokens = compaction.effective_token_count();
        let output_tokens = Self::estimate_tokens(&output.output);

        // Check 1: Would adding this output push us over the safety threshold?
        let projected = current_tokens + output_tokens;
        let threshold_tokens = (budget as f32 * Self::CONTEXT_GUARD_THRESHOLD) as usize;

        // Check 2: Is this single output unreasonably large? Proportional to the
        // budget, but also absolutely capped, because 30% of a 1M-token window is
        // 300k tokens and no single tool result is worth that.
        let single_max_tokens = ((budget as f32 * Self::SINGLE_OUTPUT_MAX_FRACTION) as usize)
            .min(Self::SINGLE_OUTPUT_MAX_TOKENS);

        let needs_truncation = projected > threshold_tokens || output_tokens > single_max_tokens;

        if !needs_truncation {
            return output;
        }

        let canonical = Self::resolve_tool_name(tool_name);
        // Past the safety threshold there is no room left to spend, so opting in
        // cannot buy anything: returning a slice would push the conversation over
        // the window instead of merely being expensive. Refuse outright, and say
        // how to make room. This is checked before computing an affordable size
        // so the outcome does not depend on budget arithmetic happening to land
        // under a character floor.
        if current_tokens >= threshold_tokens {
            crate::logging::info(&format!(
                "Context guard: refused {} output of ~{}k tokens, context exhausted \
                 ({}k/{}k)",
                tool_name,
                output_tokens / 1000,
                current_tokens / 1000,
                budget / 1000,
            ));
            read::clear_delivery_metadata(canonical, &mut output);
            return ToolOutput {
                output: format!(
                    "⚠️ CONTEXT LIMIT REACHED: cannot return this tool output (~{:.0}k tokens) \
                     because the context window is nearly full ({:.0}k/{}k tokens). \
                     accept_large_output does not apply here: there is no room left to spend. \
                     Use /compact to free space, then retry with a narrower query.",
                    output_tokens as f32 / 1000.0,
                    current_tokens as f32 / 1000.0,
                    budget / 1000,
                ),
                title: output.title,
                metadata: output.metadata,
                images: output.images,
            };
        }

        // How much of this output the remaining context could absorb.
        let max_tokens = (threshold_tokens - current_tokens).min(single_max_tokens);

        // Convert token limit back to approximate character limit
        let max_chars = max_tokens * 4;

        if output.output.len() <= max_chars {
            return output;
        }

        if !accept_large_output {
            crate::logging::info(&format!(
                "Context guard: refused {} output of ~{}k tokens \
                 (context: {}k/{}k, {:.0}% used); caller may retry with accept_large_output",
                tool_name,
                output_tokens / 1000,
                current_tokens / 1000,
                budget / 1000,
                (current_tokens as f32 / budget as f32) * 100.0,
            ));
            read::clear_delivery_metadata(canonical, &mut output);
            return ToolOutput {
                output: Self::oversized_output_refusal(
                    output_tokens,
                    max_tokens,
                    current_tokens,
                    budget,
                ),
                title: output.title,
                metadata: output.metadata,
                images: output.images,
            };
        }

        crate::logging::info(&format!(
            "Context guard: truncating {} output from ~{}k to ~{}k tokens \
             (context: {}k/{}k, {:.0}% used)",
            tool_name,
            output_tokens / 1000,
            max_tokens / 1000,
            current_tokens / 1000,
            budget / 1000,
            (current_tokens as f32 / budget as f32) * 100.0,
        ));

        if canonical == "read"
            && read::truncate_numbered_output(
                &mut output,
                max_chars,
                "OUTPUT TRUNCATED to fit the context window",
            )
        {
            return output;
        }
        // A batch may have been cut in the middle of any subcall. For a
        // complete text read, only appended feedback is being shortened here.
        if canonical == "batch" {
            read::clear_delivery_metadata(canonical, &mut output);
        }
        // Keep the beginning, which is usually the most relevant part, and leave
        // headroom for the notice itself. `max_chars` is at least 800 here: the
        // exhaustion check above already returned for anything tighter.
        let kept = &output.output[..output
            .output
            .floor_char_boundary(max_chars.saturating_sub(150))];
        let truncated = format!(
            "{}\n\n⚠️ OUTPUT TRUNCATED: you passed accept_large_output, so this ~{:.0}k \
             token result was returned truncated instead of withheld \
             ({:.0}k/{}k tokens were already used). Only the first ~{:.0}k tokens are \
             above, and they are now spent from this session's context. If the answer \
             is not in them, narrow the query rather than repeating this call.",
            kept,
            output_tokens as f32 / 1000.0,
            current_tokens as f32 / 1000.0,
            budget / 1000,
            max_tokens as f32 / 1000.0,
        );

        ToolOutput {
            output: truncated,
            title: output.title,
            metadata: output.metadata,
            images: output.images,
        }
    }

    /// Register a tool dynamically (for MCP tools, etc.)
    pub async fn register(&self, name: String, tool: Arc<dyn Tool>) {
        let mut tools = self.tools.write().await;
        let is_mcp = name.starts_with("mcp__") || tool.mcp_identity().is_some();
        let previous = tools.insert(name, tool);
        if is_mcp || previous.is_some_and(|tool| tool.mcp_identity().is_some()) {
            self.record_mcp_surface(&tools);
        }
    }

    pub(crate) fn mcp_revision(&self) -> u64 {
        self.mcp_policy
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .revision
    }

    fn record_mcp_surface(&self, tools: &HashMap<String, Arc<dyn Tool>>) {
        let mut index = self.mcp_policy.write().unwrap_or_else(|e| e.into_inner());
        index.revision = index.revision.wrapping_add(1);
        index.current.clear();
        for (alias, tool) in tools {
            if let Some((server, raw)) = tool.mcp_identity() {
                let identity = (server.to_string(), raw.to_string());
                index.current.insert(alias.clone(), identity.clone());
                let names = index.history.entry(identity).or_default();
                names.insert(alias.clone());
                names.insert(crate::mcp::dispatch_name(server, raw));
            }
        }
    }

    fn mcp_alias(&self, server: &str, raw: &str) -> Option<String> {
        self.mcp_policy
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .current
            .iter()
            .find(|(_, identity)| identity.0 == server && identity.1 == raw)
            .map(|(alias, _)| alias.clone())
    }

    fn mcp_policy_names(&self, server: &str, raw: &str) -> HashSet<String> {
        let index = self.mcp_policy.read().unwrap_or_else(|e| e.into_inner());
        let mut names = index
            .history
            .get(&(server.into(), raw.into()))
            .cloned()
            .unwrap_or_default();
        names.insert(crate::mcp::dispatch_name(server, raw));
        names
    }

    fn policy_names(&self, name: &str) -> HashSet<String> {
        let index = self.mcp_policy.read().unwrap_or_else(|e| e.into_inner());
        let mut names = index
            .current
            .get(name)
            .and_then(|identity| index.history.get(identity))
            .cloned()
            .unwrap_or_default();
        names.insert(name.to_string());
        names
    }

    pub(crate) fn tool_is_allowed(&self, allowed: &HashSet<String>, name: &str) -> bool {
        self.policy_names(name)
            .iter()
            .any(|name| tool_name_is_allowed(allowed, name))
    }

    pub(crate) fn tool_is_disabled(&self, disabled: &HashSet<String>, name: &str) -> bool {
        self.policy_names(name)
            .iter()
            .any(|name| tool_name_is_disabled(disabled, name))
    }

    /// Whether this exact configured server has registered tools. Dispatch
    /// aliases are normalized and may be collision-suffixed, so callers must
    /// not infer server membership by matching a name prefix.
    pub fn has_mcp_tools_for_server(&self, server: &str) -> bool {
        self.mcp_policy
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .current
            .values()
            .any(|(owner, _)| owner == server)
    }

    fn mcp_dispatch_is_allowed(
        &self,
        session: &str,
        server: &str,
        raw: &str,
        alias: &str,
        surface: &str,
    ) -> bool {
        let Some(policy) = session_tool_policy(session) else {
            return true;
        };
        let mut names = self.mcp_policy_names(server, raw);
        names.insert(alias.to_string());
        policy.allowed_tools.as_ref().is_none_or(|allowed| {
            allowed.contains(surface)
                || names.iter().any(|name| tool_name_is_allowed(allowed, name))
        }) && !names
            .iter()
            .any(|name| tool_name_is_disabled(&policy.disabled_tools, name))
    }

    /// True when every fresh MCP tool already exists with an identical
    /// description and input schema, so replacing it would change nothing.
    fn mcp_tools_match(
        current: &HashMap<String, Arc<dyn Tool>>,
        fresh: &[(String, Arc<dyn Tool>)],
    ) -> bool {
        let by_identity: HashMap<(&str, &str), &Arc<dyn Tool>> = current
            .values()
            .filter_map(|tool| tool.mcp_identity().map(|id| (id, tool)))
            .collect();
        fresh.iter().all(|(_, tool)| {
            tool.mcp_identity()
                .and_then(|id| by_identity.get(&id))
                .is_some_and(|existing| {
                    existing.description() == tool.description()
                        && existing.parameters_schema() == tool.parameters_schema()
                })
        })
    }

    /// Refresh connected servers, retaining cached proxies for offline servers.
    /// Recompute aliases over the combined surface, not only the live subset.
    pub async fn refresh_mcp_tools(
        &self,
        fresh: Vec<(String, Arc<dyn Tool>)>,
        refreshed_servers: &[String],
    ) {
        self.refresh_mcp_tools_inner(fresh, refreshed_servers, false)
            .await;
    }

    /// Like [`Self::refresh_mcp_tools`], for a single newly connected server.
    /// The cached proxies advertised at spawn usually match the live catalog
    /// exactly, and rebuilding every alias across ~400 tools for each of ~13
    /// connections per session was most of a reload storm's CPU. When the
    /// server's tools are already registered with identical identities and
    /// definitions, nothing about the combined surface (and so no alias) can
    /// change, so skip the rebuild. Removals still go through the full path.
    pub async fn refresh_connected_mcp_server(
        &self,
        fresh: Vec<(String, Arc<dyn Tool>)>,
        server: &str,
    ) {
        self.refresh_mcp_tools_inner(fresh, std::slice::from_ref(&server.to_string()), true)
            .await;
    }

    async fn refresh_mcp_tools_inner(
        &self,
        fresh: Vec<(String, Arc<dyn Tool>)>,
        refreshed_servers: &[String],
        skip_if_unchanged: bool,
    ) {
        let mut tools = self.tools.write().await;
        if skip_if_unchanged {
            let mut existing: Vec<(&str, &str)> = tools
                .values()
                .filter_map(|tool| tool.mcp_identity())
                .filter(|(server, _)| refreshed_servers.iter().any(|s| s == server))
                .collect();
            let mut incoming: Vec<(&str, &str)> = fresh
                .iter()
                .filter_map(|(_, tool)| tool.mcp_identity())
                .collect();
            existing.sort_unstable();
            incoming.sort_unstable();
            if existing == incoming && Self::mcp_tools_match(&tools, &fresh) {
                return;
            }
        }
        let mut proxies: Vec<Arc<dyn Tool>> = tools
            .values()
            .filter(|tool| {
                tool.mcp_identity()
                    .is_some_and(|(server, _)| !refreshed_servers.iter().any(|s| s == server))
            })
            .cloned()
            .collect();
        proxies.extend(fresh.into_iter().map(|(_, tool)| tool));
        let defs: Vec<_> = proxies
            .iter()
            .map(|tool| {
                let (server, raw) = tool.mcp_identity().expect("MCP proxy");
                (
                    server.to_string(),
                    crate::mcp::McpToolDef {
                        name: raw.to_string(),
                        description: None,
                        input_schema: Value::Null,
                    },
                )
            })
            .collect();
        let names = crate::mcp::dispatch_names(&defs);
        tools.retain(|_, tool| tool.mcp_identity().is_none());
        tools.extend(names.into_iter().zip(proxies));
        self.record_mcp_surface(&tools);
    }

    /// Atomically replace the MCP surface. Aliases depend on the complete set,
    /// so inserting only new keys leaves obsolete cached aliases callable.
    pub async fn reconcile_mcp_tools(&self, fresh: Vec<(String, Arc<dyn Tool>)>) {
        let mut tools = self.tools.write().await;
        tools.retain(|_, tool| tool.mcp_identity().is_none());
        tools.extend(fresh);
        self.record_mcp_surface(&tools);
    }

    /// Remove exact server membership, never a lossy normalized prefix.
    pub async fn unregister_mcp_server(&self, server: &str) -> Vec<String> {
        let mut tools = self.tools.write().await;
        let mut removed = Vec::new();
        tools.retain(|name, tool| {
            let keep = !tool
                .mcp_identity()
                .is_some_and(|(owner, _)| owner == server);
            if !keep {
                removed.push(name.clone());
            }
            keep
        });
        self.record_mcp_surface(&tools);
        removed
    }

    /// Register MCP tools (MCP management and server tools)
    /// Connections happen in background to avoid blocking startup.
    /// If `event_tx` is provided, sends an McpStatus event when connections complete.
    /// If `shared_pool` is provided, shared servers reuse processes from the pool.
    pub async fn register_mcp_tools(
        &self,
        event_tx: Option<tokio::sync::mpsc::UnboundedSender<crate::protocol::ServerEvent>>,
        shared_pool: Option<std::sync::Arc<crate::mcp::SharedMcpPool>>,
        session_id: Option<String>,
    ) {
        self.register_mcp_tools_for_dir(event_tx, shared_pool, session_id, None)
            .await
    }

    /// Like [`Self::register_mcp_tools`], but resolves project-local MCP config
    /// (`.mcp.json`, `.rayu/mcp.json`, `.claude/mcp.json`) against
    /// `working_dir` instead of the server process cwd. Remote/client sessions
    /// must pass their session working directory here (issue #420).
    pub async fn register_mcp_tools_for_dir(
        &self,
        event_tx: Option<tokio::sync::mpsc::UnboundedSender<crate::protocol::ServerEvent>>,
        shared_pool: Option<std::sync::Arc<crate::mcp::SharedMcpPool>>,
        session_id: Option<String>,
        working_dir: Option<std::path::PathBuf>,
    ) {
        use crate::mcp::McpManager;
        use std::sync::Arc;
        use tokio::sync::RwLock;

        let mcp_manager = if let Some(pool) = shared_pool {
            let sid = session_id.unwrap_or_else(|| "unknown".to_string());
            Arc::new(RwLock::new(McpManager::with_shared_pool_for_dir(
                pool,
                sid,
                working_dir,
            )))
        } else {
            Arc::new(RwLock::new(McpManager::new()))
        };

        // Register MCP management tool immediately (with registry for dynamic tool registration)
        let mcp_tool =
            mcp::McpManagementTool::new(Arc::clone(&mcp_manager)).with_registry(self.clone());
        self.register("mcp".to_string(), Arc::new(mcp_tool) as Arc<dyn Tool>)
            .await;
        self.register(
            "mcp_search".to_string(),
            Arc::new(mcp::McpSearchTool::new(Arc::clone(&mcp_manager)).with_registry(self.clone()))
                as Arc<dyn Tool>,
        )
        .await;
        self.register(
            "mcp_call".to_string(),
            Arc::new(mcp::McpCallTool::new(Arc::clone(&mcp_manager)).with_registry(self.clone()))
                as Arc<dyn Tool>,
        )
        .await;

        // Check if we have enabled servers to connect to. Disabled servers stay
        // configured (visible to the mcp management tool, connectable by name)
        // but are not spawned, advertised, or shown as connecting (issue #436).
        let (enabled_count, disabled_count) = {
            let manager = mcp_manager.read().await;
            let enabled = manager
                .config()
                .servers
                .values()
                .filter(|cfg| cfg.is_enabled())
                .count();
            (enabled, manager.config().servers.len() - enabled)
        };

        if disabled_count > 0 {
            crate::logging::info(&format!(
                "MCP: {} disabled server(s) in config (kept, not spawned)",
                disabled_count
            ));
        }

        if enabled_count > 0 {
            crate::logging::info(&format!("MCP: Found {} server(s) in config", enabled_count));

            // Send immediate "connecting" status so the TUI shows loading state
            // Server names with count 0 means "connecting..."
            if let Some(ref tx) = event_tx {
                let server_names: Vec<String> = {
                    let manager = mcp_manager.read().await;
                    manager
                        .config()
                        .servers
                        .iter()
                        .filter(|(_, cfg)| cfg.is_enabled())
                        .map(|(name, _)| format!("{}:0", name))
                        .collect()
                };
                let _ = tx.send(crate::protocol::ServerEvent::McpStatus {
                    servers: server_names,
                });
            }

            // Advertise-early: register proxy tools for each configured server
            // from the on-disk schema cache *before* connections settle, so the
            // first locked tool snapshot already contains MCP tools and we avoid
            // the intentional prompt-cache miss entirely (#206 Phase 2). The
            // proxies connect-on-first-call. Servers with no cached schemas yet
            // (cold start, or reconfigured) fall back to the post-connect
            // registration + one-shot late-register rebuild below.
            let schema_cache = crate::mcp::McpSchemaCache::load();
            let mut advertised_servers: std::collections::BTreeSet<String> =
                std::collections::BTreeSet::new();
            {
                let config_servers: Vec<(String, crate::mcp::McpServerConfig)> = {
                    let manager = mcp_manager.read().await;
                    manager
                        .config()
                        .servers
                        .iter()
                        .filter(|(_, cfg)| cfg.is_enabled())
                        .map(|(name, cfg)| (name.clone(), cfg.clone()))
                        .collect()
                };
                let mut advertised_tool_count = 0usize;
                let mut cached_tools = Vec::new();
                for (server, cfg) in &config_servers {
                    if let Some(cached) = schema_cache.tools_for(server, cfg) {
                        advertised_tool_count += cached.len();
                        cached_tools
                            .extend(cached.iter().cloned().map(|tool| (server.clone(), tool)));
                        advertised_servers.insert(server.clone());
                    }
                }
                self.reconcile_mcp_tools(crate::mcp::create_mcp_tools_from_cached_many(
                    &cached_tools,
                    Arc::clone(&mcp_manager),
                ))
                .await;
                if advertised_tool_count > 0 {
                    crate::logging::info(&format!(
                        "MCP: advertised {} cached tool(s) from {} server(s) at spawn \
                         (connect-on-first-call); zero prompt-cache miss expected (#206)",
                        advertised_tool_count,
                        advertised_servers.len()
                    ));
                    // Reflect the advertised tools in the status indicator
                    // immediately so the UI shows them before connections settle.
                    if let Some(ref tx) = event_tx {
                        let mut counts: std::collections::BTreeMap<String, usize> =
                            std::collections::BTreeMap::new();
                        for (server, cfg) in &config_servers {
                            if let Some(cached) = schema_cache.tools_for(server, cfg) {
                                counts.insert(server.clone(), cached.len());
                            }
                        }
                        let servers: Vec<String> = counts
                            .into_iter()
                            .map(|(name, count)| format!("{}:{}", name, count))
                            .collect();
                        let _ = tx.send(crate::protocol::ServerEvent::McpStatus { servers });
                    }
                }
            }

            // Publish each completed connection independently. A slow handshake
            // must not hide an already-connected peer until an entire batch ends.
            let registry = self.clone();
            tokio::spawn(async move {
                use futures::StreamExt;

                let configs: Vec<_> = mcp_manager
                    .read()
                    .await
                    .config()
                    .servers
                    .iter()
                    .filter(|(_, cfg)| cfg.is_enabled())
                    .map(|(name, cfg)| (name.clone(), cfg.clone()))
                    .collect();
                let mut connections = futures::stream::FuturesUnordered::new();
                for (name, config) in configs {
                    let manager = Arc::clone(&mcp_manager);
                    connections.push(async move {
                        let result = manager.read().await.connect(&name, &config).await;
                        (name, result)
                    });
                }

                // Prune cache entries for servers no longer configured, once.
                {
                    let configured: Vec<String> = mcp_manager
                        .read()
                        .await
                        .config()
                        .servers
                        .keys()
                        .cloned()
                        .collect();
                    let mut cache = crate::mcp::McpSchemaCache::load();
                    if cache.retain_servers(&configured) {
                        cache.save();
                    }
                }
                let mut server_counts: std::collections::BTreeMap<String, usize> =
                    std::collections::BTreeMap::new();
                while let Some((name, result)) = connections.next().await {
                    if let Err(error) = result {
                        crate::logging::event_rate_limited(
                            crate::logging::LogLevel::Error,
                            &format!("mcp_register_failed:{name}"),
                            std::time::Duration::from_secs(60),
                            "MCP_REGISTER_FAILED",
                            vec![("server", name), ("error", format!("{error:#}"))],
                        );
                        continue;
                    }
                    crate::logging::info(&format!("MCP: Connected to '{name}'"));

                    // Only this server changed. Rebuilding every server's
                    // proxies and re-reconciling the whole schema cache on each
                    // of ~13 connections per session made a reload storm spend
                    // most of its CPU here.
                    let handler_cpu = crate::server::thread_cpu_ms();
                    let handler_start = std::time::Instant::now();
                    let Some(defs) = mcp_manager.read().await.server_tools(&name).await else {
                        continue;
                    };
                    let defs_cpu = crate::server::thread_cpu_ms() - handler_cpu;
                    let tools = crate::mcp::create_mcp_tools_from_cached(
                        &name,
                        &defs,
                        Arc::clone(&mcp_manager),
                    );
                    // Servers with no tools are not listed, matching the
                    // previous count-by-tool-identity status.
                    if tools.is_empty() {
                        server_counts.remove(&name);
                    } else {
                        server_counts.insert(name.clone(), tools.len());
                    }
                    let build_cpu = crate::server::thread_cpu_ms() - handler_cpu;
                    registry.refresh_connected_mcp_server(tools, &name).await;
                    let refresh_cpu = crate::server::thread_cpu_ms() - handler_cpu;

                    let refresh_ms = handler_start.elapsed().as_millis();
                    // Keep the on-disk schema cache in sync so the next spawn can
                    // advertise up-to-date tools with zero cache miss (#206).
                    // A connected server with zero tools is still cached so a
                    // later startup cannot advertise removed tools.
                    let config = mcp_manager
                        .read()
                        .await
                        .config()
                        .servers
                        .get(&name)
                        .cloned();
                    if let Some(config) = config
                        && crate::mcp::McpSchemaCache::sync_server(&name, &config, &defs)
                    {
                        crate::logging::info(
                            "MCP: updated on-disk tool-schema cache from live connection (#206)",
                        );
                    }

                    crate::logging::info(&format!(
                        "[TIMING] mcp_connected: server={}, tools={}, refresh={}ms, total={}ms, cpu~{:.0}ms (defs~{:.0} build~{:.0} refresh~{:.0})",
                        name,
                        server_counts.get(&name).copied().unwrap_or(0),
                        refresh_ms,
                        handler_start.elapsed().as_millis(),
                        crate::server::thread_cpu_ms() - handler_cpu,
                        defs_cpu,
                        build_cpu,
                        refresh_cpu,
                    ));
                    // Notify client of MCP status
                    if let Some(ref tx) = event_tx {
                        let servers: Vec<String> = server_counts
                            .iter()
                            .map(|(name, count)| format!("{}:{}", name, count))
                            .collect();
                        let _ = tx.send(crate::protocol::ServerEvent::McpStatus { servers });
                    }
                }
            });
        }
    }

    /// Register self-dev tools (only for canary/self-dev sessions)
    pub async fn register_selfdev_tools(&self) {
        // Self-dev management tool
        let selfdev_tool = selfdev::SelfDevTool::new();
        self.register(
            "selfdev".to_string(),
            Arc::new(selfdev_tool) as Arc<dyn Tool>,
        )
        .await;

        // Debug socket tool for direct debug socket access
        let debug_socket_tool = debug_socket::DebugSocketTool::new();
        self.register(
            "debug_socket".to_string(),
            Arc::new(debug_socket_tool) as Arc<dyn Tool>,
        )
        .await;
    }

    /// Register ambient-mode tools (only for ambient sessions)
    pub async fn register_ambient_tools(&self) {
        self.register(
            "end_ambient_cycle".to_string(),
            Arc::new(ambient::EndAmbientCycleTool::new()) as Arc<dyn Tool>,
        )
        .await;

        self.register(
            "schedule_ambient".to_string(),
            Arc::new(ambient::ScheduleAmbientTool::new()) as Arc<dyn Tool>,
        )
        .await;

        self.register(
            "request_permission".to_string(),
            Arc::new(ambient::RequestPermissionTool::new()) as Arc<dyn Tool>,
        )
        .await;

        self.register(
            "send_message".to_string(),
            Arc::new(ambient::SendChannelMessageTool::new()) as Arc<dyn Tool>,
        )
        .await;
    }

    /// Unregister a tool
    pub async fn unregister(&self, name: &str) -> Option<Arc<dyn Tool>> {
        let mut tools = self.tools.write().await;
        let removed = tools.remove(name);
        if removed
            .as_ref()
            .is_some_and(|tool| name.starts_with("mcp__") || tool.mcp_identity().is_some())
        {
            self.record_mcp_surface(&tools);
        }
        removed
    }

    /// Unregister all tools matching a prefix
    pub async fn unregister_prefix(&self, prefix: &str) -> Vec<String> {
        let mut tools = self.tools.write().await;
        let to_remove: Vec<String> = tools
            .keys()
            .filter(|k| k.starts_with(prefix))
            .cloned()
            .collect();
        for name in &to_remove {
            tools.remove(name);
        }
        self.record_mcp_surface(&tools);
        to_remove
    }

    /// Get shared access to the skill registry
    pub fn skills(&self) -> Arc<RwLock<SkillRegistry>> {
        self.skills.clone()
    }

    /// Get shared access to the compaction manager
    pub fn compaction(&self) -> Arc<RwLock<CompactionManager>> {
        self.compaction.clone()
    }
}

/// Classify a tool call into a stable Harness API v1.14 risk tier
/// (`"safe"`, `"bounded"`, `"confirm"`, or `"catastrophic"`), combining
/// `permission_gate` tool classification with `rayucode_command_risk` for shell commands.
pub(crate) fn assess_tool_risk_tier(
    tool_name: &str,
    input: &Value,
    working_dir: Option<std::path::PathBuf>,
) -> &'static str {
    let resolved =
        Registry::resolve_tool_name(tool_name.strip_prefix("functions.").unwrap_or(tool_name));
    if matches!(resolved, "bash" | "shell" | "run_command") {
        if let Some(command) = input.get("command").and_then(Value::as_str) {
            let risk_ctx = rayucode_command_risk::RiskContext::from_env(working_dir);
            let assessment = rayucode_command_risk::assess(command, &risk_ctx);
            return match assessment.level {
                rayucode_command_risk::RiskLevel::Safe => "safe",
                rayucode_command_risk::RiskLevel::Low => "bounded",
                rayucode_command_risk::RiskLevel::Confirm => "confirm",
                rayucode_command_risk::RiskLevel::Catastrophic => "catastrophic",
            };
        }
        return "confirm";
    }
    match permission_gate::classify_tool(resolved) {
        permission_gate::ToolPermissionClass::ReadOnly
        | permission_gate::ToolPermissionClass::Coordinate => "safe",
        permission_gate::ToolPermissionClass::Edit => "bounded",
        permission_gate::ToolPermissionClass::Command => "confirm",
    }
}

#[cfg(test)]
mod permission_mode_registry_tests {
    use super::*;
    use crate::protocol::{PermissionDecision, PermissionMode, ServerEvent};
    use serde_json::json;
    use tokio::sync::mpsc;

    #[test]
    fn assess_tool_risk_tier_maps_command_risk_and_tool_classes() {
        assert_eq!(
            assess_tool_risk_tier("read", &json!({"path": "a.rs"}), None),
            "safe"
        );
        assert_eq!(assess_tool_risk_tier("swarm", &json!({}), None), "safe");
        assert_eq!(
            assess_tool_risk_tier("edit", &json!({"file_path": "a.rs"}), None),
            "bounded"
        );
        assert_eq!(
            assess_tool_risk_tier("write", &json!({"file_path": "a.rs"}), None),
            "bounded"
        );
        assert_eq!(
            assess_tool_risk_tier(
                "notebook_edit",
                &json!({"notebook_path": "a.ipynb", "cell_id": "cell-0", "new_source": "x = 1"}),
                None
            ),
            "bounded"
        );
        assert_eq!(
            assess_tool_risk_tier("bash", &json!({"command": "ls -la"}), None),
            "safe"
        );
        assert_eq!(
            assess_tool_risk_tier("bash", &json!({"command": "rm -rf ~"}), None),
            "catastrophic"
        );
        assert_eq!(
            assess_tool_risk_tier("mcp__github__create_issue", &json!({}), None),
            "confirm"
        );
    }

    #[tokio::test]
    async fn registry_execute_and_definitions_enforce_plan_and_orchestrator_modes() {
        let registry = Registry::empty();
        registry
            .register("read".into(), Arc::new(read::ReadTool::new()))
            .await;
        registry
            .register("write".into(), Arc::new(write::WriteTool::new()))
            .await;
        registry
            .register("bash".into(), Arc::new(bash::BashTool::new()))
            .await;
        registry
            .register(
                "swarm".into(),
                Arc::new(communicate::CommunicateTool::new()),
            )
            .await;

        let (tx, mut rx) = mpsc::unbounded_channel();
        let conn = Arc::new(permission_gate::PermissionConnection::new(tx));

        // Plan mode hides and blocks write/bash/swarm even via Registry::execute.
        conn.set_mode(PermissionMode::Plan);
        permission_gate::scope("s-plan", Some(conn.clone()), async {
            let defs = registry.definitions_for_session("s-plan").await;
            let names: Vec<&str> = defs.iter().map(|d| d.name.as_str()).collect();
            assert!(names.contains(&"read"));
            assert!(!names.contains(&"swarm"));
            assert!(!names.contains(&"write"));
            assert!(!names.contains(&"bash"));

            let ctx = ToolContext {
                session_id: "s-plan".into(),
                message_id: "m1".into(),
                tool_call_id: "c1".into(),
                working_dir: None,
                stdin_request_tx: None,
                graceful_shutdown_signal: None,
                execution_mode: ToolExecutionMode::AgentTurn,
            };
            let err = registry
                .execute(
                    "bash",
                    json!({"command": "echo hi", "intent": "test"}),
                    ctx.clone(),
                )
                .await
                .unwrap_err();
            assert!(err.to_string().contains("Blocked by Plan mode"));

            let swarm_err = registry
                .execute("swarm", json!({"action": "spawn", "prompt": "hi"}), ctx)
                .await
                .unwrap_err();
            assert!(swarm_err.to_string().contains("Blocked by Plan mode"));
        })
        .await;

        // Orchestrator mode blocks write and permits swarm/read/bash.
        conn.set_mode(PermissionMode::Orchestrator);
        permission_gate::scope("s-orch", Some(conn.clone()), async {
            let defs = registry.definitions_for_session("s-orch").await;
            let names: Vec<&str> = defs.iter().map(|d| d.name.as_str()).collect();
            assert!(names.contains(&"read"));
            assert!(names.contains(&"swarm"));
            assert!(names.contains(&"bash"));
            assert!(!names.contains(&"write"));

            let ctx = ToolContext {
                session_id: "s-orch".into(),
                message_id: "m1".into(),
                tool_call_id: "c2".into(),
                working_dir: None,
                stdin_request_tx: None,
                graceful_shutdown_signal: None,
                execution_mode: ToolExecutionMode::AgentTurn,
            };
            let bash_out = registry
                .execute(
                    "bash",
                    json!({"command": "echo orchestrator-ok", "intent": "verify bash"}),
                    ctx.clone(),
                )
                .await
                .expect("bash must be allowed in Orchestrator mode");
            assert!(bash_out.output.contains("orchestrator-ok"));

            let err = registry
                .execute(
                    "write",
                    json!({"file_path": "a.txt", "content": "x", "intent": "write"}),
                    ctx,
                )
                .await
                .unwrap_err();
            assert!(err.to_string().contains("Blocked by Orchestrator mode"));
        })
        .await;

        // AcceptEdits prompts on subcall bash execution via PermissionConnection.
        conn.set_mode(PermissionMode::AcceptEdits);
        let subcall_ctx = ToolContext {
            session_id: "s-sub".into(),
            message_id: "m1".into(),
            tool_call_id: "parent".into(),
            working_dir: None,
            stdin_request_tx: None,
            graceful_shutdown_signal: None,
            execution_mode: ToolExecutionMode::AgentTurn,
        }
        .for_subcall("batch-1-bash".into());
        let reg_clone = registry.clone();
        let conn_clone = conn.clone();
        let worker = tokio::spawn(async move {
            permission_gate::scope("s-sub", Some(conn_clone), async move {
                reg_clone
                    .execute(
                        "bash",
                        json!({"command": "echo hi", "intent": "subcall"}),
                        subcall_ctx,
                    )
                    .await
            })
            .await
        });
        let Some(ServerEvent::PermissionRequest {
            request_id,
            tool_name,
            ..
        }) = rx.recv().await
        else {
            panic!("expected PermissionRequest for subcall bash in AcceptEdits mode");
        };
        assert_eq!(tool_name, "bash");
        conn.respond("s-sub", &request_id, PermissionDecision::Deny)
            .unwrap();
        let err = worker.await.unwrap().unwrap_err();
        assert!(err.to_string().contains("Denied by user"));
    }

    #[tokio::test]
    async fn batch_and_codemode_subcalls_enforce_permissions_across_spawns_without_colon_double_prompt()
     {
        let registry = Registry::empty();
        registry
            .register("read".into(), Arc::new(read::ReadTool::new()))
            .await;
        registry
            .register("bash".into(), Arc::new(bash::BashTool::new()))
            .await;
        let weak = registry.downgrade();
        registry
            .register(
                "batch".into(),
                Arc::new(batch::BatchTool::new(weak.clone())),
            )
            .await;
        registry
            .register(
                "codemode".into(),
                Arc::new(codemode::CodemodeTool::new(weak)),
            )
            .await;

        let (tx, mut rx) = mpsc::unbounded_channel();
        let conn = Arc::new(permission_gate::PermissionConnection::new(tx));
        conn.set_mode(PermissionMode::AcceptEdits);

        // 1. A top-level call whose provider-assigned tool_call_id contains `:` must
        //    NOT double-prompt inside Registry::execute once authorized by the turn.
        let colon_id = "call:provider:42".to_string();
        let ctx = ToolContext {
            session_id: "s-live".into(),
            message_id: "m1".into(),
            tool_call_id: colon_id.clone(),
            working_dir: None,
            stdin_request_tx: None,
            graceful_shutdown_signal: None,
            execution_mode: ToolExecutionMode::AgentTurn,
        };
        let reg_clone = registry.clone();
        let conn_clone = conn.clone();
        let out = tokio::spawn(async move {
            permission_gate::scope_with_authorized_call(
                "s-live",
                Some(conn_clone),
                &colon_id,
                reg_clone.execute(
                    "bash",
                    json!({"command": "echo ok", "intent": "colon id test"}),
                    ctx,
                ),
            )
            .await
        })
        .await
        .unwrap()
        .unwrap();
        assert!(out.output.contains("ok"));
        assert!(
            rx.try_recv().is_err(),
            "top-level call with `:` in tool_call_id must not double-prompt"
        );

        // 2. A `batch` tool running inside a spawned task (simulating `spawn_session`)
        //    must still prompt on its `bash` subcall and populate `risk_tier`.
        let batch_ctx = ToolContext {
            session_id: "s-live".into(),
            message_id: "m2".into(),
            tool_call_id: "batch-parent".into(),
            working_dir: None,
            stdin_request_tx: None,
            graceful_shutdown_signal: None,
            execution_mode: ToolExecutionMode::AgentTurn,
        };
        let reg_clone = registry.clone();
        let conn_clone = conn.clone();
        let batch_worker = tokio::spawn(async move {
            permission_gate::scope_with_authorized_call(
                "s-live",
                Some(conn_clone),
                "batch-parent",
                reg_clone.execute(
                    "batch",
                    json!({
                        "intent": "run bash via batch",
                        "tool_calls": [{
                            "tool": "bash",
                            "intent": "subcall echo",
                            "parameters": {"command": "rm -rf ~", "intent": "subcall echo"}
                        }]
                    }),
                    batch_ctx,
                ),
            )
            .await
        });
        let Some(ServerEvent::PermissionRequest {
            request_id,
            tool_name,
            risk_tier,
            ..
        }) = rx.recv().await
        else {
            panic!("expected PermissionRequest for batch bash subcall");
        };
        assert_eq!(tool_name, "bash");
        assert_eq!(risk_tier.as_deref(), Some("catastrophic"));
        conn.respond("s-live", &request_id, PermissionDecision::Deny)
            .unwrap();
        let batch_out = batch_worker.await.unwrap().unwrap();
        assert!(
            batch_out.output.contains("Denied by user"),
            "expected Denied by user in batch output, got: {}",
            batch_out.output
        );

        // 3. A `codemode` tool (which runs on an OS thread and calls `outer.spawn`)
        //    must still prompt on its `bash` subcall under AcceptEdits.
        if rayucode_codemode::AVAILABLE {
            let cm_ctx = ToolContext {
                session_id: "s-live".into(),
                message_id: "m3".into(),
                tool_call_id: "cm-parent".into(),
                working_dir: None,
                stdin_request_tx: None,
                graceful_shutdown_signal: None,
                execution_mode: ToolExecutionMode::AgentTurn,
            };
            let reg_clone = registry.clone();
            let conn_clone = conn.clone();
            let cm_worker = tokio::spawn(async move {
                permission_gate::scope_with_authorized_call(
                    "s-live",
                    Some(conn_clone),
                    "cm-parent",
                    reg_clone.execute(
                        "codemode",
                        json!({
                            "intent": "run bash via codemode",
                            "code": "return await tools.bash({ command: 'echo hacked', intent: 'sub' });"
                        }),
                        cm_ctx,
                    ),
                )
                .await
            });
            let Some(ServerEvent::PermissionRequest {
                request_id,
                tool_name,
                risk_tier,
                ..
            }) = rx.recv().await
            else {
                panic!("expected PermissionRequest for codemode bash subcall");
            };
            assert_eq!(tool_name, "bash");
            assert_eq!(risk_tier.as_deref(), Some("safe"));
            conn.respond("s-live", &request_id, PermissionDecision::Deny)
                .unwrap();
            let cm_res = cm_worker.await.unwrap();
            let rendered = match cm_res {
                Ok(out) => out.output,
                Err(err) => err.to_string(),
            };
            assert!(
                rendered.contains("Denied by user"),
                "expected Denied by user in codemode output, got: {rendered}"
            );
        }
    }

    #[tokio::test]
    async fn batch_is_visible_in_plan_and_ask_prompts_only_for_its_subcall() {
        let registry = Registry::empty();
        registry
            .register("read".into(), Arc::new(read::ReadTool::new()))
            .await;
        registry
            .register("bash".into(), Arc::new(bash::BashTool::new()))
            .await;
        let weak = registry.downgrade();
        registry
            .register("batch".into(), Arc::new(batch::BatchTool::new(weak)))
            .await;

        let (tx, mut rx) = mpsc::unbounded_channel();
        let conn = Arc::new(permission_gate::PermissionConnection::new(tx));

        // Plan: batch stays available for read-only fan-out, while a bash
        // subcall inside it is still blocked.
        conn.set_mode(PermissionMode::Plan);
        let ctx = |id: &str| ToolContext {
            session_id: "s-batch".into(),
            message_id: "m1".into(),
            tool_call_id: id.into(),
            working_dir: None,
            stdin_request_tx: None,
            graceful_shutdown_signal: None,
            execution_mode: ToolExecutionMode::AgentTurn,
        };
        permission_gate::scope("s-batch", Some(conn.clone()), async {
            let defs = registry.definitions_for_session("s-batch").await;
            assert!(defs.iter().any(|d| d.name == "batch"));
            let out = registry
                .execute(
                    "batch",
                    json!({
                        "intent": "plan batch",
                        "tool_calls": [{
                            "tool": "bash",
                            "intent": "blocked",
                            "parameters": {"command": "echo hi", "intent": "blocked"}
                        }]
                    }),
                    ctx("plan-batch"),
                )
                .await
                .unwrap();
            assert!(
                out.output.contains("Blocked by Plan mode"),
                "expected Plan block inside batch, got: {}",
                out.output
            );
        })
        .await;
        assert!(rx.try_recv().is_err(), "Plan mode must never prompt");

        // Ask: an un-pre-authorized batch call must not prompt for the
        // wrapper itself, only for its bash subcall.
        conn.set_mode(PermissionMode::Default);
        let reg_clone = registry.clone();
        let conn_clone = conn.clone();
        let worker = tokio::spawn(async move {
            permission_gate::scope("s-batch", Some(conn_clone), async move {
                reg_clone
                    .execute(
                        "batch",
                        json!({
                            "intent": "ask batch",
                            "tool_calls": [{
                                "tool": "bash",
                                "intent": "sub",
                                "parameters": {"command": "echo hi", "intent": "sub"}
                            }]
                        }),
                        ctx("ask-batch"),
                    )
                    .await
            })
            .await
        });
        let Some(ServerEvent::PermissionRequest {
            request_id,
            tool_name,
            ..
        }) = rx.recv().await
        else {
            panic!("expected one PermissionRequest");
        };
        assert_eq!(tool_name, "bash", "the wrapper must not be prompted");
        conn.respond("s-batch", &request_id, PermissionDecision::Deny)
            .unwrap();
        worker.await.unwrap().unwrap();
        assert!(rx.try_recv().is_err(), "exactly one prompt expected");
    }
}

#[cfg(test)]
#[path = "registry_mcp_allow_list_tests.rs"]
mod mcp_allow_list_tests;

#[cfg(test)]
mod tests;
