use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, anyhow, bail};
use rayucode_message_types::ToolDefinition;
use serde_json::Value;
use tokio::sync::{mpsc, oneshot};

use crate::protocol::{PermissionDecision, PermissionMode, ServerEvent};

tokio::task_local! {
    static TURN_PERMISSION_CLIENT: Option<(String, Arc<PermissionConnection>)>;
    /// Records the exact `(session_id, tool_call_id)` already authorized at the
    /// top level of `turn_streaming_mpsc` so `Registry::execute` avoids
    /// double-prompting on that call (even if the provider call ID contains `:`)
    /// while still authorizing every `batch`/`codemode` subcall or direct call.
    static AUTHORIZED_TOP_LEVEL_CALL: Option<(String, String)>;
}

/// Coarse capability class used to enforce session `PermissionMode` policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ToolPermissionClass {
    ReadOnly,
    Edit,
    Coordinate,
    Command,
}

/// Classify a built-in, custom SDK, or MCP tool into its permission class.
pub(crate) fn classify_tool(name: &str) -> ToolPermissionClass {
    let unqualified = name.strip_prefix("functions.").unwrap_or(name);
    if let Some(class) = classify_exact(unqualified) {
        return class;
    }
    let resolved = super::Registry::resolve_tool_name(unqualified);
    classify_exact(resolved).unwrap_or(ToolPermissionClass::Command)
}

fn classify_exact(name: &str) -> Option<ToolPermissionClass> {
    if name.starts_with("todo") {
        return Some(ToolPermissionClass::ReadOnly);
    }
    if name.starts_with("plan") {
        return Some(ToolPermissionClass::Coordinate);
    }
    match name {
        // Read-only / inspection / display tools
        "read"
        | "read_file"
        | "glob"
        | "grep"
        | "agentgrep"
        | "search_files"
        | "ls"
        | "list_files"
        | "read_excel"
        | "browser_snapshot"
        | "list_templates"
        | "memory"
        | "codesearch"
        | "session_search"
        | "conversation_search"
        | "rayu_docs"
        | "webfetch"
        | "websearch"
        | "user_response"
        | "side_panel"
        | "panel"
        | "skill_manage"
        | "mcp_search"
        | "integration_tools" => Some(ToolPermissionClass::ReadOnly),

        // File & document edit tools
        "edit"
        | "multiedit"
        | "write"
        | "patch"
        | "apply_patch"
        | "notebook_edit"
        | "NotebookEdit"
        | "write_excel"
        | "create_powerpoint"
        | "save_template" => Some(ToolPermissionClass::Edit),

        // Delegation & coordination tools
        "subagent"
        | "swarm"
        | "task"
        | "ask_user_question"
        | "ask_user"
        | "exit_plan_mode"
        | "propose_plan"
        // Wrappers whose every subcall is authorized individually by
        // `Registry::execute`, so gating the wrapper itself would double-prompt
        // in Ask mode and hide read-only batches in Plan/Orchestrator.
        | "batch"
        | "codemode"
        // Manages the agent's own background tasks; spawning them still
        // requires the gated `bash` tool.
        | "bg" => Some(ToolPermissionClass::Coordinate),

        // Explicit command / external side-effect tools
        "bash"
        | "shell"
        | "run_command"
        | "browser"
        | "browser_navigate"
        | "browser_click"
        | "browser_type" => Some(ToolPermissionClass::Command),

        _ => None,
    }
}

fn canonical_tool_key(session_id: &str, name: &str) -> String {
    super::Registry::resolve_tool_name_for_session(session_id, name).to_string()
}

fn is_plan_blocked_delegation_tool(name: &str) -> bool {
    let unqualified = name.strip_prefix("functions.").unwrap_or(name);
    let resolved = super::Registry::resolve_tool_name(unqualified);
    matches!(unqualified, "swarm" | "communicate" | "subagent" | "task")
        || matches!(resolved, "swarm" | "communicate" | "subagent" | "task")
}

fn is_orchestrator_allowed_bash_tool(name: &str) -> bool {
    let unqualified = name.strip_prefix("functions.").unwrap_or(name);
    let resolved = super::Registry::resolve_tool_name(unqualified);
    matches!(resolved, "bash" | "shell" | "run_command")
}

/// Whether `name` should be hidden from the model's tool definitions under `mode`.
pub(crate) fn is_tool_hidden_for_mode(mode: PermissionMode, name: &str) -> bool {
    match mode {
        PermissionMode::Plan => {
            matches!(
                classify_tool(name),
                ToolPermissionClass::Edit | ToolPermissionClass::Command
            ) || is_plan_blocked_delegation_tool(name)
        }
        PermissionMode::Orchestrator => {
            matches!(
                classify_tool(name),
                ToolPermissionClass::Edit | ToolPermissionClass::Command
            ) && !is_orchestrator_allowed_bash_tool(name)
        }
        PermissionMode::Default | PermissionMode::AcceptEdits | PermissionMode::FullManage => false,
    }
}

/// Bind a connection-scoped `PermissionConnection` to a turn or tool-listing future.
pub fn scope<T>(
    session_id: &str,
    connection: Option<Arc<PermissionConnection>>,
    turn: impl Future<Output = T>,
) -> impl Future<Output = T> {
    TURN_PERMISSION_CLIENT.scope(
        connection.map(|connection| (session_id.into(), connection)),
        AUTHORIZED_TOP_LEVEL_CALL.scope(None, turn),
    )
}

/// Bind a connection-scoped `PermissionConnection` across a spawned tool task while
/// recording the exact top-level `tool_call_id` that was already authorized by
/// `turn_streaming_mpsc`. Any nested subcall (e.g. `batch` or `codemode`) has a
/// distinct `tool_call_id` and therefore still undergoes full permission authorization.
pub(crate) fn scope_with_authorized_call<T>(
    session_id: &str,
    connection: Option<Arc<PermissionConnection>>,
    authorized_call_id: &str,
    fut: impl Future<Output = T>,
) -> impl Future<Output = T> {
    let sid = session_id.to_string();
    let call_id = authorized_call_id.to_string();
    TURN_PERMISSION_CLIENT.scope(
        connection.map(|connection| (sid.clone(), connection)),
        AUTHORIZED_TOP_LEVEL_CALL.scope(Some((sid, call_id)), fut),
    )
}

fn client(session_id: &str) -> Option<Arc<PermissionConnection>> {
    TURN_PERMISSION_CLIENT
        .try_with(|owner| {
            owner.as_ref().and_then(|(owner_session, connection)| {
                (owner_session == session_id).then(|| connection.clone())
            })
        })
        .ok()
        .flatten()
}

/// Capture the active task-local `PermissionConnection` for propagation across
/// `tokio::spawn` or external worker threads (such as `spawn_session` and `codemode`).
pub(crate) fn current_connection(session_id: &str) -> Option<Arc<PermissionConnection>> {
    client(session_id)
}

/// Whether the current task already runs inside a permission gate for `session_id`.
pub(crate) fn has_scope(session_id: &str) -> bool {
    client(session_id).is_some()
}

/// Whether `tool_call_id` for `session_id` was already authorized at the top level
/// of the current turn task.
pub(crate) fn is_already_authorized(session_id: &str, tool_call_id: &str) -> bool {
    AUTHORIZED_TOP_LEVEL_CALL
        .try_with(|entry| {
            entry.as_ref().is_some_and(|(owner_session, call_id)| {
                owner_session == session_id && call_id == tool_call_id
            })
        })
        .unwrap_or(false)
}

/// Consume the mid-turn tool-invalidation flag set when `SetPermissionMode`
/// arrives while the `Agent` mutex is busy, from this connection or from any
/// other client attached to the same session.
pub(crate) fn take_tools_invalidated(session_id: &str) -> bool {
    let connection_flag =
        client(session_id).is_some_and(|connection| connection.take_tools_invalidated());
    let session_flag = super::permission_modes::take_invalidated(session_id);
    connection_flag || session_flag
}

/// Active `PermissionMode` for the current task-local session scope, if any.
/// The session's recorded mode wins over the connection's default.
pub(crate) fn current_mode(session_id: &str) -> Option<PermissionMode> {
    let connection = client(session_id)?;
    Some(connection.mode_for(session_id))
}

pub(crate) fn should_report_mode(session_id: &str, mode: PermissionMode) -> bool {
    if mode != PermissionMode::FullManage {
        return true;
    }
    // Legacy connections implicitly default to Full Manage, including for
    // sessions created with an explicitly empty system prompt.
    client(session_id).is_some_and(|connection| {
        let state = connection.state.lock().unwrap_or_else(|e| e.into_inner());
        state.session_scoped || state.mode_explicitly_set || state.detached
    }) || super::permission_modes::is_worker(session_id)
}

/// Record the mode a live turn enforces, so workers it spawns inherit it even
/// when the session never had a mode set explicitly.
pub(crate) fn observe_turn_mode(session_id: &str) {
    if let Some(mode) = current_mode(session_id) {
        super::permission_modes::observe_effective_mode(session_id, mode);
    }
}

/// Reminder to put in the transcript when the session's mode changed into or
/// out of a mode that hides tools. `None` when nothing needs saying.
pub(crate) fn take_mode_notice(session_id: &str) -> Option<String> {
    let mode = current_mode(session_id)?;
    if !super::permission_modes::needs_mode_notice(session_id, mode) {
        return None;
    }
    Some(
        match mode {
            // Track entry for the exit notice. Plan and Orchestrator guidance
            // ride in the system prompt on every round and survive compaction.
            PermissionMode::Plan | PermissionMode::Orchestrator => return None,
            PermissionMode::Default => {
                "Permission mode is now Ask. Edit and command tools are available again; the \
                 user approves each file edit and command."
            }
            PermissionMode::AcceptEdits => {
                "Permission mode is now Auto-edit. Edit and command tools are available again; \
                 file edits apply directly and the user approves each command."
            }
            PermissionMode::FullManage => {
                "Permission mode is now Full Manage. Edit and command tools are available again \
                 and run without approval prompts."
            }
        }
        .to_string(),
    )
}

/// Apply a client's `SetPermissionMode` to `connection` and, for clients that
/// follow session state, to the session itself. Returns whether the session
/// mode changed, so peers attached to the session can be notified.
pub(crate) fn apply_mode_change(
    connection: &PermissionConnection,
    session_id: &str,
    mode: PermissionMode,
) -> bool {
    connection.set_mode(mode);
    if !connection.follows_session_mode() || session_id.is_empty() {
        return false;
    }
    super::permission_modes::set_mode(session_id, mode);
    true
}

const ORCHESTRATOR_SWARM_TOOL_OVERRIDE: &str = "\
Orchestrator Mode is active: you are a Swarm Orchestrator and direct file-edit tools are \
disabled on this session (while `bash` remains enabled on the main agent for direct shell \
commands, inspections, and verification). You MUST use this `swarm` tool \
(`action: \"spawn\"`, with a clear `label` and self-contained brief) to delegate workspace \
edits, file creation/deletion, active skill execution, refactoring, and multi-file \
investigations/implementations to swarm workers (which run with Full Manage access). Do not \
use `bash` to bypass disabled file-edit tools for editing workspace files. Ignore any \
inline-edit, single-file-shortcut, or avoid-verifiers guidance below while Orchestrator Mode \
is active.\n\n";

/// Async hook invoked after a tool (such as `exit_plan_mode`) transitions the
/// active session's permission mode mid-turn, allowing the server to auto-enroll
/// Orchestrator swarms and fan out `PermissionModeChanged` to peer clients.
pub(crate) type ModeTransitionHook =
    Arc<dyn Fn(String, PermissionMode) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>;

/// Transition the active session's permission mode from inside a tool call
/// (e.g. `exit_plan_mode` after user approval). Updates the connection and
/// session mode registry, marks tools invalidated for the next provider round,
/// emits `ServerEvent::PermissionModeChanged`, and runs any server transition hook.
pub(crate) async fn transition_mode_from_tool(
    session_id: &str,
    mode: PermissionMode,
) -> Result<()> {
    let hook = if let Some(connection) = client(session_id) {
        let _ = apply_mode_change(&connection, session_id, mode);
        let _ = connection.events.send(ServerEvent::PermissionModeChanged {
            session_id: session_id.to_string(),
            mode,
        });
        connection.mode_transition_hook()
    } else {
        if !session_id.is_empty() {
            super::permission_modes::set_mode(session_id, mode);
        }
        None
    };
    if let Some(hook) = hook {
        hook(session_id.to_string(), mode).await;
    }
    Ok(())
}

/// Remove tools hidden by the session's active mode and return the mode used.
pub(crate) fn filter_tool_definitions(
    session_id: &str,
    tools: &mut Vec<ToolDefinition>,
) -> Option<PermissionMode> {
    let mode = current_mode(session_id)?;
    filter_tool_definitions_for_mode(mode, tools);
    Some(mode)
}

fn filter_tool_definitions_for_mode(mode: PermissionMode, tools: &mut Vec<ToolDefinition>) {
    tools.retain(|tool| !is_tool_hidden_for_mode(mode, &tool.name));
    if mode == PermissionMode::Orchestrator {
        for tool in tools.iter_mut() {
            if tool.name == "swarm"
                && !tool
                    .description
                    .starts_with(ORCHESTRATOR_SWARM_TOOL_OVERRIDE)
            {
                tool.description =
                    format!("{ORCHESTRATOR_SWARM_TOOL_OVERRIDE}{}", tool.description);
            }
        }
    }
}

/// Apply permission-mode tool filtering and inject interactive question /
/// `exit_plan_mode` definitions for a local (non-daemon) CLI turn.
pub fn prepare_local_tools_for_mode(mode: PermissionMode, tools: &mut Vec<ToolDefinition>) {
    tools.retain(|tool| tool.name != "ask_user");
    if !tools
        .iter()
        .any(|tool| tool.name == rayucode_tool_types::questions::ASK_USER_QUESTION)
    {
        tools.push(super::ask_user_question::definition());
    }
    filter_tool_definitions_for_mode(mode, tools);
    if mode == PermissionMode::Plan
        && !tools
            .iter()
            .any(|tool| tool.name == super::exit_plan_mode::EXIT_PLAN_MODE)
    {
        tools.push(super::exit_plan_mode::definition());
    }
}

/// Synchronous policy check for non-interactive modes (`Plan` and `Orchestrator`).
pub(crate) fn validate_mode_allows(session_id: &str, tool_name: &str) -> Result<()> {
    let Some(connection) = client(session_id) else {
        return Ok(());
    };
    check_mode_policy(connection.mode_for(session_id), tool_name)
}

/// Bind the session's permission policy to a turn that has no client
/// connection of its own: a headless swarm worker, a scheduled task, or a
/// turn resumed after a daemon reload. Returns `fut` unchanged when the
/// session has no recorded mode, so legacy behavior is preserved.
pub(crate) fn scope_detached<T>(
    session_id: &str,
    fut: impl Future<Output = T>,
) -> impl Future<Output = T> {
    let connection = detached_connection(session_id, None);
    scope(session_id, connection, fut)
}

/// Like [`scope_detached`], but `mode` (when set) overrides the session's
/// recorded mode for this turn only, without persisting it. Scheduled tasks
/// use it to apply the schedule's own mode to an existing session.
pub(crate) fn scope_detached_with_mode<T>(
    session_id: &str,
    mode: Option<PermissionMode>,
    fut: impl Future<Output = T>,
) -> impl Future<Output = T> {
    let connection = detached_connection(session_id, mode);
    scope(session_id, connection, fut)
}

fn detached_connection(
    session_id: &str,
    override_mode: Option<PermissionMode>,
) -> Option<Arc<PermissionConnection>> {
    let (mode, pinned) = match override_mode {
        Some(mode) => (mode, true),
        None => (super::permission_modes::effective_mode(session_id)?, false),
    };
    let (events, _) = mpsc::unbounded_channel();
    let connection = PermissionConnection::new_with_options(events, mode, false);
    {
        let mut state = connection.state.lock().unwrap_or_else(|e| e.into_inner());
        state.detached = true;
        // A pinned override ignores later session changes for this turn.
        state.session_scoped = !pinned;
    }
    Some(Arc::new(connection))
}

fn check_mode_policy(mode: PermissionMode, tool_name: &str) -> Result<()> {
    if mode == PermissionMode::Plan && is_plan_blocked_delegation_tool(tool_name) {
        bail!(
            "Blocked by Plan mode (read-only): delegation tool '{tool_name}' is not allowed while planning. Finish the plan and call `exit_plan_mode` to request approval and switch into an execution mode."
        );
    }
    let class = classify_tool(tool_name);
    match (mode, class) {
        (PermissionMode::Plan, ToolPermissionClass::Edit | ToolPermissionClass::Command) => {
            bail!("Blocked by Plan mode (read-only): tool '{tool_name}' is not allowed")
        }
        (
            PermissionMode::Orchestrator,
            ToolPermissionClass::Edit | ToolPermissionClass::Command,
        ) if !is_orchestrator_allowed_bash_tool(tool_name) => {
            bail!(
                "Blocked by Orchestrator mode: delegate workspace edits and restricted tools to a swarm worker using the `swarm` tool (action: \"spawn\") (tool '{tool_name}' is blocked)"
            )
        }
        _ => Ok(()),
    }
}

pub(crate) fn mode_label(mode: PermissionMode) -> &'static str {
    match mode {
        PermissionMode::Default => "Ask",
        PermissionMode::AcceptEdits => "Auto-edit",
        PermissionMode::Plan => "Plan",
        PermissionMode::FullManage => "Full Manage",
        PermissionMode::Orchestrator => "Orchestrator",
    }
}

fn requires_prompt(mode: PermissionMode, class: ToolPermissionClass) -> bool {
    match mode {
        PermissionMode::FullManage | PermissionMode::Plan | PermissionMode::Orchestrator => false,
        PermissionMode::AcceptEdits => matches!(class, ToolPermissionClass::Command),
        PermissionMode::Default => {
            matches!(
                class,
                ToolPermissionClass::Edit | ToolPermissionClass::Command
            )
        }
    }
}

/// Authorize a tool call against the active `PermissionMode`, prompting the client
/// when interactive approval is required.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) async fn authorize(session_id: &str, tool_name: &str, input: &Value) -> Result<()> {
    authorize_with_working_dir(session_id, tool_name, input, None).await
}

/// Authorize a tool call with its workspace directory so shell risk assessment
/// (`assess_tool_risk_tier`) can evaluate paths relative to the workspace.
pub(crate) async fn authorize_with_working_dir(
    session_id: &str,
    tool_name: &str,
    input: &Value,
    working_dir: Option<std::path::PathBuf>,
) -> Result<()> {
    let Some(connection) = client(session_id) else {
        return Ok(());
    };
    connection
        .authorize_tool(session_id, tool_name, input, working_dir)
        .await
}

struct PendingPermission {
    session_id: String,
    answer: oneshot::Sender<PermissionDecision>,
}

struct PermissionState {
    closed: bool,
    interactive_prompts: bool,
    /// Follow the session's recorded mode. True for clients that negotiated
    /// permission prompts and for detached turns. Legacy sockets (the TUI,
    /// older SDKs) keep their own connection mode so a mode picked in
    /// Desktop never silently restricts a terminal with no mode UI.
    session_scoped: bool,
    /// Created by the daemon for a turn with no client (worker, schedule,
    /// recovery). Approvals route to an attached client or fail closed.
    detached: bool,
    mode: PermissionMode,
    default_mode: PermissionMode,
    mode_explicitly_set: bool,
    tools_invalidated: bool,
    session_allowed_tools: HashSet<(String, String)>,
    pending: HashMap<String, PendingPermission>,
    on_tool_mode_transition: Option<ModeTransitionHook>,
}

/// Per-connection permission gate supporting all 5 local permission modes and
/// non-blocking interactive `PermissionRequest` / `PermissionResponse` exchanges.
pub struct PermissionConnection {
    events: mpsc::UnboundedSender<ServerEvent>,
    state: Mutex<PermissionState>,
}

impl PermissionConnection {
    /// Create a permission gate for a client that opted into interactive prompts
    /// (`supports_permissions: true`), defaulting to `PermissionMode::Default` (Ask).
    #[allow(dead_code)]
    pub fn new(events: mpsc::UnboundedSender<ServerEvent>) -> Self {
        Self::new_with_options(events, PermissionMode::Default, true)
    }

    /// Create an interactive permission gate starting in an explicit initial mode
    /// (used by local CLI TUI turns starting in `FullManage`).
    pub fn new_interactive_with_mode(
        events: mpsc::UnboundedSender<ServerEvent>,
        mode: PermissionMode,
    ) -> Self {
        Self::new_with_options(events, mode, true)
    }

    /// Create a backward-compatible non-blocking gate for clients that have not
    /// negotiated `supports_permissions`. Defaults to `FullManage` until explicitly
    /// changed via `set_mode`, and never blocks awaiting interactive prompts.
    pub(crate) fn new_non_interactive(events: mpsc::UnboundedSender<ServerEvent>) -> Self {
        Self::new_with_options(events, PermissionMode::FullManage, false)
    }

    /// Create a detached non-interactive gate pinned to an explicit mode (used
    /// when `rayu run --permission-mode <mode>` is supplied). Modes that require
    /// human approval (`Default` / Ask) fail closed because no interactive client
    /// is attached, while `AcceptEdits` and `FullManage` explicitly authorize
    /// workspace edits.
    pub fn new_headless_with_mode(
        events: mpsc::UnboundedSender<ServerEvent>,
        mode: PermissionMode,
    ) -> Self {
        let conn = Self::new_with_options(events, mode, false);
        {
            let mut state = conn.state.lock().unwrap_or_else(|e| e.into_inner());
            state.detached = true;
            state.session_scoped = false;
            state.mode_explicitly_set = true;
        }
        conn
    }

    fn new_with_options(
        events: mpsc::UnboundedSender<ServerEvent>,
        mode: PermissionMode,
        interactive_prompts: bool,
    ) -> Self {
        Self {
            events,
            state: Mutex::new(PermissionState {
                closed: false,
                interactive_prompts,
                session_scoped: interactive_prompts,
                detached: false,
                mode,
                default_mode: mode,
                mode_explicitly_set: false,
                tools_invalidated: false,
                session_allowed_tools: HashSet::new(),
                pending: HashMap::new(),
                on_tool_mode_transition: None,
            }),
        }
    }

    /// Register a post-transition async hook invoked when a tool transitions the
    /// session permission mode mid-turn.
    pub(crate) fn set_mode_transition_hook(&self, hook: ModeTransitionHook) {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .on_tool_mode_transition = Some(hook);
    }

    fn mode_transition_hook(&self) -> Option<ModeTransitionHook> {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .on_tool_mode_transition
            .clone()
    }

    /// Update whether this connection can answer interactive permission prompts
    /// (called on `Subscribe`). If the user has not explicitly chosen a mode yet,
    /// interactive clients use `default_mode.unwrap_or(PermissionMode::Default)`
    /// and non-interactive clients default to `FullManage`.
    pub(crate) fn configure_interactive(
        &self,
        enabled: bool,
        default_mode: Option<PermissionMode>,
    ) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.interactive_prompts = enabled;
        state.session_scoped = enabled;
        state.default_mode = if enabled {
            default_mode.unwrap_or(PermissionMode::Default)
        } else {
            PermissionMode::FullManage
        };
        if !state.mode_explicitly_set {
            state.mode = state.default_mode;
        }
    }

    #[cfg(test)]
    pub(crate) fn mode(&self) -> PermissionMode {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).mode
    }

    /// Connection's own configured mode (without consulting session-wide state).
    pub(crate) fn own_mode(&self) -> PermissionMode {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).mode
    }

    /// Effective mode for `session_id`:
    /// 1. Explicit session mode (`SetPermissionMode`) wins for all session-scoped clients.
    /// 2. Otherwise, when multiple interactive UIs coexist without an explicit override,
    ///    retain the most restrictive mode across all attached live prompters (`SEC-3`) so
    ///    attaching a `FullManage` CLI never silently escalates a `Default` Ask session.
    pub(crate) fn mode_for(&self, session_id: &str) -> PermissionMode {
        let (session_scoped, own) = {
            let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            (state.session_scoped, state.mode)
        };
        if !session_scoped
            && (self.is_detached() || !super::permission_modes::is_worker(session_id))
        {
            // Even a legacy non-interactive client must respect an interactively
            // governed session if interactive peers are attached (`SEC-3`).
            if !self.is_detached() && super::permission_modes::has_live_prompter(session_id) {
                return super::permission_modes::mode(session_id).unwrap_or_else(|| {
                    super::permission_modes::most_restrictive_attached_mode(session_id, own)
                });
            }
            return own;
        }
        super::permission_modes::mode(session_id).unwrap_or_else(|| {
            super::permission_modes::most_restrictive_attached_mode(session_id, own)
        })
    }

    pub(crate) fn is_interactive(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .interactive_prompts
    }

    pub(crate) fn follows_session_mode(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .session_scoped
    }

    fn is_detached(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .detached
    }

    /// Whether this connection can still deliver and answer a prompt.
    pub(crate) fn can_prompt(&self) -> bool {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.interactive_prompts && !state.closed && !self.events.is_closed()
    }

    pub fn set_mode(&self, mode: PermissionMode) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.mode = mode;
        state.mode_explicitly_set = true;
        state.tools_invalidated = true;
    }

    pub(crate) fn clear_tools_invalidated(&self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.tools_invalidated = false;
    }

    pub(crate) fn take_tools_invalidated(&self) -> bool {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        std::mem::take(&mut state.tools_invalidated)
    }

    /// Create a fresh permission gate for a newly attached session on the same
    /// connection, preserving negotiated interactive capability, connection default
    /// mode, and per-session `AllowAlways` rules while resetting session-specific
    /// overrides so Session A's mode never leaks onto Session B.
    pub(crate) fn fork_for_new_session(&self, events: mpsc::UnboundedSender<ServerEvent>) -> Self {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        Self {
            events,
            state: Mutex::new(PermissionState {
                closed: false,
                interactive_prompts: state.interactive_prompts,
                session_scoped: state.session_scoped,
                detached: state.detached,
                mode: state.default_mode,
                default_mode: state.default_mode,
                mode_explicitly_set: false,
                tools_invalidated: false,
                session_allowed_tools: state.session_allowed_tools.clone(),
                pending: HashMap::new(),
                on_tool_mode_transition: state.on_tool_mode_transition.clone(),
            }),
        }
    }

    /// Deny and release every pending permission prompt immediately on disconnect.
    pub fn close(&self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.closed = true;
        for (_, pending) in state.pending.drain() {
            let _ = pending.answer.send(PermissionDecision::Deny);
        }
    }

    /// Resolve a pending `PermissionRequest` from the client fast path without
    /// acquiring the `Agent` mutex.
    pub fn respond(
        &self,
        session_id: &str,
        request_id: &str,
        decision: PermissionDecision,
    ) -> Result<()> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let matches = state
            .pending
            .get(request_id)
            .is_some_and(|pending| pending.session_id == session_id);
        if !matches {
            bail!("Unknown or closed permission request");
        }
        let pending = state
            .pending
            .remove(request_id)
            .context("Unknown or closed permission request")?;
        pending
            .answer
            .send(decision)
            .map_err(|_| anyhow!("Permission request was cancelled"))
    }

    pub(crate) async fn authorize_tool(
        &self,
        session_id: &str,
        tool_name: &str,
        input: &Value,
        working_dir: Option<std::path::PathBuf>,
    ) -> Result<()> {
        let mode = self.mode_for(session_id);
        check_mode_policy(mode, tool_name)?;
        let class = classify_tool(tool_name);
        if !requires_prompt(mode, class) {
            return Ok(());
        }
        if !self.is_interactive() {
            // This turn has no client of its own that can answer. Swarm
            // workers and detached turns (scheduled tasks, recovery) with a
            // recorded mode route the approval to a client attached to the
            // session or its coordinator, and fail closed when nobody can
            // approve. Legacy sockets keep their non-blocking behavior.
            if !self.is_detached()
                && !super::permission_modes::is_worker(session_id)
                && !super::permission_modes::has_live_prompter(session_id)
            {
                return Ok(());
            }
            if let Some((approver_session, approver)) =
                super::permission_modes::approver_for(session_id)
            {
                let label = crate::id::extract_session_name(session_id)
                    .map(str::to_string)
                    .unwrap_or_else(|| session_id.chars().take(12).collect());
                return approver
                    .prompt(
                        &approver_session,
                        session_id,
                        tool_name,
                        input,
                        working_dir,
                        Some(&label),
                    )
                    .await;
            }
            bail!(
                "Denied: '{tool_name}' needs approval in {} mode, and no attached client can approve it",
                mode_label(mode)
            );
        }
        self.prompt(session_id, session_id, tool_name, input, working_dir, None)
            .await
    }

    /// Raise an interactive `PermissionRequest` on this connection and wait
    /// for the decision. `prompt_session` is the session the client is
    /// attached to, and `origin_session` is the session whose turn wants to
    /// run the tool (they differ when a worker's approval is routed to its
    /// coordinator). `AllowAlways` is remembered per origin session.
    async fn prompt(
        &self,
        prompt_session: &str,
        origin_session: &str,
        tool_name: &str,
        input: &Value,
        working_dir: Option<std::path::PathBuf>,
        worker_label: Option<&str>,
    ) -> Result<()> {
        let tool_key = (
            origin_session.to_string(),
            canonical_tool_key(origin_session, tool_name),
        );

        let (request_id, description, receiver) = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if state.session_allowed_tools.contains(&tool_key) {
                return Ok(());
            }
            if state.closed || self.events.is_closed() {
                bail!("Denied by user: permission client disconnected");
            }
            let request_id = crate::id::new_id("perm");
            let mut description = describe_tool_call(tool_name, input);
            if let Some(label) = worker_label {
                description = format!("Worker {label}: {description}");
            }
            let risk_tier =
                Some(super::assess_tool_risk_tier(tool_name, input, working_dir).to_string());
            let (tx, rx) = oneshot::channel();
            self.events
                .send(ServerEvent::PermissionRequest {
                    session_id: prompt_session.to_string(),
                    request_id: request_id.clone(),
                    tool_name: tool_name.to_string(),
                    description: description.clone(),
                    input: input.clone(),
                    risk_tier,
                })
                .map_err(|_| anyhow!("Denied by user: permission client disconnected"))?;
            state.pending.insert(
                request_id.clone(),
                PendingPermission {
                    session_id: prompt_session.to_string(),
                    answer: tx,
                },
            );
            (request_id, description, rx)
        };

        let summary = if description.starts_with(tool_name) {
            description
        } else {
            format!("{tool_name}: {description}")
        };
        let _attention_guard = crate::server::attention_registry::register_attention(
            prompt_session,
            crate::protocol::AgentAttention {
                kind: crate::protocol::AgentAttentionKind::Permission,
                summary,
                request_id: Some(request_id.clone()),
                since_epoch_ms: None,
            },
        );
        let _guard = PendingPermissionGuard {
            connection: self,
            request_id,
        };
        let decision = receiver.await.unwrap_or(PermissionDecision::Deny);
        match decision {
            PermissionDecision::Allow => Ok(()),
            PermissionDecision::AllowAlways => {
                let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                state.session_allowed_tools.insert(tool_key);
                Ok(())
            }
            PermissionDecision::Deny => bail!("Denied by user"),
        }
    }
}

struct PendingPermissionGuard<'a> {
    connection: &'a PermissionConnection,
    request_id: String,
}

impl Drop for PendingPermissionGuard<'_> {
    fn drop(&mut self) {
        let mut state = self
            .connection
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        state.pending.remove(&self.request_id);
    }
}

fn describe_tool_call(tool_name: &str, input: &Value) -> String {
    if let Some(cmd) = input.get("command").and_then(Value::as_str) {
        return format!("Run `{}`", truncate_chars(cmd.trim(), 140));
    }
    for key in ["file_path", "notebook_path", "path", "target_path", "url"] {
        if let Some(val) = input.get(key).and_then(Value::as_str)
            && !val.trim().is_empty()
        {
            if key == "notebook_path"
                && let Some(cell_id) = input
                    .get("cell_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            {
                return format!("{tool_name} {}@{cell_id}", truncate_chars(val.trim(), 120));
            }
            return format!("{tool_name} {}", truncate_chars(val.trim(), 140));
        }
    }
    if let Some(title) = input.get("title").and_then(Value::as_str)
        && !title.trim().is_empty()
    {
        return format!("{tool_name}: {}", truncate_chars(title.trim(), 140));
    }
    format!("Allow `{tool_name}`")
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    let mut chars = text.chars();
    let collected: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{collected}...")
    } else {
        collected
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn tool_classification_covers_all_four_classes() {
        for name in [
            "read",
            "read_file",
            "glob",
            "grep",
            "search_files",
            "ls",
            "list_files",
            "read_excel",
            "browser_snapshot",
            "list_templates",
            "memory",
            "todo",
            "todo_write",
            "codesearch",
            "session_search",
            "conversation_search",
        ] {
            assert_eq!(
                classify_tool(name),
                ToolPermissionClass::ReadOnly,
                "expected ReadOnly for {name}"
            );
        }

        for name in [
            "edit",
            "write",
            "patch",
            "apply_patch",
            "notebook_edit",
            "NotebookEdit",
            "write_excel",
            "create_powerpoint",
            "save_template",
        ] {
            assert_eq!(
                classify_tool(name),
                ToolPermissionClass::Edit,
                "expected Edit for {name}"
            );
        }

        for name in ["skill_manage", "mcp_search", "integration_tools"] {
            assert_eq!(
                classify_tool(name),
                ToolPermissionClass::ReadOnly,
                "expected ReadOnly for {name}"
            );
        }

        for name in [
            "subagent",
            "swarm",
            "task",
            "plan",
            "plan_status",
            "ask_user_question",
            "batch",
            "codemode",
            "bg",
        ] {
            assert_eq!(
                classify_tool(name),
                ToolPermissionClass::Coordinate,
                "expected Coordinate for {name}"
            );
        }

        for name in [
            "bash",
            "shell",
            "run_command",
            "browser_navigate",
            "browser_click",
            "browser_type",
            "mcp__github__create_issue",
            "mcp_call",
            "mcp",
            "schedule",
        ] {
            assert_eq!(
                classify_tool(name),
                ToolPermissionClass::Command,
                "expected Command for {name}"
            );
        }
    }

    #[tokio::test]
    async fn plan_mode_hides_and_blocks_edit_and_command_tools() {
        let (tx, _rx) = mpsc::unbounded_channel();
        let conn = Arc::new(PermissionConnection::new(tx));
        conn.set_mode(PermissionMode::Plan);

        assert!(!is_tool_hidden_for_mode(PermissionMode::Plan, "read"));
        assert!(!is_tool_hidden_for_mode(PermissionMode::Plan, "read_excel"));
        assert!(!is_tool_hidden_for_mode(
            PermissionMode::Plan,
            "exit_plan_mode"
        ));
        assert!(is_tool_hidden_for_mode(PermissionMode::Plan, "swarm"));
        assert!(is_tool_hidden_for_mode(PermissionMode::Plan, "subagent"));
        assert!(is_tool_hidden_for_mode(PermissionMode::Plan, "task"));
        assert!(is_tool_hidden_for_mode(PermissionMode::Plan, "edit"));
        assert!(is_tool_hidden_for_mode(PermissionMode::Plan, "write"));
        assert!(is_tool_hidden_for_mode(PermissionMode::Plan, "write_excel"));
        assert!(is_tool_hidden_for_mode(
            PermissionMode::Plan,
            "create_powerpoint"
        ));
        assert!(is_tool_hidden_for_mode(PermissionMode::Plan, "bash"));
        assert!(is_tool_hidden_for_mode(
            PermissionMode::Plan,
            "browser_navigate"
        ));

        scope("s1", Some(conn.clone()), async {
            assert!(
                authorize("s1", "read", &json!({"path": "a.rs"}))
                    .await
                    .is_ok()
            );
            assert!(
                authorize("s1", "read_excel", &json!({"file_path": "a.xlsx"}))
                    .await
                    .is_ok()
            );
            assert!(
                authorize("s1", "exit_plan_mode", &json!({"plan": "steps"}))
                    .await
                    .is_ok()
            );
            for blocked in [
                "edit",
                "write",
                "bash",
                "write_excel",
                "create_powerpoint",
                "swarm",
                "subagent",
                "task",
            ] {
                let err = authorize("s1", blocked, &json!({})).await.unwrap_err();
                assert!(
                    err.to_string().contains("Blocked by Plan mode (read-only)"),
                    "unexpected error for {blocked}: {err}"
                );
            }
        })
        .await;
    }

    #[tokio::test]
    async fn orchestrator_mode_hides_direct_edits_and_allows_coordination_and_bash() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let conn = Arc::new(PermissionConnection::new(tx));
        conn.set_mode(PermissionMode::Orchestrator);

        for visible in [
            "read",
            "swarm",
            "subagent",
            "task",
            "bash",
            "shell",
            "shell_exec",
            "run_command",
            "Bash",
            "functions.bash",
            "functions.shell_exec",
        ] {
            assert!(
                !is_tool_hidden_for_mode(PermissionMode::Orchestrator, visible),
                "expected {visible} to be visible in Orchestrator mode"
            );
        }
        for hidden in [
            "edit",
            "write",
            "apply_patch",
            "notebook_edit",
            "browser",
            "browser_click",
            "open",
            "mcp",
            "mcp__github__create_issue",
        ] {
            assert!(
                is_tool_hidden_for_mode(PermissionMode::Orchestrator, hidden),
                "expected {hidden} to remain hidden in Orchestrator mode"
            );
        }

        scope("s1", Some(conn.clone()), async {
            assert!(authorize("s1", "read", &json!({})).await.is_ok());
            assert!(authorize("s1", "swarm", &json!({})).await.is_ok());
            assert!(authorize("s1", "subagent", &json!({})).await.is_ok());
            for allowed_shell in [
                "bash",
                "shell",
                "shell_exec",
                "run_command",
                "Bash",
                "functions.bash",
            ] {
                assert!(
                    authorize("s1", allowed_shell, &json!({"command": "echo ok"}))
                        .await
                        .is_ok(),
                    "expected {allowed_shell} to be allowed in Orchestrator mode"
                );
            }
            for blocked in ["edit", "write", "apply_patch", "browser_click", "mcp"] {
                let err = authorize("s1", blocked, &json!({})).await.unwrap_err();
                assert!(
                    err.to_string().contains("Blocked by Orchestrator mode"),
                    "unexpected error for {blocked}: {err}"
                );
            }
        })
        .await;
        assert!(
            rx.try_recv().is_err(),
            "Orchestrator mode must not emit interactive prompts for allowed bash calls"
        );

        let mut local_tools = vec![
            ToolDefinition::new("read", "read", json!({})),
            ToolDefinition::new("edit", "edit", json!({})),
            ToolDefinition::new("write", "write", json!({})),
            ToolDefinition::new("bash", "bash", json!({})),
            ToolDefinition::new("browser", "browser", json!({})),
            ToolDefinition::new("swarm", "swarm", json!({})),
        ];
        prepare_local_tools_for_mode(PermissionMode::Orchestrator, &mut local_tools);
        let local_names: Vec<&str> = local_tools.iter().map(|t| t.name.as_str()).collect();
        assert!(local_names.contains(&"read"));
        assert!(local_names.contains(&"bash"));
        assert!(local_names.contains(&"swarm"));
        assert!(!local_names.contains(&"edit"));
        assert!(!local_names.contains(&"write"));
        assert!(!local_names.contains(&"browser"));
    }

    #[tokio::test]
    async fn ask_mode_emits_permission_request_and_remembers_allow_always() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let conn = Arc::new(PermissionConnection::new(tx));
        assert_eq!(conn.mode(), PermissionMode::Default);

        // ReadOnly & Coordinate run immediately without prompting.
        scope("s1", Some(conn.clone()), async {
            authorize("s1", "read", &json!({"path": "Cargo.toml"}))
                .await
                .unwrap();
            authorize("s1", "swarm", &json!({})).await.unwrap();
        })
        .await;
        assert!(rx.try_recv().is_err());

        // Edit prompts and succeeds on Allow (does not cache).
        let worker = {
            let conn = conn.clone();
            tokio::spawn(async move {
                scope("s1", Some(conn), async {
                    authorize("s1", "edit", &json!({"file_path": "src/lib.rs"})).await
                })
                .await
            })
        };
        let Some(ServerEvent::PermissionRequest {
            session_id,
            request_id,
            tool_name,
            ..
        }) = rx.recv().await
        else {
            panic!("expected PermissionRequest for edit");
        };
        assert_eq!(session_id, "s1");
        assert_eq!(tool_name, "edit");
        conn.respond("s1", &request_id, PermissionDecision::Allow)
            .unwrap();
        worker.await.unwrap().unwrap();

        // Second Edit prompts again, AllowAlways caches it for the session.
        let worker2 = {
            let conn = conn.clone();
            tokio::spawn(async move {
                scope("s1", Some(conn), async {
                    authorize("s1", "edit", &json!({"file_path": "src/main.rs"})).await
                })
                .await
            })
        };
        let Some(ServerEvent::PermissionRequest { request_id, .. }) = rx.recv().await else {
            panic!("expected second PermissionRequest for edit");
        };
        conn.respond("s1", &request_id, PermissionDecision::AllowAlways)
            .unwrap();
        worker2.await.unwrap().unwrap();

        // Third Edit succeeds immediately with zero prompts on s1.
        scope("s1", Some(conn.clone()), async {
            authorize("s1", "edit", &json!({"file_path": "src/other.rs"})).await
        })
        .await
        .unwrap();
        assert!(rx.try_recv().is_err());

        // AllowAlways on s1 does not leak to a different session s2.
        let other_session_worker = {
            let conn = conn.clone();
            tokio::spawn(async move {
                scope("s2", Some(conn), async {
                    authorize("s2", "edit", &json!({"file_path": "src/s2.rs"})).await
                })
                .await
            })
        };
        let Some(ServerEvent::PermissionRequest {
            session_id: s2_id,
            request_id: s2_req_id,
            ..
        }) = rx.recv().await
        else {
            panic!("expected PermissionRequest for edit on session s2");
        };
        assert_eq!(s2_id, "s2");
        conn.respond("s2", &s2_req_id, PermissionDecision::Allow)
            .unwrap();
        other_session_worker.await.unwrap().unwrap();

        // Deny returns an error and does not cache.
        let worker3 = {
            let conn = conn.clone();
            tokio::spawn(async move {
                scope("s1", Some(conn), async {
                    authorize("s1", "bash", &json!({"command": "rm -rf /tmp/foo"})).await
                })
                .await
            })
        };
        let Some(ServerEvent::PermissionRequest { request_id, .. }) = rx.recv().await else {
            panic!("expected PermissionRequest for bash");
        };
        conn.respond("s1", &request_id, PermissionDecision::Deny)
            .unwrap();
        let err = worker3.await.unwrap().unwrap_err();
        assert!(err.to_string().contains("Denied by user"));
    }

    #[tokio::test]
    async fn accept_edits_auto_allows_writes_but_prompts_for_bash() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let conn = Arc::new(PermissionConnection::new(tx));
        conn.set_mode(PermissionMode::AcceptEdits);

        // Edit tools run without prompting.
        scope("s1", Some(conn.clone()), async {
            authorize("s1", "write", &json!({"file_path": "a.txt"}))
                .await
                .unwrap();
            authorize("s1", "edit", &json!({"file_path": "a.txt"}))
                .await
                .unwrap();
            authorize("s1", "write_excel", &json!({"file_path": "a.xlsx"}))
                .await
                .unwrap();
            authorize("s1", "create_powerpoint", &json!({"title": "Deck"}))
                .await
                .unwrap();
        })
        .await;
        assert!(rx.try_recv().is_err());

        // Bash prompts for approval.
        let worker = {
            let conn = conn.clone();
            tokio::spawn(async move {
                scope("s1", Some(conn), async {
                    authorize("s1", "bash", &json!({"command": "cargo test"})).await
                })
                .await
            })
        };
        let Some(ServerEvent::PermissionRequest {
            request_id,
            tool_name,
            description,
            ..
        }) = rx.recv().await
        else {
            panic!("expected PermissionRequest for bash in accept_edits mode");
        };
        assert_eq!(tool_name, "bash");
        assert!(description.contains("cargo test"));
        conn.respond("s1", &request_id, PermissionDecision::Allow)
            .unwrap();
        worker.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn full_manage_auto_allows_all_non_interactive_tools() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let conn = Arc::new(PermissionConnection::new(tx));
        conn.set_mode(PermissionMode::FullManage);

        scope("s1", Some(conn.clone()), async {
            for tool in [
                "read",
                "edit",
                "write",
                "bash",
                "write_excel",
                "create_powerpoint",
                "browser_navigate",
                "swarm",
            ] {
                authorize("s1", tool, &json!({})).await.unwrap();
            }
        })
        .await;
        assert!(rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn disconnect_denies_pending_permission_without_hang() {
        const SESSION_ID: &str = "s1-disconnect-attention";
        let (tx, mut rx) = mpsc::unbounded_channel();
        let conn = Arc::new(PermissionConnection::new(tx));

        let worker = {
            let conn = conn.clone();
            tokio::spawn(async move {
                scope(SESSION_ID, Some(conn), async {
                    authorize(SESSION_ID, "bash", &json!({"command": "echo hi"})).await
                })
                .await
            })
        };

        let Some(ServerEvent::PermissionRequest { request_id, .. }) = rx.recv().await else {
            panic!("expected PermissionRequest");
        };
        let attention = crate::server::attention_registry::primary_for_session(SESSION_ID)
            .expect("permission prompt must register attention");
        assert_eq!(
            attention.kind,
            crate::protocol::AgentAttentionKind::Permission
        );
        assert_eq!(attention.request_id.as_deref(), Some(request_id.as_str()));
        conn.close();

        let result = tokio::time::timeout(std::time::Duration::from_secs(2), worker)
            .await
            .expect("disconnect must unblock pending permission without hanging")
            .unwrap();
        assert!(result.unwrap_err().to_string().contains("Denied by user"));
        assert!(
            crate::server::attention_registry::primary_for_session(SESSION_ID).is_none(),
            "disconnect must clear permission attention via RAII drop"
        );
        assert!(
            conn.respond(SESSION_ID, &request_id, PermissionDecision::Allow)
                .is_err()
        );
    }

    #[tokio::test]
    async fn non_interactive_client_stays_non_blocking_while_enforcing_plan_mode() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let conn = Arc::new(PermissionConnection::new_non_interactive(tx));

        // Legacy client never blocks by default.
        scope("s1", Some(conn.clone()), async {
            authorize("s1", "edit", &json!({})).await.unwrap();
            authorize("s1", "bash", &json!({})).await.unwrap();
        })
        .await;
        assert!(rx.try_recv().is_err());

        // Switching to Plan still blocks Edit & Command without hanging.
        conn.set_mode(PermissionMode::Plan);
        scope("s1", Some(conn.clone()), async {
            assert!(authorize("s1", "read", &json!({})).await.is_ok());
            assert!(authorize("s1", "edit", &json!({})).await.is_err());
            assert!(authorize("s1", "bash", &json!({})).await.is_err());
        })
        .await;
        assert!(rx.try_recv().is_err());
    }

    fn sid(prefix: &str) -> String {
        crate::id::new_id(prefix)
    }

    #[tokio::test]
    async fn session_mode_set_by_one_client_applies_to_another() {
        let session = sid("gate-shared");
        let (tx_a, _rx_a) = mpsc::unbounded_channel();
        let (tx_b, _rx_b) = mpsc::unbounded_channel();
        let desktop = Arc::new(PermissionConnection::new(tx_a));
        let vscode = Arc::new(PermissionConnection::new(tx_b));

        assert!(apply_mode_change(&desktop, &session, PermissionMode::Plan));
        scope(&session, Some(vscode.clone()), async {
            let err = authorize(&session, "write", &json!({})).await.unwrap_err();
            assert!(err.to_string().contains("Blocked by Plan mode"));
        })
        .await;

        // A legacy TUI socket keeps its own mode and is not restricted.
        let (tx_c, _rx_c) = mpsc::unbounded_channel();
        let tui = Arc::new(PermissionConnection::new_non_interactive(tx_c));
        assert!(!apply_mode_change(
            &tui,
            &session,
            PermissionMode::FullManage
        ));
        assert_eq!(
            super::super::permission_modes::mode(&session),
            Some(PermissionMode::Plan)
        );
        scope(&session, Some(tui), async {
            authorize(&session, "write", &json!({})).await.unwrap();
        })
        .await;
    }

    #[tokio::test]
    async fn plan_coordinator_worker_is_blocked_without_a_client() {
        let coordinator = sid("gate-plan-coord");
        let worker = sid("gate-plan-worker");
        super::super::permission_modes::set_mode(&coordinator, PermissionMode::Plan);
        super::super::permission_modes::inherit_for_worker(&coordinator, &worker);

        scope_detached(&worker, async {
            let err = validate_mode_allows(&worker, "write").unwrap_err();
            assert!(err.to_string().contains("Blocked by Plan mode"));
            assert!(authorize(&worker, "read", &json!({})).await.is_ok());
        })
        .await;
    }

    #[tokio::test]
    async fn orchestrator_worker_can_edit_without_prompting() {
        let coordinator = sid("gate-orch-coord");
        let worker = sid("gate-orch-worker");
        super::super::permission_modes::set_mode(&coordinator, PermissionMode::Orchestrator);
        super::super::permission_modes::inherit_for_worker(&coordinator, &worker);

        scope_detached(&worker, async {
            authorize(&worker, "write", &json!({})).await.unwrap();
            authorize(&worker, "bash", &json!({"command": "ls"}))
                .await
                .unwrap();
        })
        .await;
    }

    #[tokio::test]
    async fn ask_worker_routes_approval_to_coordinator_client() {
        let coordinator = sid("gate-ask-coord");
        let worker = sid("session_otter");
        super::super::permission_modes::set_mode(&coordinator, PermissionMode::Default);
        super::super::permission_modes::inherit_for_worker(&coordinator, &worker);

        // Nobody attached yet: fail closed instead of running unreviewed.
        let denied = scope_detached(&worker, async {
            authorize(&worker, "bash", &json!({"command": "ls"})).await
        })
        .await
        .unwrap_err();
        assert!(
            denied.to_string().contains("no attached client"),
            "{denied}"
        );

        let (tx, mut rx) = mpsc::unbounded_channel();
        let desktop = Arc::new(PermissionConnection::new(tx));
        super::super::permission_modes::register_prompter(&coordinator, &desktop);

        let worker_for_task = worker.clone();
        let pending = tokio::spawn(async move {
            scope_detached(&worker_for_task, async {
                authorize(&worker_for_task, "bash", &json!({"command": "cargo test"})).await
            })
            .await
        });
        let Some(ServerEvent::PermissionRequest {
            session_id,
            request_id,
            description,
            ..
        }) = rx.recv().await
        else {
            panic!("expected routed PermissionRequest");
        };
        assert_eq!(session_id, coordinator, "prompt shows on the coordinator");
        assert!(description.starts_with("Worker "), "{description}");
        desktop
            .respond(&coordinator, &request_id, PermissionDecision::Allow)
            .unwrap();
        pending.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn observed_default_mode_detached_turn_fails_closed_without_client() {
        let session = sid("gate-observed-default");
        super::super::permission_modes::observe_effective_mode(&session, PermissionMode::Default);

        let err = scope_detached(&session, async {
            authorize(&session, "bash", &json!({"command": "echo hi"})).await
        })
        .await
        .unwrap_err();
        assert!(
            err.to_string().contains("no attached client"),
            "observed Default mode must not fail open in detached turns: {err}"
        );
    }

    #[tokio::test]
    async fn plan_mode_notice_records_entry_for_the_exit_notice() {
        let session = sid("gate-plan-notice");
        let (tx, _rx) = mpsc::unbounded_channel();
        let conn = Arc::new(PermissionConnection::new(tx));
        conn.set_mode(PermissionMode::Plan);

        scope(&session, Some(conn.clone()), async {
            assert!(
                take_mode_notice(&session).is_none(),
                "Plan guidance belongs in the provider request"
            );
            assert!(take_mode_notice(&session).is_none());

            conn.set_mode(PermissionMode::Default);
            let notice = take_mode_notice(&session).expect("leaving Plan emits an exit notice");
            assert!(notice.contains("Permission mode is now Ask"));
            assert!(take_mode_notice(&session).is_none());
        })
        .await;
    }

    #[tokio::test]
    async fn orchestrator_mode_notice_records_entry_for_exit_and_blocks_point_to_swarm_spawn() {
        let session = sid("gate-orch-notice");
        let (tx, _rx) = mpsc::unbounded_channel();
        let conn = Arc::new(PermissionConnection::new(tx));
        conn.set_mode(PermissionMode::Orchestrator);

        scope(&session, Some(conn.clone()), async {
            assert!(
                take_mode_notice(&session).is_none(),
                "Orchestrator guidance belongs in the provider system prompt"
            );
            let err = authorize(&session, "edit", &json!({})).await.unwrap_err();
            let msg = err.to_string();
            assert!(msg.contains("Blocked by Orchestrator mode"), "{msg}");
            assert!(msg.contains("swarm") && msg.contains("spawn"), "{msg}");

            conn.set_mode(PermissionMode::FullManage);
            let notice =
                take_mode_notice(&session).expect("leaving Orchestrator emits an exit notice");
            assert!(notice.contains("Permission mode is now Full Manage"));
            assert!(take_mode_notice(&session).is_none());
        })
        .await;
    }

    #[tokio::test]
    async fn configure_interactive_honors_optional_default_mode_and_tool_transition_emits_event() {
        let session = sid("gate-cli-default-and-transition");
        let (tx, mut rx) = mpsc::unbounded_channel();
        let conn = Arc::new(PermissionConnection::new_non_interactive(tx));
        conn.configure_interactive(true, Some(PermissionMode::FullManage));
        assert_eq!(conn.mode_for(&session), PermissionMode::FullManage);

        // Omitting default_mode still defaults interactive connections to Default (Ask).
        let (tx2, _rx2) = mpsc::unbounded_channel();
        let desktop_conn = Arc::new(PermissionConnection::new_non_interactive(tx2));
        desktop_conn.configure_interactive(true, None);
        assert_eq!(desktop_conn.mode_for(&session), PermissionMode::Default);

        // Verify transition_mode_from_tool updates mode, invalidates tools, emits event, and runs hook.
        let hook_seen = Arc::new(Mutex::new(None::<(String, PermissionMode)>));
        let hook_seen_clone = Arc::clone(&hook_seen);
        conn.set_mode_transition_hook(Arc::new(move |sid, mode| {
            let hook_seen = Arc::clone(&hook_seen_clone);
            Box::pin(async move {
                *hook_seen.lock().unwrap() = Some((sid, mode));
            })
        }));

        conn.set_mode(PermissionMode::Plan);
        let _ = take_tools_invalidated(&session);

        scope(&session, Some(conn.clone()), async {
            transition_mode_from_tool(&session, PermissionMode::Orchestrator)
                .await
                .unwrap();
            assert_eq!(current_mode(&session), Some(PermissionMode::Orchestrator));
            assert!(take_tools_invalidated(&session));
        })
        .await;

        let event = rx.try_recv().expect("expected PermissionModeChanged event");
        assert!(matches!(
            event,
            ServerEvent::PermissionModeChanged {
                session_id,
                mode: PermissionMode::Orchestrator,
            } if session_id == session
        ));
        assert_eq!(
            *hook_seen.lock().unwrap(),
            Some((session, PermissionMode::Orchestrator))
        );
    }

    #[test]
    fn fork_for_new_session_resets_mode_to_connection_default_without_leaking_prior_session() {
        let session_a = sid("gate-fork-session-a");
        let session_b = sid("gate-fork-session-b");
        let (tx_a, _rx_a) = mpsc::unbounded_channel();
        let conn_a = PermissionConnection::new_non_interactive(tx_a);
        conn_a.configure_interactive(true, Some(PermissionMode::FullManage));
        conn_a.set_mode(PermissionMode::Plan);
        assert_eq!(conn_a.mode_for(&session_a), PermissionMode::Plan);

        let (tx_b, _rx_b) = mpsc::unbounded_channel();
        let conn_b = conn_a.fork_for_new_session(tx_b);
        assert_eq!(
            conn_b.mode_for(&session_b),
            PermissionMode::FullManage,
            "forked CLI connection must reset to its FullManage default instead of leaking Session A's Plan mode"
        );

        let (tx_c, _rx_c) = mpsc::unbounded_channel();
        let desktop_conn = PermissionConnection::new_non_interactive(tx_c);
        desktop_conn.configure_interactive(true, None);
        desktop_conn.set_mode(PermissionMode::Orchestrator);
        let (tx_d, _rx_d) = mpsc::unbounded_channel();
        let desktop_fork = desktop_conn.fork_for_new_session(tx_d);
        assert_eq!(
            desktop_fork.mode_for(&sid("gate-fork-desktop-b")),
            PermissionMode::Default,
            "forked desktop connection must reset to Default instead of leaking Orchestrator mode"
        );
    }
}
