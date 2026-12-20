use super::ClientConnectionInfo;
use super::swarm_mutation_state::{
    PersistedSwarmMutationResponse, SwarmMutationRuntime, begin_or_replay, finish_request,
    request_key,
};
use super::turn_failover::process_reserved_locked_message_with_server_failover;
use super::{
    SessionInterruptQueues, SwarmEvent, SwarmEventType, SwarmMember, SwarmState, VersionedPlan,
    broadcast_swarm_plan, broadcast_swarm_status, create_headless_session, fanout_session_event,
    persist_swarm_state_for, record_swarm_event, record_swarm_event_for_session,
    remove_background_tool_signal, remove_session_channel_subscriptions, remove_session_from_swarm,
    remove_session_interrupt_queue, set_member_task_label, truncate_detail, update_member_status,
    update_member_status_with_report,
};
use crate::config::SwarmSpawnMode;
use crate::protocol::{NotificationType, ServerEvent};
use crate::provider::Provider;
use crate::session::Session;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex as StdMutex, OnceLock, Weak};
use std::time::Instant;
use tokio::sync::{Mutex, RwLock, broadcast, mpsc};

use super::SessionAgents;
type ChannelSubscriptions = Arc<RwLock<HashMap<String, HashMap<String, HashSet<String>>>>>;
type ClientConnections = Arc<RwLock<HashMap<String, ClientConnectionInfo>>>;

/// Serialize spawn admission through member registration within one swarm.
/// Without a reservation or lock, many recursive agents can all observe the same
/// free slot and burst past the configured limit before any child is registered.
/// Weak entries avoid retaining locks for swarms that are no longer active.
fn spawn_admission_lock(swarm_id: &str) -> Arc<Mutex<()>> {
    static LOCKS: OnceLock<StdMutex<HashMap<String, Weak<Mutex<()>>>>> = OnceLock::new();
    let locks = LOCKS.get_or_init(|| StdMutex::new(HashMap::new()));
    let mut locks = locks
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    locks.retain(|_, lock| lock.strong_count() > 0);
    if let Some(lock) = locks.get(swarm_id).and_then(Weak::upgrade) {
        return lock;
    }
    let lock = Arc::new(Mutex::new(()));
    locks.insert(swarm_id.to_string(), Arc::downgrade(&lock));
    lock
}

/// Look up the most recent terminal env snapshot for the live client connection
/// driving `session_id`, so spawn hooks target that client's terminal instead
/// of the long-lived server's stale startup env (#405). Prefers the most
/// recently seen connection when a session has more than one client attached.
async fn client_terminal_env_for_session(
    session_id: &str,
    client_connections: &ClientConnections,
) -> Vec<(String, String)> {
    let connections = client_connections.read().await;
    connections
        .values()
        .filter(|info| info.session_id == session_id && !info.terminal_env.is_empty())
        .max_by_key(|info| info.last_seen)
        .map(|info| info.terminal_env.clone())
        .unwrap_or_default()
}

fn create_visible_spawn_session(
    working_dir: Option<&str>,
    model_override: Option<&str>,
    provider_key_override: Option<&str>,
    route_api_method_override: Option<&str>,
    effort_override: Option<&str>,
    selfdev_requested: bool,
) -> anyhow::Result<(String, PathBuf)> {
    let cwd = working_dir
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));

    let mut session = Session::create(None, None);
    session.working_dir = Some(cwd.display().to_string());
    if let Some(model) = model_override {
        session.model = Some(model.to_string());
    }
    if let Some(provider_key) = provider_key_override {
        session.provider_key = Some(provider_key.to_string());
    }
    if let Some(route_api_method) = route_api_method_override
        .map(str::trim)
        .filter(|route| !route.is_empty())
    {
        session.route_api_method = Some(route_api_method.to_string());
    }
    if let Some(effort) = effort_override.map(str::trim).filter(|e| !e.is_empty()) {
        // Persisted effort is restored (and validated against the resolved
        // provider/model) by `restore_reasoning_effort_from_session` when the
        // headed client attaches to this session.
        session.reasoning_effort = Some(effort.to_string());
    }
    if selfdev_requested {
        session.set_canary("self-dev");
    }
    // The headed client attaches in a separate process and must find the
    // prepared model/provider/effort on disk, so bypass the untouched-session
    // save gate from 783c979a0.
    session.save_prepared()?;

    Ok((session.id.clone(), cwd))
}

async fn resolve_spawn_working_dir(
    requested_working_dir: Option<String>,
    req_session_id: &str,
    sessions: &SessionAgents,
    swarm_members: &Arc<RwLock<HashMap<String, SwarmMember>>>,
) -> Option<String> {
    if requested_working_dir
        .as_deref()
        .is_some_and(|dir| !dir.trim().is_empty())
    {
        return requested_working_dir;
    }

    if let Some(agent_dir) = {
        let agent_sessions = sessions.read().await;
        agent_sessions.get(req_session_id).and_then(|agent| {
            agent
                .try_lock()
                .ok()
                .and_then(|agent_guard| agent_guard.working_dir().map(str::to_string))
        })
    } && !agent_dir.trim().is_empty()
    {
        return Some(agent_dir);
    }

    if let Some(member_dir) = swarm_members
        .read()
        .await
        .get(req_session_id)
        .and_then(|member| member.working_dir.as_ref())
        .map(|dir| dir.display().to_string())
        .filter(|dir| !dir.trim().is_empty())
    {
        return Some(member_dir);
    }

    crate::session::Session::load(req_session_id)
        .ok()
        .and_then(|session| session.working_dir)
        .filter(|dir| !dir.trim().is_empty())
}

/// Launch a headed window for `session_id`, exporting the given spawn context
/// (`RAYU_SPAWN_KIND`, swarm/coordinator ids, ...) to spawn hooks and
/// spawned terminals so external programs can reroute the window.
fn spawn_visible_session_window_with_context(
    session_id: &str,
    cwd: &std::path::Path,
    selfdev_requested: bool,
    provider_key: Option<&str>,
    context: &crate::session_launch::SessionSpawnContext,
) -> anyhow::Result<bool> {
    let exe = crate::build::client_update_candidate(selfdev_requested)
        .map(|(path, _label)| path)
        .or_else(|| std::env::current_exe().ok())
        .unwrap_or_else(|| PathBuf::from("rayu"));
    if selfdev_requested {
        crate::session_launch::spawn_selfdev_in_new_terminal_with_context(
            &exe,
            session_id,
            cwd,
            provider_key,
            context,
        )
    } else {
        crate::session_launch::spawn_resume_in_new_terminal_with_context(
            &exe,
            session_id,
            cwd,
            provider_key,
            context,
        )
    }
}

#[path = "spawn_model_selection.rs"]
mod spawn_model_selection;
pub use spawn_model_selection::{
    CoordinatorSpawnIdentity, LegacySubagentModelConflict, SubagentModelDecision,
    SubagentModelFallbackReason, SubagentModelResolutionInput, SubagentModelSource,
    hosted_default_subagent_model_for_provider, is_rayu_hosted_route, provider_is_rayu_hosted,
    resolve_agent_subagent_model_decision, resolve_global_subagent_model_decision,
    resolve_requested_profile, resolve_session_subagent_model_decision,
    resolve_subagent_model_decision,
};
#[cfg(test)]
use spawn_model_selection::{
    resolve_coordinator_spawn_identity, resolve_swarm_spawn_selection, session_swarm_model,
};
use spawn_model_selection::{
    SwarmSpawnSelection, provider_key_for_spawn_model, resolve_coordinator_routing_context,
};

fn persist_headed_startup_message(session_id: &str, message: &str) {
    crate::logging::info(&format!(
        "Headed spawn: persisting startup submission for {session_id} (chars={}) to client-input handoff file",
        message.chars().count(),
    ));
    crate::client_input::save_startup_submission_for_session(
        session_id,
        message.to_string(),
        Vec::new(),
    );
}

fn clear_headed_startup_message(session_id: &str) {
    if let Ok(rayu_dir) = crate::storage::rayu_dir() {
        let path = rayu_dir.join(format!("client-input-{}", session_id));
        if let Err(error) = std::fs::remove_file(&path)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            crate::logging::warn(&format!(
                "Unable to remove prepared spawn file {}: {error}",
                path.display()
            ));
        }
    }
}

fn validate_agent_spawn_working_dir(
    requested: &str,
    coordinator_dir: Option<&str>,
) -> anyhow::Result<String> {
    let trimmed = requested.trim();
    if trimmed.is_empty() {
        anyhow::bail!("working_dir must not be empty");
    }
    if trimmed.contains(['\0', '\r', '\n']) {
        anyhow::bail!("working_dir contains invalid control characters");
    }
    let canonical_target = std::fs::canonicalize(trimmed).map_err(|error| {
        anyhow::anyhow!(
            "working_dir '{}' does not exist or cannot be resolved: {error}",
            trimmed
        )
    })?;
    if !canonical_target.is_dir() {
        anyhow::bail!("working_dir '{}' is not a directory", trimmed);
    }

    let mut allowed_roots: Vec<PathBuf> = Vec::new();
    if let Some(coord) = coordinator_dir.map(str::trim).filter(|dir| !dir.is_empty())
        && let Ok(coord_canon) = std::fs::canonicalize(coord)
    {
        if let Some(git_common) = super::git_common_dir_for(&coord_canon)
            && let Some(repo_parent) = git_common.parent()
            && let Ok(repo_canon) = std::fs::canonicalize(repo_parent)
        {
            allowed_roots.push(repo_canon);
        }
        allowed_roots.push(coord_canon);
    }
    if let Ok(rayu_dir) = crate::storage::rayu_dir() {
        let worktrees_root = rayu_dir.join("worktrees");
        if let Ok(worktrees_canon) = std::fs::canonicalize(&worktrees_root) {
            allowed_roots.push(worktrees_canon);
        } else if let Ok(rayu_canon) = std::fs::canonicalize(&rayu_dir) {
            allowed_roots.push(rayu_canon.join("worktrees"));
        }
    }

    if allowed_roots.is_empty()
        || !allowed_roots
            .iter()
            .any(|root| canonical_target.starts_with(root))
    {
        anyhow::bail!(
            "Refusing to spawn worker outside the coordinator workspace or ~/.rayu/worktrees: '{}'",
            canonical_target.display()
        );
    }

    Ok(canonical_target.display().to_string())
}

fn cleanup_prepared_visible_spawn_session(session_id: &str) {
    crate::session_env::remove_session_env(session_id);
    crate::tool::permission_modes::forget(session_id);
    clear_headed_startup_message(session_id);
    if let Ok(path) = crate::session::session_path(session_id)
        && let Err(error) = std::fs::remove_file(&path)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        crate::logging::warn(&format!(
            "Failed to clean prepared session file {}: {error}",
            path.display()
        ));
    }
    if let Ok(path) = crate::session::session_journal_path(session_id)
        && let Err(error) = std::fs::remove_file(&path)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        crate::logging::warn(&format!(
            "Failed to clean prepared session file {}: {error}",
            path.display()
        ));
    }
}

#[allow(clippy::too_many_arguments)]
fn prepare_visible_spawn_session<F>(
    working_dir: Option<&str>,
    model_override: Option<&str>,
    provider_key_override: Option<&str>,
    route_api_method_override: Option<&str>,
    effort_override: Option<&str>,
    selfdev_requested: bool,
    startup_message: Option<&str>,
    launch_visible: F,
) -> anyhow::Result<(String, bool)>
where
    F: FnOnce(&str, &std::path::Path, bool, Option<&str>) -> anyhow::Result<bool>,
{
    let provider_key = provider_key_for_spawn_model(model_override, provider_key_override);
    let (new_session_id, cwd) = create_visible_spawn_session(
        working_dir,
        model_override,
        provider_key.as_deref(),
        route_api_method_override,
        effort_override,
        selfdev_requested,
    )?;

    if let Some(message) = startup_message {
        persist_headed_startup_message(&new_session_id, message);
    }

    match launch_visible(
        &new_session_id,
        &cwd,
        selfdev_requested,
        provider_key.as_deref(),
    ) {
        Ok(launched) => {
            if !launched {
                cleanup_prepared_visible_spawn_session(&new_session_id);
            }
            Ok((new_session_id, launched))
        }
        Err(error) => {
            cleanup_prepared_visible_spawn_session(&new_session_id);
            Err(error)
        }
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "visible spawn registration updates swarm state, event history, and UI delivery metadata together"
)]
async fn register_visible_spawned_member(
    session_id: &str,
    swarm_id: &str,
    working_dir: Option<&str>,
    has_startup_message: bool,
    report_back_to_session_id: Option<&str>,
    swarm_members: &Arc<RwLock<HashMap<String, SwarmMember>>>,
    swarms_by_id: &Arc<RwLock<HashMap<String, HashSet<String>>>>,
    event_history: &Arc<RwLock<std::collections::VecDeque<SwarmEvent>>>,
    event_counter: &Arc<std::sync::atomic::AtomicU64>,
    swarm_event_tx: &broadcast::Sender<SwarmEvent>,
) {
    let (event_tx, _event_rx) = mpsc::unbounded_channel();
    let now = Instant::now();
    let friendly_name = crate::id::extract_session_name(session_id)
        .map(|name| name.to_string())
        .unwrap_or_else(|| session_id.to_string());
    let (status, detail) = if has_startup_message {
        ("running".to_string(), Some("startup queued".to_string()))
    } else {
        ("spawned".to_string(), Some("launching client".to_string()))
    };

    {
        let mut members = swarm_members.write().await;
        members.insert(
            session_id.to_string(),
            SwarmMember {
                session_id: session_id.to_string(),
                event_tx,
                event_txs: HashMap::new(),
                working_dir: working_dir.map(PathBuf::from),
                swarm_id: Some(swarm_id.to_string()),
                swarm_enabled: true,
                status,
                detail,
                task_label: None,
                friendly_name: Some(friendly_name),
                report_back_to_session_id: report_back_to_session_id.map(str::to_string),
                latest_completion_report: None,
                role: "agent".to_string(),
                joined_at: now,
                last_status_change: now,
                is_headless: false,
                output_tail: None,
                todo_progress: None,
                todo_items: Vec::new(),
                runtime: crate::protocol::SwarmMemberRuntime::default(),
            },
        );
    }

    {
        let mut swarms = swarms_by_id.write().await;
        swarms
            .entry(swarm_id.to_string())
            .or_insert_with(HashSet::new)
            .insert(session_id.to_string());
    }

    record_swarm_event_for_session(
        session_id,
        SwarmEventType::MemberChange {
            action: "joined".to_string(),
        },
        swarm_members,
        event_history,
        event_counter,
        swarm_event_tx,
    )
    .await;
    broadcast_swarm_status(swarm_id, swarm_members, swarms_by_id).await;
}

/// Resolve the reasoning effort for a spawned swarm worker (#1165).
///
/// The swarm tool no longer lets agents choose worker effort, so
/// `requested_effort` only arrives from direct protocol clients (SDK). It wins
/// when present, then the user's `agents.swarm_effort` config pin, and
/// otherwise workers run at [`DEFAULT_SWARM_WORKER_EFFORT`].
#[path = "spawn_policy.rs"]
mod spawn_policy;
use spawn_policy::inherit_coordinator_selection;
pub use spawn_policy::{is_clear_default_sentinel, is_inherit_sentinel};
pub(super) use spawn_policy::{resolve_swarm_spawn_effort, resolve_swarm_spawn_mode};
#[expect(
    clippy::too_many_arguments,
    reason = "server-side swarm spawning needs session, swarm state, provider, and event sinks together"
)]
pub(super) async fn admit_and_spawn_swarm_agent(
    id: u64,
    req_session_id: &str,
    lane_id: Option<String>,
    reassign: bool,
    working_dir: Option<String>,
    initial_message: Option<String>,
    spawn_mode: Option<SwarmSpawnMode>,
    requested_model: Option<String>,
    requested_effort: Option<String>,
    label: Option<String>,
    client_event_tx: &mpsc::UnboundedSender<ServerEvent>,
    sessions: &SessionAgents,
    global_session_id: &Arc<RwLock<String>>,
    provider_template: &Arc<dyn Provider>,
    swarm_members: &Arc<RwLock<HashMap<String, SwarmMember>>>,
    swarms_by_id: &Arc<RwLock<HashMap<String, HashSet<String>>>>,
    swarm_coordinators: &Arc<RwLock<HashMap<String, String>>>,
    swarm_plans: &Arc<RwLock<HashMap<String, VersionedPlan>>>,
    event_history: &Arc<RwLock<std::collections::VecDeque<SwarmEvent>>>,
    event_counter: &Arc<std::sync::atomic::AtomicU64>,
    swarm_event_tx: &broadcast::Sender<SwarmEvent>,
    mcp_pool: &Arc<crate::mcp::SharedMcpPool>,
    soft_interrupt_queues: &SessionInterruptQueues,
    client_connections: &ClientConnections,
) -> Result<String, Option<String>> {
    let admission_key = swarm_members
        .read()
        .await
        .get(req_session_id)
        .and_then(|member| member.swarm_id.clone())
        .unwrap_or_else(|| req_session_id.to_string());
    let admission_lock = spawn_admission_lock(&admission_key);
    let _admission_guard = admission_lock.lock().await;
    let Some(swarm_id) = ensure_spawn_coordinator_swarm(
        id,
        req_session_id,
        client_event_tx,
        swarm_members,
        swarms_by_id,
        swarm_coordinators,
        swarm_plans,
        crate::config::config().agents.swarm_max_concurrent_agents,
    )
    .await
    else {
        return Err(None);
    };
    spawn_swarm_agent_with_policy(
        req_session_id,
        &swarm_id,
        lane_id,
        reassign,
        working_dir,
        initial_message,
        spawn_mode,
        requested_model,
        requested_effort,
        label,
        None,
        None,
        true,
        sessions,
        global_session_id,
        provider_template,
        swarm_members,
        swarms_by_id,
        swarm_coordinators,
        swarm_plans,
        event_history,
        event_counter,
        swarm_event_tx,
        mcp_pool,
        soft_interrupt_queues,
        client_connections,
    )
    .await
    .map_err(|error| Some(error.to_string()))
}

#[expect(
    clippy::too_many_arguments,
    reason = "server-side swarm spawning needs session, swarm state, provider, and event sinks together"
)]
#[allow(dead_code)]
pub(super) async fn spawn_swarm_agent(
    req_session_id: &str,
    swarm_id: &str,
    lane_id: Option<String>,
    reassign: bool,
    working_dir: Option<String>,
    initial_message: Option<String>,
    spawn_mode: Option<SwarmSpawnMode>,
    requested_model: Option<String>,
    requested_effort: Option<String>,
    label: Option<String>,
    sessions: &SessionAgents,
    global_session_id: &Arc<RwLock<String>>,
    provider_template: &Arc<dyn Provider>,
    swarm_members: &Arc<RwLock<HashMap<String, SwarmMember>>>,
    swarms_by_id: &Arc<RwLock<HashMap<String, HashSet<String>>>>,
    swarm_coordinators: &Arc<RwLock<HashMap<String, String>>>,
    swarm_plans: &Arc<RwLock<HashMap<String, VersionedPlan>>>,
    event_history: &Arc<RwLock<std::collections::VecDeque<SwarmEvent>>>,
    event_counter: &Arc<std::sync::atomic::AtomicU64>,
    swarm_event_tx: &broadcast::Sender<SwarmEvent>,
    mcp_pool: &Arc<crate::mcp::SharedMcpPool>,
    soft_interrupt_queues: &SessionInterruptQueues,
    client_connections: &ClientConnections,
) -> anyhow::Result<String> {
    spawn_swarm_agent_with_policy(
        req_session_id,
        swarm_id,
        lane_id,
        reassign,
        working_dir,
        initial_message,
        spawn_mode,
        requested_model,
        requested_effort,
        label,
        None,
        None,
        true,
        sessions,
        global_session_id,
        provider_template,
        swarm_members,
        swarms_by_id,
        swarm_coordinators,
        swarm_plans,
        event_history,
        event_counter,
        swarm_event_tx,
        mcp_pool,
        soft_interrupt_queues,
        client_connections,
    )
    .await
}

fn apply_child_permission_mode(
    req_session_id: &str,
    child_session_id: &str,
    permission_mode_override: Option<crate::protocol::PermissionMode>,
) {
    let inherited =
        crate::tool::permission_modes::inherit_for_worker(req_session_id, child_session_id);
    if permission_mode_override == Some(crate::protocol::PermissionMode::Plan) {
        crate::tool::permission_modes::seed_child(
            req_session_id,
            child_session_id,
            crate::protocol::PermissionMode::Plan,
        );
    } else if let Some(pinned) = permission_mode_override
        && inherited.is_none()
    {
        crate::tool::permission_modes::seed_child(req_session_id, child_session_id, pinned);
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "server-side swarm spawning needs session, swarm state, provider, and event sinks together"
)]
async fn spawn_swarm_agent_with_policy(
    req_session_id: &str,
    swarm_id: &str,
    lane_id: Option<String>,
    reassign: bool,
    working_dir: Option<String>,
    initial_message: Option<String>,
    spawn_mode: Option<SwarmSpawnMode>,
    requested_model: Option<String>,
    requested_effort: Option<String>,
    label: Option<String>,
    friendly_name_override: Option<String>,
    permission_mode_override: Option<crate::protocol::PermissionMode>,
    enforce_agent_model_policy: bool,
    sessions: &SessionAgents,
    global_session_id: &Arc<RwLock<String>>,
    provider_template: &Arc<dyn Provider>,
    swarm_members: &Arc<RwLock<HashMap<String, SwarmMember>>>,
    swarms_by_id: &Arc<RwLock<HashMap<String, HashSet<String>>>>,
    swarm_coordinators: &Arc<RwLock<HashMap<String, String>>>,
    swarm_plans: &Arc<RwLock<HashMap<String, VersionedPlan>>>,
    event_history: &Arc<RwLock<std::collections::VecDeque<SwarmEvent>>>,
    event_counter: &Arc<std::sync::atomic::AtomicU64>,
    swarm_event_tx: &broadcast::Sender<SwarmEvent>,
    mcp_pool: &Arc<crate::mcp::SharedMcpPool>,
    soft_interrupt_queues: &SessionInterruptQueues,
    client_connections: &ClientConnections,
) -> anyhow::Result<String> {
    let agents_config = &crate::config::config().agents;
    let profiles = crate::session::effective_agent_profiles_for(req_session_id);
    // Enforce who may override on the server regardless of cached prompts, old
    // clients, alternative task routes, or legacy `swarm_model_autoselect`:
    // agent-initiated spawns (`enforce_agent_model_policy = true`) cannot supply
    // a raw model, suggested profile, or effort to beat the effective worker
    // policy. Authenticated human launches (`enforce_agent_model_policy = false`)
    // and user-selected session/global pins or profiles remain honored.
    let (effective_requested_model, effective_requested_effort) = if enforce_agent_model_policy {
        if requested_model
            .as_deref()
            .is_some_and(|m| !m.trim().is_empty())
            || requested_effort
                .as_deref()
                .is_some_and(|e| !e.trim().is_empty())
        {
            crate::logging::info(&format!(
                "Ignoring agent-supplied swarm worker override (model={:?}, effort={:?}) for coordinator {}; worker model follows user/admin policy",
                requested_model, requested_effort, req_session_id
            ));
        }
        (None, None)
    } else {
        (requested_model, requested_effort)
    };
    let explicit_working_dir = working_dir
        .as_deref()
        .map(str::trim)
        .filter(|dir| !dir.is_empty())
        .map(str::to_string);
    let coordinator_working_dir =
        resolve_spawn_working_dir(None, req_session_id, sessions, swarm_members).await;
    let resolved_working_dir = if let Some(explicit_dir) = explicit_working_dir {
        if enforce_agent_model_policy {
            Some(validate_agent_spawn_working_dir(
                &explicit_dir,
                coordinator_working_dir.as_deref(),
            )?)
        } else {
            if explicit_dir.contains(['\0', '\r', '\n']) {
                anyhow::bail!("working_dir contains invalid control characters");
            }
            Some(explicit_dir)
        }
    } else {
        coordinator_working_dir
    };
    let routing_ctx = resolve_coordinator_routing_context(
        req_session_id,
        sessions,
        provider_template,
        client_connections,
    )
    .await;
    let coordinator = routing_ctx.coordinator;
    let coordinator_is_canary = coordinator.is_canary;
    // Capture the requesting client's terminal env so spawn hooks place the new
    // window in the terminal the user is attached to, not the server's stale
    // startup env (#405).
    let client_terminal_env =
        client_terminal_env_for_session(req_session_id, client_connections).await;
    let resolved_spawn_mode = resolve_swarm_spawn_mode(spawn_mode, agents_config.swarm_spawn_mode);
    let decision = resolve_subagent_model_decision(&SubagentModelResolutionInput {
        explicit_human_model: effective_requested_model.as_deref(),
        explicit_effort: effective_requested_effort.as_deref(),
        session_swarm_override: routing_ctx.session_swarm_override.as_deref(),
        legacy_session_subagent_model: routing_ctx.legacy_session_subagent_model.as_deref(),
        global_swarm_model: agents_config.swarm_model.as_deref(),
        configured_swarm_effort: agents_config.swarm_effort.as_deref(),
        profiles: &profiles,
        coordinator: &coordinator,
        rayu_admin_default: routing_ctx.rayu_admin_default,
    })?;
    let spawn_model = decision.model.clone();
    let spawn_provider_key = decision.provider_key.clone();
    let spawn_route_api_method = decision.route_api_method.clone();
    let spawn_effort = decision.effort.clone();
    let allow_stale_credential_fallback =
        !decision.is_explicit_user_pin() && decision.source != SubagentModelSource::RayuAdminDefault;
    crate::logging::info(&format!(
        "Swarm spawn model resolution: source={:?} fallback={:?} profile={:?} requested_model={:?} requested_effort={:?} configured_swarm_effort={:?} coordinator_model={:?} coordinator_provider_key={:?} coordinator_route={:?} product={} rayu={} -> spawn_model={:?} spawn_provider_key={:?} spawn_route={:?} spawn_effort={:?}",
        decision.source,
        decision.fallback_reason,
        decision.profile_name,
        effective_requested_model,
        effective_requested_effort,
        agents_config.swarm_effort,
        coordinator.model,
        coordinator.provider_key,
        coordinator.route_api_method,
        coordinator.client_product.as_str(),
        coordinator.is_rayu_hosted,
        spawn_model,
        spawn_provider_key,
        spawn_route_api_method,
        spawn_effort,
    ));

    // Validate the explicit lane (open tasks, no blockers, and no conflicting
    // live owner unless `reassign` is set) before allocating or launching a worker.
    let mut startup_message = if let Some(lane_id) = lane_id.as_deref() {
        let members = swarm_members.read().await;
        let brief = super::swarm_todo_link::validate_lane_claim(
            req_session_id,
            lane_id,
            reassign,
            &members,
        )?;
        drop(members);
        Some(super::swarm_todo_link::spawn_lane_message(
            initial_message.as_deref(),
            &brief,
        ))
    } else {
        initial_message.clone()
    };

    let visible_spawn = match resolved_spawn_mode {
        // Inline workers run in-process like headless ones; the difference is
        // purely how the coordinator renders them (a live inline gallery).
        SwarmSpawnMode::Headless | SwarmSpawnMode::Inline => {
            Err(anyhow::anyhow!("headless spawn requested"))
        }
        SwarmSpawnMode::Visible | SwarmSpawnMode::Auto => prepare_visible_spawn_session(
            resolved_working_dir.as_deref(),
            spawn_model.as_deref(),
            spawn_provider_key.as_deref(),
            spawn_route_api_method.as_deref(),
            spawn_effort.as_deref(),
            coordinator_is_canary,
            startup_message.as_deref(),
            |session_id, cwd, selfdev_requested, provider_key| {
                crate::session_env::inherit_session_env(req_session_id, session_id);
                // Seed child permission mode BEFORE launching the external client
                // process so its first turn cannot race ahead of mode inheritance.
                apply_child_permission_mode(req_session_id, session_id, permission_mode_override);
                if let Some(lane_id) = lane_id.as_deref() {
                    let brief = super::swarm_todo_link::seed_spawn_lane(
                        req_session_id,
                        session_id,
                        lane_id,
                    )?;
                    let message = super::swarm_todo_link::spawn_lane_message(
                        initial_message.as_deref(),
                        &brief,
                    );
                    persist_headed_startup_message(session_id, &message);
                }
                // Tag the headed window as a swarm-agent spawn so spawn hooks
                // and terminals can identify and reroute it (RAYU_SPAWN_*).
                let context = crate::session_launch::SessionSpawnContext::kind("swarm-agent")
                    .env("RAYU_SPAWN_SWARM_ID", swarm_id)
                    .env("RAYU_SPAWN_COORDINATOR_SESSION_ID", req_session_id)
                    .with_client_terminal_env(client_terminal_env.clone());
                spawn_visible_session_window_with_context(
                    session_id,
                    cwd,
                    selfdev_requested,
                    provider_key,
                    &context,
                )
            },
        ),
    };

    let (new_session_id, is_headless_fallback) = match visible_spawn {
        Ok((new_session_id, true)) => Ok((new_session_id, false)),
        Ok((_, false)) | Err(_) => {
            let cmd = if let Some(ref dir) = resolved_working_dir {
                format!("create_session:{dir}")
            } else {
                "create_session".to_string()
            };
            create_headless_session(
                sessions,
                global_session_id,
                provider_template,
                &cmd,
                swarm_members,
                swarms_by_id,
                swarm_coordinators,
                swarm_plans,
                soft_interrupt_queues,
                coordinator_is_canary,
                spawn_model.clone(),
                spawn_provider_key.clone(),
                spawn_route_api_method.clone(),
                spawn_effort.clone(),
                Some(Arc::clone(mcp_pool)),
                Some(req_session_id.to_string()),
                super::headless::HeadlessMemoryScope::RealProject,
                Some(resolved_spawn_mode),
                Some(coordinator.client_product),
                allow_stale_credential_fallback,
            )
            .await
            .and_then(|result_json| {
                serde_json::from_str::<serde_json::Value>(&result_json)
                    .ok()
                    .and_then(|value| {
                        value
                            .get("session_id")
                            .and_then(|session_id| session_id.as_str())
                            .map(|session_id| session_id.to_string())
                    })
                    .map(|session_id| (session_id, true))
                    .ok_or_else(|| anyhow::anyhow!("Failed to parse spawned session id"))
            })
        }
    }?;

    if is_headless_fallback && let Some(lane_id) = lane_id.as_deref() {
        let brief =
            super::swarm_todo_link::seed_spawn_lane(req_session_id, &new_session_id, lane_id)?;
        startup_message = Some(super::swarm_todo_link::spawn_lane_message(
            initial_message.as_deref(),
            &brief,
        ));
    }
    // Workers run under their coordinator's permission mode: a Plan or Ask
    // coordinator must not gain unrestricted edits by delegating. Recorded
    // before the worker's first turn starts. Internal read-only commands
    // (`/review`, `/judge`) may explicitly pin a stricter mode (e.g. `Plan`).
    apply_child_permission_mode(req_session_id, &new_session_id, permission_mode_override);
    {
        let mut plans = swarm_plans.write().await;
        if let Some(plan) = plans.get_mut(swarm_id)
            && (!plan.items.is_empty() || !plan.participants.is_empty())
        {
            plan.participants.insert(req_session_id.to_string());
            plan.participants.insert(new_session_id.clone());
        }
    }

    broadcast_swarm_plan(
        swarm_id,
        Some("participant_spawned".to_string()),
        swarm_plans,
        swarm_members,
        swarms_by_id,
    )
    .await;
    if !is_headless_fallback {
        register_visible_spawned_member(
            &new_session_id,
            swarm_id,
            resolved_working_dir.as_deref(),
            startup_message.is_some(),
            Some(req_session_id),
            swarm_members,
            swarms_by_id,
            event_history,
            event_counter,
            swarm_event_tx,
        )
        .await;
    }
    if let Some(explicit_name) = friendly_name_override
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
    {
        let sanitized = rayucode_swarm_core::sanitize_untrusted_label_for_prompt(explicit_name, 64);
        if !sanitized.is_empty() {
            let mut members = swarm_members.write().await;
            if let Some(member) = members.get_mut(&new_session_id) {
                member.friendly_name = Some(sanitized);
            }
        }
    }
    // Label the worker with what it was spawned for so the swarm strip and
    // member lists can show the task, not just the animal name. An explicit
    // spawn `label` wins; otherwise the label is derived from the initial prompt.
    if let Some(label_text) = label.as_deref().or(initial_message.as_deref()) {
        set_member_task_label(&new_session_id, label_text, swarm_members).await;
    }
    let swarm_state = SwarmState {
        members: Arc::clone(swarm_members),
        swarms_by_id: Arc::clone(swarms_by_id),
        plans: Arc::clone(swarm_plans),
        coordinators: Arc::clone(swarm_coordinators),
    };
    persist_swarm_state_for(swarm_id, &swarm_state).await;
    if friendly_name_override.is_some() {
        broadcast_swarm_status(swarm_id, swarm_members, swarms_by_id).await;
    }

    if let Some(initial_msg) = startup_message
        && is_headless_fallback
    {
        record_swarm_event_for_session(
            &new_session_id,
            SwarmEventType::MemberChange {
                action: "joined".to_string(),
            },
            swarm_members,
            event_history,
            event_counter,
            swarm_event_tx,
        )
        .await;

        let agent_arc = {
            let agent_sessions = sessions.read().await;
            agent_sessions.get(&new_session_id).cloned()
        };
        if let Some(agent_arc) = agent_arc {
            // Publish "running" BEFORE spawning the background task and returning
            // `new_session_id` so an immediate `await_members` call never observes
            // the stale initial "ready" status and resolves early.
            update_member_status(
                &new_session_id,
                "running",
                Some(truncate_detail(&initial_msg, 120)),
                swarm_members,
                swarms_by_id,
                Some(event_history),
                Some(event_counter),
                Some(swarm_event_tx),
            )
            .await;

            let sid_clone = new_session_id.clone();
            let swarm_members2 = Arc::clone(swarm_members);
            let swarms_by_id2 = Arc::clone(swarms_by_id);
            let event_history2 = Arc::clone(event_history);
            let event_counter2 = Arc::clone(event_counter);
            let swarm_event_tx2 = swarm_event_tx.clone();
            crate::runtime_activity::spawn_session(&new_session_id, async move {
                let mut agent = agent_arc.lock().await;
                let Ok(lease) = agent.claim_server_turn() else {
                    update_member_status(
                        &sid_clone,
                        "failed",
                        Some("Could not claim initial worker turn".to_string()),
                        &swarm_members2,
                        &swarms_by_id2,
                        Some(&event_history2),
                        Some(&event_counter2),
                        Some(&swarm_event_tx2),
                    )
                    .await;
                    return;
                };
                let (fallback, _) = tokio::sync::mpsc::unbounded_channel();
                let events = super::state::TurnEventChannel::new(
                    sid_clone.clone(),
                    Arc::clone(&swarm_members2),
                    fallback,
                    &lease,
                );
                let start_message_index = agent.message_count();
                let (result, stop_reason) = super::live_turn::catch_live_turn_panic(async {
                    process_reserved_locked_message_with_server_failover(
                        &mut agent,
                        &lease,
                        &initial_msg,
                        vec![],
                        None,
                        events.sender(),
                    )
                    .await
                })
                .await;
                let completion_report =
                    agent.recent_assistant_output_tail_after(start_message_index);
                let (new_status, new_detail) = match &result {
                    Ok(()) => ("ready", None),
                    Err(error) => ("failed", Some(truncate_detail(&error.to_string(), 120))),
                };
                update_member_status_with_report(
                    &sid_clone,
                    new_status,
                    new_detail,
                    completion_report,
                    &swarm_members2,
                    &swarms_by_id2,
                    Some(&event_history2),
                    Some(&event_counter2),
                    Some(&swarm_event_tx2),
                )
                .await;
                match result {
                    Ok(()) => {
                        let _ = events.sender().send(ServerEvent::Done { id: 0 });
                    }
                    Err(error) => {
                        let notice = crate::rayu::extract_turn_notice_from_anyhow(&error);
                        let effective_stop_reason = if stop_reason
                            != crate::protocol::TurnStopReason::Crash
                            && notice.as_ref().is_some_and(|n| {
                                n.severity == crate::protocol::TurnNoticeSeverity::Limit
                            })
                        {
                            crate::protocol::TurnStopReason::LimitReached
                        } else {
                            stop_reason
                        };
                        let retry_after_secs = notice
                            .as_ref()
                            .filter(|n| n.transient)
                            .and_then(|n| n.reset_seconds);
                        let message = crate::util::format_error_chain(&error);
                        let _ = events.sender().send(ServerEvent::TurnStopped {
                            reason: effective_stop_reason,
                            message: message.clone(),
                            provider_stop_reason: None,
                            notice: notice.map(Box::new),
                        });
                        let _ = events.sender().send(ServerEvent::Error {
                            id: 0,
                            message,
                            retry_after_secs,
                        });
                    }
                }
                drop(agent);
                events.finish().await;
            });
        }
    }

    Ok(new_session_id)
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn handle_comm_spawn(
    id: u64,
    req_session_id: String,
    lane_id: Option<String>,
    reassign: bool,
    working_dir: Option<String>,
    initial_message: Option<String>,
    request_nonce: Option<String>,
    spawn_mode: Option<SwarmSpawnMode>,
    model: Option<String>,
    effort: Option<String>,
    label: Option<String>,
    permission_mode_override: Option<crate::protocol::PermissionMode>,
    client_event_tx: &mpsc::UnboundedSender<ServerEvent>,
    sessions: &SessionAgents,
    global_session_id: &Arc<RwLock<String>>,
    provider_template: &Arc<dyn Provider>,
    swarm_members: &Arc<RwLock<HashMap<String, SwarmMember>>>,
    swarms_by_id: &Arc<RwLock<HashMap<String, HashSet<String>>>>,
    swarm_coordinators: &Arc<RwLock<HashMap<String, String>>>,
    swarm_plans: &Arc<RwLock<HashMap<String, VersionedPlan>>>,
    channel_subscriptions: &ChannelSubscriptions,
    channel_subscriptions_by_session: &ChannelSubscriptions,
    event_history: &Arc<RwLock<std::collections::VecDeque<SwarmEvent>>>,
    event_counter: &Arc<std::sync::atomic::AtomicU64>,
    swarm_event_tx: &broadcast::Sender<SwarmEvent>,
    mcp_pool: &Arc<crate::mcp::SharedMcpPool>,
    soft_interrupt_queues: &SessionInterruptQueues,
    swarm_mutation_runtime: &SwarmMutationRuntime,
    client_connections: &ClientConnections,
) {
    handle_comm_spawn_with_policy(
        id,
        req_session_id,
        lane_id,
        reassign,
        working_dir,
        initial_message,
        request_nonce,
        spawn_mode,
        model,
        effort,
        label,
        None,
        permission_mode_override,
        true,
        client_event_tx,
        sessions,
        global_session_id,
        provider_template,
        swarm_members,
        swarms_by_id,
        swarm_coordinators,
        swarm_plans,
        channel_subscriptions,
        channel_subscriptions_by_session,
        event_history,
        event_counter,
        swarm_event_tx,
        mcp_pool,
        soft_interrupt_queues,
        swarm_mutation_runtime,
        client_connections,
    )
    .await;
}

/// Outcome of a direct server-side human worker launch (`/subagent`, `/review`,
/// `/judge`, `Request::RunSubagent`).
pub(super) struct HumanSubagentSpawnOutcome {
    pub(super) session_id: String,
}

/// Authenticated human worker spawn invoked directly from server-owned UI /
/// runtime-command handlers (`Request::RunSubagent`, `RuntimeCommand::Subagent`,
/// `RuntimeCommand::Review`, `RuntimeCommand::Judge`).
///
/// Passing `explicit_human_model = None` delegates cleanly to the shared
/// resolver (`session override > legacy pin > global > Rayu admin default >
/// inherit parent`) without turning defaults into one-run overrides. Passing
/// `Some(model)` honors the human's explicit one-run override (or role model for
/// `/review` / `/judge`), including profile effort, without going through the
/// agent-facing `Request::CommSpawn` boundary.
#[allow(clippy::too_many_arguments)]
pub(super) async fn spawn_human_subagent_direct(
    req_session_id: &str,
    label: &str,
    prompt: &str,
    working_dir: Option<String>,
    explicit_human_model: Option<String>,
    permission_mode_override: Option<crate::protocol::PermissionMode>,
    sessions: &SessionAgents,
    global_session_id: &Arc<RwLock<String>>,
    provider_template: &Arc<dyn Provider>,
    swarm_members: &Arc<RwLock<HashMap<String, SwarmMember>>>,
    swarms_by_id: &Arc<RwLock<HashMap<String, HashSet<String>>>>,
    swarm_coordinators: &Arc<RwLock<HashMap<String, String>>>,
    swarm_plans: &Arc<RwLock<HashMap<String, VersionedPlan>>>,
    channel_subscriptions: &ChannelSubscriptions,
    channel_subscriptions_by_session: &ChannelSubscriptions,
    event_history: &Arc<RwLock<std::collections::VecDeque<SwarmEvent>>>,
    event_counter: &Arc<std::sync::atomic::AtomicU64>,
    swarm_event_tx: &broadcast::Sender<SwarmEvent>,
    mcp_pool: &Arc<crate::mcp::SharedMcpPool>,
    soft_interrupt_queues: &SessionInterruptQueues,
    swarm_mutation_runtime: &SwarmMutationRuntime,
    client_connections: &ClientConnections,
) -> anyhow::Result<HumanSubagentSpawnOutcome> {
    let label = label.trim();
    let label = if label.is_empty() { "subagent" } else { label };
    let prompt_opt = (!prompt.trim().is_empty()).then(|| prompt.to_string());

    let (tx, mut rx) = mpsc::unbounded_channel();
    let nonce = Some(crate::id::new_id("human_subagent"));
    let explicit_human_model = explicit_human_model
        .map(|m| m.trim().to_string())
        .filter(|m| !m.is_empty());

    handle_comm_spawn_with_policy(
        0,
        req_session_id.to_string(),
        None,
        false,
        working_dir,
        prompt_opt,
        nonce,
        None,
        explicit_human_model,
        None,
        Some(label.to_string()),
        None,
        permission_mode_override,
        false,
        &tx,
        sessions,
        global_session_id,
        provider_template,
        swarm_members,
        swarms_by_id,
        swarm_coordinators,
        swarm_plans,
        channel_subscriptions,
        channel_subscriptions_by_session,
        event_history,
        event_counter,
        swarm_event_tx,
        mcp_pool,
        soft_interrupt_queues,
        swarm_mutation_runtime,
        client_connections,
    )
    .await;

    let mut spawned_id: Option<String> = None;
    let mut spawn_error: Option<String> = None;
    while let Ok(event) = rx.try_recv() {
        match event {
            ServerEvent::CommSpawnResponse { new_session_id, .. }
                if !new_session_id.is_empty() =>
            {
                spawned_id = Some(new_session_id);
            }
            ServerEvent::Error { message, .. } => {
                spawn_error = Some(message);
            }
            _ => {}
        }
    }
    if let Some(error) = spawn_error {
        anyhow::bail!(error);
    }
    let session_id = spawned_id
        .ok_or_else(|| anyhow::anyhow!("Spawn succeeded but new session ID was not returned."))?;
    Ok(HumanSubagentSpawnOutcome { session_id })
}

/// User-initiated `/swarm spawn` from Desktop/VS Code/TUI bypasses the
/// agent-invented raw-model allowlist while preserving all admission, capacity,
/// and runtime validation guards.
#[allow(clippy::too_many_arguments)]
pub(super) async fn handle_user_swarm_spawn(
    id: u64,
    req_session_id: String,
    lane_id: Option<String>,
    reassign: bool,
    working_dir: Option<String>,
    initial_message: Option<String>,
    request_nonce: Option<String>,
    spawn_mode: Option<SwarmSpawnMode>,
    model: Option<String>,
    effort: Option<String>,
    label: Option<String>,
    friendly_name: Option<String>,
    client_event_tx: &mpsc::UnboundedSender<ServerEvent>,
    sessions: &SessionAgents,
    global_session_id: &Arc<RwLock<String>>,
    provider_template: &Arc<dyn Provider>,
    swarm_members: &Arc<RwLock<HashMap<String, SwarmMember>>>,
    swarms_by_id: &Arc<RwLock<HashMap<String, HashSet<String>>>>,
    swarm_coordinators: &Arc<RwLock<HashMap<String, String>>>,
    swarm_plans: &Arc<RwLock<HashMap<String, VersionedPlan>>>,
    channel_subscriptions: &ChannelSubscriptions,
    channel_subscriptions_by_session: &ChannelSubscriptions,
    event_history: &Arc<RwLock<std::collections::VecDeque<SwarmEvent>>>,
    event_counter: &Arc<std::sync::atomic::AtomicU64>,
    swarm_event_tx: &broadcast::Sender<SwarmEvent>,
    mcp_pool: &Arc<crate::mcp::SharedMcpPool>,
    soft_interrupt_queues: &SessionInterruptQueues,
    swarm_mutation_runtime: &SwarmMutationRuntime,
    client_connections: &ClientConnections,
) {
    handle_comm_spawn_with_policy(
        id,
        req_session_id,
        lane_id,
        reassign,
        working_dir,
        initial_message,
        request_nonce,
        spawn_mode,
        model,
        effort,
        label,
        friendly_name,
        None,
        false,
        client_event_tx,
        sessions,
        global_session_id,
        provider_template,
        swarm_members,
        swarms_by_id,
        swarm_coordinators,
        swarm_plans,
        channel_subscriptions,
        channel_subscriptions_by_session,
        event_history,
        event_counter,
        swarm_event_tx,
        mcp_pool,
        soft_interrupt_queues,
        swarm_mutation_runtime,
        client_connections,
    )
    .await;
}

#[allow(clippy::too_many_arguments)]
async fn handle_comm_spawn_with_policy(
    id: u64,
    req_session_id: String,
    lane_id: Option<String>,
    reassign: bool,
    working_dir: Option<String>,
    initial_message: Option<String>,
    request_nonce: Option<String>,
    spawn_mode: Option<SwarmSpawnMode>,
    model: Option<String>,
    effort: Option<String>,
    label: Option<String>,
    friendly_name: Option<String>,
    permission_mode_override: Option<crate::protocol::PermissionMode>,
    enforce_agent_model_policy: bool,
    client_event_tx: &mpsc::UnboundedSender<ServerEvent>,
    sessions: &SessionAgents,
    global_session_id: &Arc<RwLock<String>>,
    provider_template: &Arc<dyn Provider>,
    swarm_members: &Arc<RwLock<HashMap<String, SwarmMember>>>,
    swarms_by_id: &Arc<RwLock<HashMap<String, HashSet<String>>>>,
    swarm_coordinators: &Arc<RwLock<HashMap<String, String>>>,
    swarm_plans: &Arc<RwLock<HashMap<String, VersionedPlan>>>,
    _channel_subscriptions: &ChannelSubscriptions,
    _channel_subscriptions_by_session: &ChannelSubscriptions,
    event_history: &Arc<RwLock<std::collections::VecDeque<SwarmEvent>>>,
    event_counter: &Arc<std::sync::atomic::AtomicU64>,
    swarm_event_tx: &broadcast::Sender<SwarmEvent>,
    mcp_pool: &Arc<crate::mcp::SharedMcpPool>,
    soft_interrupt_queues: &SessionInterruptQueues,
    swarm_mutation_runtime: &SwarmMutationRuntime,
    client_connections: &ClientConnections,
) {
    // Ensure Orchestrator sessions enroll BEFORE picking the admission lock key
    // so concurrent first spawns serialize on the enrolled swarm_id.
    let pre_swarm_id = {
        let existing = swarm_members
            .read()
            .await
            .get(&req_session_id)
            .and_then(|member| member.swarm_id.clone());
        match existing {
            Some(sid) => Some(sid),
            None if crate::tool::permission_modes::effective_mode(&req_session_id)
                == Some(crate::protocol::PermissionMode::Orchestrator) =>
            {
                ensure_orchestrator_swarm_enrollment(
                    &req_session_id,
                    swarm_members,
                    swarms_by_id,
                    swarm_coordinators,
                    swarm_plans,
                )
                .await
            }
            None => None,
        }
    };
    let admission_key = pre_swarm_id.unwrap_or_else(|| req_session_id.clone());
    let admission_lock = spawn_admission_lock(&admission_key);
    let admission_guard = admission_lock.lock().await;
    let swarm_id = match ensure_spawn_coordinator_swarm(
        id,
        &req_session_id,
        client_event_tx,
        swarm_members,
        swarms_by_id,
        swarm_coordinators,
        swarm_plans,
        crate::config::config().agents.swarm_max_concurrent_agents,
    )
    .await
    {
        Some(swarm_id) => swarm_id,
        None => return,
    };

    let mutation_key = request_key(
        &req_session_id,
        "spawn",
        &[
            swarm_id.clone(),
            lane_id.clone().unwrap_or_default(),
            working_dir.clone().unwrap_or_default(),
            initial_message.clone().unwrap_or_default(),
            request_nonce.clone().unwrap_or_default(),
            spawn_mode
                .map(|mode| format!("{mode:?}"))
                .unwrap_or_default(),
            effort.clone().unwrap_or_default(),
            model.clone().unwrap_or_default(),
            label.clone().unwrap_or_default(),
            friendly_name.clone().unwrap_or_default(),
            permission_mode_override
                .map(|mode| format!("{mode:?}"))
                .unwrap_or_default(),
            enforce_agent_model_policy.to_string(),
            reassign.to_string(),
        ],
    );
    let Some(mutation_state) = begin_or_replay(
        swarm_mutation_runtime,
        &mutation_key,
        "spawn",
        &req_session_id,
        id,
        client_event_tx,
    )
    .await
    else {
        return;
    };

    let response = match spawn_swarm_agent_with_policy(
        &req_session_id,
        &swarm_id,
        lane_id,
        reassign,
        working_dir,
        initial_message,
        spawn_mode,
        model,
        effort,
        label,
        friendly_name,
        permission_mode_override,
        enforce_agent_model_policy,
        sessions,
        global_session_id,
        provider_template,
        swarm_members,
        swarms_by_id,
        swarm_coordinators,
        swarm_plans,
        event_history,
        event_counter,
        swarm_event_tx,
        mcp_pool,
        soft_interrupt_queues,
        client_connections,
    )
    .await
    {
        Ok(new_session_id) => PersistedSwarmMutationResponse::Spawn { new_session_id },
        Err(error) => PersistedSwarmMutationResponse::Error {
            message: format!("Failed to spawn agent: {error}"),
            retry_after_secs: None,
        },
    };

    // The new member is registered (or spawning failed), so the next admission
    // check can safely observe the updated population.
    drop(admission_guard);

    finish_request(swarm_mutation_runtime, &mutation_state, response).await;
}

/// Handle `comm_list_models`: report the model routes available for spawning
/// swarm agents, plus the requester's current model (the spawn default) and
/// any `agents.swarm_model` config pin. Read-only, so it needs no coordinator
/// check or mutation dedup. Uses the requester's live agent catalog when its
/// lock is free, otherwise falls back to the provider template's catalog.
pub(super) async fn handle_comm_list_models(
    id: u64,
    req_session_id: &str,
    sessions: &SessionAgents,
    provider_template: &Arc<dyn Provider>,
    client_connections: &ClientConnections,
    send_event: impl FnOnce(ServerEvent),
) {
    let routing_ctx = resolve_coordinator_routing_context(
        req_session_id,
        sessions,
        provider_template,
        client_connections,
    )
    .await;
    let config = crate::config::Config::load();
    let profiles = crate::session::effective_agent_profiles_for(req_session_id);
    let effective_worker_model = resolve_subagent_model_decision(&SubagentModelResolutionInput {
        explicit_human_model: None,
        explicit_effort: None,
        session_swarm_override: routing_ctx.session_swarm_override.as_deref(),
        legacy_session_subagent_model: routing_ctx.legacy_session_subagent_model.as_deref(),
        global_swarm_model: config.agents.swarm_model.as_deref(),
        configured_swarm_effort: config.agents.swarm_effort.as_deref(),
        profiles: &profiles,
        coordinator: &routing_ctx.coordinator,
        rayu_admin_default: routing_ctx.rayu_admin_default,
    })
    .ok()
    .and_then(|decision| {
        if decision.source == SubagentModelSource::InheritParent {
            None
        } else {
            decision
                .model
                .as_deref()
                .map(|model| format!("{model} ({})", decision.source_summary()))
        }
    });

    let agent = {
        let agent_sessions = sessions.read().await;
        agent_sessions.get(req_session_id).cloned()
    };
    let model_routes = match agent.as_ref().and_then(|agent| match agent.try_lock() {
        Ok(guard) => Some(guard),
        Err(err) => {
            crate::logging::debug(&format!("comm_session model_routes try_lock busy: {err}"));
            None
        }
    }) {
        Some(agent_guard) => agent_guard.model_routes(),
        // Agent busy (mid-turn, the common case for tool calls) or not
        // resident: the provider template exposes the same route catalog.
        None => provider_template.model_routes(),
    };

    send_event(ServerEvent::CommListModelsResponse {
        id,
        current_model: routing_ctx.coordinator.model,
        configured_swarm_model: effective_worker_model,
        model_routes,
    });
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn handle_comm_stop(
    id: u64,
    req_session_id: String,
    target_session: String,
    force: bool,
    client_event_tx: &mpsc::UnboundedSender<ServerEvent>,
    sessions: &SessionAgents,
    swarm_members: &Arc<RwLock<HashMap<String, SwarmMember>>>,
    swarms_by_id: &Arc<RwLock<HashMap<String, HashSet<String>>>>,
    swarm_coordinators: &Arc<RwLock<HashMap<String, String>>>,
    swarm_plans: &Arc<RwLock<HashMap<String, VersionedPlan>>>,
    channel_subscriptions: &ChannelSubscriptions,
    channel_subscriptions_by_session: &ChannelSubscriptions,
    event_history: &Arc<RwLock<std::collections::VecDeque<SwarmEvent>>>,
    event_counter: &Arc<std::sync::atomic::AtomicU64>,
    swarm_event_tx: &broadcast::Sender<SwarmEvent>,
    soft_interrupt_queues: &SessionInterruptQueues,
    swarm_mutation_runtime: &SwarmMutationRuntime,
) {
    // Stopping is authorized per-target by ownership (the requester is the
    // target's spawner or a transitive ancestor) rather than by the swarm-level
    // coordinator slot, so that any parent can stop agents in its own subtree.
    // We only require the requester to be a member of a swarm here; the concrete
    // permission check happens below via `stop_allowed`.
    let swarm_id = {
        let members = swarm_members.read().await;
        members
            .get(&req_session_id)
            .and_then(|member| member.swarm_id.clone())
    };
    let Some(swarm_id) = swarm_id else {
        let _ = client_event_tx.send(ServerEvent::Error {
            id,
            message: "Not in a swarm.".to_string(),
            retry_after_secs: None,
        });
        return;
    };

    let target_session =
        match resolve_stop_target_session(&swarm_id, &target_session, swarm_members).await {
            Ok(target_session) => target_session,
            Err(message) => {
                let _ = client_event_tx.send(ServerEvent::Error {
                    id,
                    message,
                    retry_after_secs: None,
                });
                return;
            }
        };

    let requester_is_root_coordinator = {
        let req_is_root = swarm_members
            .read()
            .await
            .get(&req_session_id)
            .is_some_and(|member| member.report_back_to_session_id.is_none());
        let coord = swarm_coordinators.read().await.get(&swarm_id).cloned();
        req_is_root
            && match coord.as_deref() {
                Some(coordinator_id) => coordinator_id == req_session_id,
                None => true,
            }
    };

    let stop_allowed = {
        let members = swarm_members.read().await;
        members
            .get(&target_session)
            .map(|member| {
                swarm_stop_allowed_by_owner(
                    &req_session_id,
                    member,
                    force,
                    requester_is_root_coordinator,
                ) || super::swarm_is_self_or_ancestor(&members, &req_session_id, &target_session)
            })
            .unwrap_or(false)
    };
    if !stop_allowed {
        let message = if force && !requester_is_root_coordinator {
            format!(
                "Refusing to force-stop session '{target_session}': only the swarm's root coordinator may force-stop non-owned sessions."
            )
        } else {
            format!(
                "Refusing to stop session '{target_session}' because it was not spawned by this coordinator. Pass force=true from the root coordinator to stop a non-owned/user-created swarm session explicitly."
            )
        };
        let _ = client_event_tx.send(ServerEvent::Error {
            id,
            message,
            retry_after_secs: None,
        });
        return;
    }

    let mutation_key = request_key(&req_session_id, "stop", &[swarm_id, target_session.clone()]);
    let Some(mutation_state) = begin_or_replay(
        swarm_mutation_runtime,
        &mutation_key,
        "stop",
        &req_session_id,
        id,
        client_event_tx,
    )
    .await
    else {
        return;
    };

    // Cancel any active in-flight turn on the stopped session immediately so
    // headless workers stop burning tokens/running tools rather than continuing
    // after `SessionCloseRequested` is drained.
    let active_signals = crate::turn_cancel_registry::active_turn_signals(&target_session);
    if !active_signals.is_empty() {
        for signal in &active_signals {
            signal.fire_user_cancel();
        }
        let _ = fanout_session_event(
            swarm_members,
            &target_session,
            ServerEvent::TurnStopped {
                reason: crate::protocol::TurnStopReason::Interrupted,
                message: format!("Stopped by coordinator {req_session_id}"),
                provider_stop_reason: None,
                notice: None,
            },
        )
        .await;
    }

    let _ = fanout_session_event(
        swarm_members,
        &target_session,
        ServerEvent::SessionCloseRequested {
            reason: format!("Stopped by coordinator {req_session_id}"),
        },
    )
    .await;

    let removed_agent = super::remove_session_entry(sessions, &target_session).await;
    let removed_live_agent = removed_agent.is_some();
    if let Some(agent_arc) = removed_agent {
        remove_session_interrupt_queue(soft_interrupt_queues, &target_session).await;
        remove_background_tool_signal(&target_session);
        if let Ok(mut agent) = agent_arc.try_lock() {
            agent.mark_closed();
            let memory_enabled = agent.memory_enabled();
            let transcript = if memory_enabled {
                Some(agent.build_transcript_for_extraction())
            } else {
                None
            };
            let sid = target_session.clone();
            let working_dir = agent.working_dir().map(|dir| dir.to_string());
            drop(agent);
            if let Some(transcript) = transcript {
                crate::memory_agent::trigger_final_extraction_with_dir(
                    transcript,
                    sid,
                    working_dir,
                );
            }
        } else {
            // The agent was mid-turn so its lock was busy; still record that
            // the session is closed, or it looks alive on disk forever (and
            // reload keeps re-announcing awaits on it).
            if let Ok(mut session) = crate::session::Session::load(&target_session) {
                session.mark_closed();
                // save_prepared: a worker stopped before it wrote any message
                // must still persist Closed (plain save skips empty sessions).
                if let Err(error) = session.save_prepared() {
                    crate::logging::warn(&format!(
                        "stop {target_session}: failed to persist closed status: {error}"
                    ));
                }
            }
        }
    }

    let (removed_swarm_id, removed_name) = {
        let mut members = swarm_members.write().await;
        if let Some(member) = members.remove(&target_session) {
            (member.swarm_id, member.friendly_name)
        } else {
            (None, None)
        }
    };
    if let Some(ref swarm_id) = removed_swarm_id {
        record_swarm_event(
            event_history,
            event_counter,
            swarm_event_tx,
            target_session.clone(),
            removed_name.clone(),
            Some(swarm_id.clone()),
            SwarmEventType::MemberChange {
                action: "left".to_string(),
            },
        )
        .await;
        remove_session_from_swarm(
            &target_session,
            swarm_id,
            swarm_members,
            swarms_by_id,
            swarm_coordinators,
            swarm_plans,
        )
        .await;
    }
    remove_session_channel_subscriptions(
        &target_session,
        channel_subscriptions,
        channel_subscriptions_by_session,
    )
    .await;
    crate::tool::permission_modes::forget(&target_session);
    crate::session_metrics::forget(&target_session);
    super::live_status::forget(&target_session);
    crate::session_effort::forget_session_effort(&target_session);

    let response = if removed_live_agent || removed_swarm_id.is_some() {
        PersistedSwarmMutationResponse::Done
    } else {
        PersistedSwarmMutationResponse::Error {
            message: format!("Unknown session '{target_session}'"),
            retry_after_secs: None,
        }
    };
    finish_request(swarm_mutation_runtime, &mutation_state, response).await;
}

fn swarm_stop_allowed_by_owner(
    req_session_id: &str,
    target_member: &SwarmMember,
    force: bool,
    requester_is_root_coordinator: bool,
) -> bool {
    (force && requester_is_root_coordinator)
        || target_member.report_back_to_session_id.as_deref() == Some(req_session_id)
}

async fn resolve_stop_target_session(
    swarm_id: &str,
    target: &str,
    swarm_members: &Arc<RwLock<HashMap<String, SwarmMember>>>,
) -> std::result::Result<String, String> {
    let target = target.trim();
    if target.is_empty() {
        return Err("target_session is required.".to_string());
    }

    let members = swarm_members.read().await;
    if members
        .get(target)
        .is_some_and(|member| member.swarm_id.as_deref() == Some(swarm_id))
    {
        return Ok(target.to_string());
    }

    let allow_partial_id = target.chars().count() >= 4;
    let mut matches = members
        .iter()
        .filter(|(_, member)| member.swarm_id.as_deref() == Some(swarm_id))
        .filter(|(session_id, member)| {
            member.friendly_name.as_deref() == Some(target)
                || (allow_partial_id
                    && (session_id.starts_with(target) || session_id.ends_with(target)))
        })
        .map(|(session_id, member)| {
            (
                session_id.clone(),
                member
                    .friendly_name
                    .as_deref()
                    .unwrap_or(session_id)
                    .to_string(),
            )
        })
        .collect::<Vec<_>>();
    matches.sort_by(|a, b| a.0.cmp(&b.0));

    match matches.len() {
        0 => Err(format!(
            "Unknown swarm session '{target}'. Use an exact session ID, unique friendly name, or unique session ID prefix/suffix."
        )),
        1 => Ok(matches.remove(0).0),
        _ => Err(format!(
            "Ambiguous swarm session '{target}' matched: {}. Use an exact session ID.",
            matches
                .iter()
                .map(|(session_id, friendly)| format!("{friendly} [{session_id}]"))
                .collect::<Vec<_>>()
                .join(", ")
        )),
    }
}

fn swarm_member_status_is_stale_for_coordination(status: &str) -> bool {
    matches!(
        status,
        "crashed" | "failed" | "stopped" | "closed" | "disconnected"
    )
}

/// Ensure a session running in `Orchestrator` mode belongs to a swarm so the
/// coordinator can always spawn workers even if `[features] swarm = false` or
/// `/swarm off` previously disabled swarm membership. Returns the enrolled
/// `swarm_id` when the session is present in `swarm_members`.
pub(super) async fn ensure_orchestrator_swarm_enrollment(
    session_id: &str,
    swarm_members: &Arc<RwLock<HashMap<String, SwarmMember>>>,
    swarms_by_id: &Arc<RwLock<HashMap<String, HashSet<String>>>>,
    swarm_coordinators: &Arc<RwLock<HashMap<String, String>>>,
    swarm_plans: &Arc<RwLock<HashMap<String, VersionedPlan>>>,
) -> Option<String> {
    let existing = {
        let members = swarm_members.read().await;
        members
            .get(session_id)
            .map(|member| member.swarm_id.clone())
    }?;
    if let Some(swarm_id) = existing {
        let mut members = swarm_members.write().await;
        if let Some(member) = members.get_mut(session_id) {
            member.swarm_enabled = true;
        }
        return Some(swarm_id);
    }

    let new_swarm_id = super::swarm_id_for_session(session_id)?;
    {
        let mut swarms = swarms_by_id.write().await;
        swarms
            .entry(new_swarm_id.clone())
            .or_insert_with(HashSet::new)
            .insert(session_id.to_string());
    }
    {
        let mut members = swarm_members.write().await;
        let member = members.get_mut(session_id)?;
        member.swarm_enabled = true;
        member.swarm_id = Some(new_swarm_id.clone());
        if member.role.is_empty() {
            member.role = "agent".to_string();
        }
    }
    broadcast_swarm_status(&new_swarm_id, swarm_members, swarms_by_id).await;
    let swarm_state = SwarmState {
        members: Arc::clone(swarm_members),
        swarms_by_id: Arc::clone(swarms_by_id),
        plans: Arc::clone(swarm_plans),
        coordinators: Arc::clone(swarm_coordinators),
    };
    persist_swarm_state_for(&new_swarm_id, &swarm_state).await;
    Some(new_swarm_id)
}

#[allow(clippy::too_many_arguments)]
async fn ensure_spawn_coordinator_swarm(
    id: u64,
    req_session_id: &str,
    client_event_tx: &mpsc::UnboundedSender<ServerEvent>,
    swarm_members: &Arc<RwLock<HashMap<String, SwarmMember>>>,
    swarms_by_id: &Arc<RwLock<HashMap<String, HashSet<String>>>>,
    swarm_coordinators: &Arc<RwLock<HashMap<String, String>>>,
    swarm_plans: &Arc<RwLock<HashMap<String, VersionedPlan>>>,
    configured_live_agent_limit: usize,
) -> Option<String> {
    let (
        swarm_id,
        from_name,
        is_root,
        root_session_id,
        coordinator_id,
        coordinator_is_stale,
        live_member_count,
        live_spawned_agent_count,
    ) = {
        let members = swarm_members.read().await;
        let swarm_id = members
            .get(req_session_id)
            .and_then(|member| member.swarm_id.clone());
        let from_name = members
            .get(req_session_id)
            .and_then(|member| member.friendly_name.clone());
        // A session is a "root" when it has no spawner/owner above it.
        let is_root = members
            .get(req_session_id)
            .and_then(|member| member.report_back_to_session_id.clone())
            .is_none();
        let root_session_id = super::swarm::swarm_ancestors(&members, req_session_id)
            .last()
            .cloned()
            .unwrap_or_else(|| req_session_id.to_string());
        // Count both all live members for the absolute hard cap and live spawned
        // agents for the configurable RAM-safety cap. User-created roots do not
        // consume worker slots; every recursively spawned descendant does.
        let (live_member_count, live_spawned_agent_count) = swarm_id
            .as_ref()
            .map(|swarm_id| {
                members
                    .values()
                    .filter(|member| member.swarm_id.as_deref() == Some(swarm_id.as_str()))
                    .filter(|member| super::member_consumes_swarm_capacity(member))
                    .fold((0usize, 0usize), |(members, spawned), member| {
                        (
                            members + 1,
                            spawned + usize::from(member.report_back_to_session_id.is_some()),
                        )
                    })
            })
            .unwrap_or_default();
        let coordinator_id = if let Some(ref swarm_id) = swarm_id {
            let coordinators = swarm_coordinators.read().await;
            coordinators.get(swarm_id).cloned()
        } else {
            None
        };
        let coordinator_is_stale = coordinator_id.as_ref().is_some_and(|coordinator| {
            !members.get(coordinator).is_some_and(|member| {
                // A coordinator is stale for slot-reclaim purposes when it left
                // the swarm, reached a terminal status, or can no longer be
                // reached at all (every event channel closed). The last case
                // catches a wedged coordinator whose client died without a
                // clean status transition; without it the slot stays blocked
                // until the status sweep happens to notice.
                let unreachable = member.event_tx.is_closed()
                    && member.event_txs.values().all(|tx| tx.is_closed());
                member.swarm_id.as_deref() == swarm_id.as_deref()
                    && !swarm_member_status_is_stale_for_coordination(&member.status)
                    && !unreachable
            })
        });
        (
            swarm_id,
            from_name,
            is_root,
            root_session_id,
            coordinator_id,
            coordinator_is_stale,
            live_member_count,
            live_spawned_agent_count,
        )
    };

    let swarm_id = match swarm_id {
        Some(swarm_id) => Some(swarm_id),
        None if crate::tool::permission_modes::effective_mode(req_session_id)
            == Some(crate::protocol::PermissionMode::Orchestrator) =>
        {
            ensure_orchestrator_swarm_enrollment(
                req_session_id,
                swarm_members,
                swarms_by_id,
                swarm_coordinators,
                swarm_plans,
            )
            .await
        }
        None => None,
    };

    let Some(swarm_id) = swarm_id else {
        let _ = client_event_tx.send(ServerEvent::Error {
            id,
            message: "Not in a swarm.".to_string(),
            retry_after_secs: None,
        });
        return None;
    };

    // Swarms are deliberately one-level fan-out: only the root session may
    // create workers.
    if !is_root {
        let _ = client_event_tx.send(ServerEvent::Error {
            id,
            message: format!(
                "Recursive swarm spawning is disabled. Only the root session ({root_session_id}) may spawn agents."
            ),
            retry_after_secs: None,
        });
        return None;
    }

    // Keep an absolute hard ceiling even when the configurable limit is disabled.
    if live_member_count >= super::MAX_SWARM_MEMBERS {
        let _ = client_event_tx.send(ServerEvent::Error {
            id,
            message: format!(
                "Swarm member limit reached (hard max {}). This swarm already has {live_member_count} live members; it cannot spawn more. Let existing agents finish and free up capacity, or narrow the task decomposition before spawning further.",
                super::MAX_SWARM_MEMBERS
            ),
            retry_after_secs: None,
        });
        return None;
    }

    // `swarm_max_concurrent_agents` is the machine-safety budget shared by
    // run_plan and deep recursive spawning. Previously only run_plan obeyed it,
    // so nested agents could grow to the 1000-member hard cap and exhaust RAM.
    let live_agent_limit = (configured_live_agent_limit > 0)
        .then(|| configured_live_agent_limit.min(super::MAX_SWARM_MEMBERS));
    if live_agent_limit.is_some_and(|limit| live_spawned_agent_count >= limit) {
        let limit = live_agent_limit.unwrap_or(super::MAX_SWARM_MEMBERS);
        let _ = client_event_tx.send(ServerEvent::Error {
            id,
            message: format!(
                "Swarm live-agent limit reached (max {limit}, configured by agents.swarm_max_concurrent_agents). This swarm already has {live_spawned_agent_count} active spawned agents. Let existing agents finish or stop them before spawning more."
            ),
            retry_after_secs: None,
        });
        return None;
    }

    // Coordinator-slot election is now only about the swarm-level coordinator used
    // for shared plan operations (propose/approve/assign). Only a root session
    // (depth 0, no spawner) claims it, and only when the slot is empty or stale.
    // Headless sessions never claim it: a worker orphaned by its owner's brief
    // disconnect (server reload) must not lock the owner out of its swarm.
    let requester_is_headless = swarm_members
        .read()
        .await
        .get(req_session_id)
        .is_some_and(|member| member.is_headless);
    if is_root && !requester_is_headless && coordinator_id.as_deref() != Some(req_session_id) {
        let should_claim = coordinator_id.is_none() || coordinator_is_stale;
        if should_claim {
            let promoted = {
                let mut coordinators = swarm_coordinators.write().await;
                match coordinators.get(&swarm_id) {
                    Some(existing) if existing == req_session_id => false,
                    Some(_) if !coordinator_is_stale => false,
                    _ => {
                        coordinators.insert(swarm_id.clone(), req_session_id.to_string());
                        true
                    }
                }
            };

            if promoted {
                {
                    let mut members = swarm_members.write().await;
                    if let Some(member) = members.get_mut(req_session_id) {
                        member.role = "coordinator".to_string();
                    }
                }
                let swarm_state = SwarmState {
                    members: Arc::clone(swarm_members),
                    swarms_by_id: Arc::clone(swarms_by_id),
                    plans: Arc::clone(swarm_plans),
                    coordinators: Arc::clone(swarm_coordinators),
                };
                persist_swarm_state_for(&swarm_id, &swarm_state).await;
                broadcast_swarm_status(&swarm_id, swarm_members, swarms_by_id).await;
                let _ = client_event_tx.send(ServerEvent::Notification {
                    from_session: req_session_id.to_string(),
                    from_name,
                    notification_type: NotificationType::Message {
                        scope: Some("swarm".to_string()),
                        channel: None,
                        tldr: None,
                    },
                    message: "You are the coordinator for this swarm.".to_string(),
                });
            }
        }
    }

    Some(swarm_id)
}

#[cfg(test)]
#[path = "comm_session_tests.rs"]
mod comm_session_tests;
