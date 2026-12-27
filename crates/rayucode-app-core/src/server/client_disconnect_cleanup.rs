use super::{
    ClientConnectionInfo, ClientDebugState, FileTouchService, SessionInterruptQueues, SwarmEvent,
    SwarmEventType, SwarmMember, VersionedPlan, record_swarm_event, remove_background_tool_signal,
    remove_session_channel_subscriptions, remove_session_from_swarm,
    remove_session_interrupt_queue, unregister_session_event_sender, update_member_status,
};
#[cfg(test)]
use crate::agent::Agent;
use anyhow::Result;
use rayucode_agent_runtime::InterruptSignal;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{RwLock, broadcast, mpsc};

use super::SessionAgents;
type ChannelSubscriptions = Arc<RwLock<HashMap<String, HashMap<String, HashSet<String>>>>>;

const RELOAD_DISCONNECT_MARKER_MAX_AGE: Duration = Duration::from_secs(30);
pub(super) const IDLE_RECONNECT_GRACE: Duration = Duration::from_secs(30);

// The last registered event sender remains on the member after it detaches.
// It is therefore also an ownership witness: an old grace timer must not
// remove a successor's session even if that successor has disconnected again.
//
// A connection can also disconnect before its subscribe registered a swarm
// member at all (e.g. the window closed while subscribe was in flight). In
// that case an absent member is the original state, not evidence of a
// successor. Treating it as replaced made the grace loop return early and
// skip destructive cleanup, leaking the live Agent for the server's lifetime.
async fn attachment_was_replaced(
    members: &Arc<RwLock<HashMap<String, SwarmMember>>>,
    session_id: &str,
    original: &mpsc::UnboundedSender<crate::protocol::ServerEvent>,
    originally_registered: bool,
) -> bool {
    match members.read().await.get(session_id) {
        Some(member) => !member.event_tx.same_channel(original),
        None => originally_registered,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DisconnectDisposition {
    Closed,
    Crashed,
    Reloading,
}

fn disconnect_disposition(disconnected_while_processing: bool) -> DisconnectDisposition {
    // Losing the UI is only a session crash when it interrupts unfinished work.
    // In particular, force-quitting Desktop after Done is an ordinary close.
    if !disconnected_while_processing {
        return DisconnectDisposition::Closed;
    }

    if crate::server::reload_marker_active(RELOAD_DISCONNECT_MARKER_MAX_AGE) {
        DisconnectDisposition::Reloading
    } else {
        DisconnectDisposition::Crashed
    }
}

fn disconnected_while_processing(
    client_is_processing: bool,
    processing_task: Option<&tokio::task::JoinHandle<()>>,
) -> bool {
    // Socket EOF is prioritized over processing_done_rx. A finished task is
    // authoritative even if the client's cached processing flag is still set.
    processing_task
        .map(|handle| !handle.is_finished())
        .unwrap_or(client_is_processing)
}

/// Capture EOF before agent cleanup, including turns retained after disconnect.
/// Explicit protocol Detach does not call this. Serializes with resume claims,
/// and removing the connection makes repeated cleanup idempotent.
pub(super) async fn record_transport_closed(
    session_id: &str,
    connection_id: &str,
    client_connections: &Arc<RwLock<HashMap<String, ClientConnectionInfo>>>,
) {
    let mut connections = client_connections.write().await;
    let removed = connections.remove(connection_id);
    if removed.is_some_and(|info| info.session_id == session_id)
        && !connections
            .values()
            .any(|info| info.session_id == session_id)
        && !crate::server::reload_marker_active(RELOAD_DISCONNECT_MARKER_MAX_AGE)
    {
        crate::session::record_window_closed(session_id);
    }
}

/// Release transport-owned state without changing the live session or turn.
pub(super) async fn detach_client_attachment(
    session_id: &str,
    connection_id: &str,
    debug_id: &str,
    client_connections: &Arc<RwLock<HashMap<String, ClientConnectionInfo>>>,
    client_debug_state: &Arc<RwLock<ClientDebugState>>,
    swarm_members: &Arc<RwLock<HashMap<String, SwarmMember>>>,
) {
    client_debug_state.write().await.unregister(debug_id);
    client_connections.write().await.remove(connection_id);
    unregister_session_event_sender(swarm_members, session_id, connection_id).await;
}

#[expect(
    clippy::too_many_arguments,
    reason = "disconnect cleanup updates sessions, swarms, files, channels, debug state, and shutdown signals together"
)]
/// Returns the event task when a successor needs this lifecycle to finish its turn.
pub(super) async fn cleanup_client_connection(
    sessions: &SessionAgents,
    client_session_id: &str,
    client_is_processing: bool,
    continue_on_disconnect: bool,
    processing_task: &mut Option<tokio::task::JoinHandle<()>>,
    event_handle: tokio::task::JoinHandle<()>,
    swarm_members: &Arc<RwLock<HashMap<String, SwarmMember>>>,
    swarms_by_id: &Arc<RwLock<HashMap<String, HashSet<String>>>>,
    swarm_coordinators: &Arc<RwLock<HashMap<String, String>>>,
    swarm_plans: &Arc<RwLock<HashMap<String, VersionedPlan>>>,
    file_touch: &FileTouchService,
    channel_subscriptions: &ChannelSubscriptions,
    channel_subscriptions_by_session: &ChannelSubscriptions,
    client_debug_state: &Arc<RwLock<ClientDebugState>>,
    client_debug_id: &str,
    client_connections: &Arc<RwLock<HashMap<String, ClientConnectionInfo>>>,
    client_connection_id: &str,
    shutdown_signals: &Arc<RwLock<HashMap<String, InterruptSignal>>>,
    soft_interrupt_queues: &SessionInterruptQueues,
    event_history: &Arc<RwLock<std::collections::VecDeque<SwarmEvent>>>,
    event_counter: &Arc<std::sync::atomic::AtomicU64>,
    swarm_event_tx: &broadcast::Sender<SwarmEvent>,
    client_event_tx: &mpsc::UnboundedSender<crate::protocol::ServerEvent>,
    idle_reconnect_grace: Duration,
) -> Result<Option<tokio::task::JoinHandle<()>>> {
    let disposition = disconnect_disposition(disconnected_while_processing(
        client_is_processing,
        processing_task.as_ref(),
    ));
    let allow_reconnect = if disposition == DisconnectDisposition::Closed
        && !crate::session::session_exists(client_session_id)
    {
        let agent = sessions.read().await.get(client_session_id).cloned();
        agent.is_some_and(|agent| {
            agent
                .try_lock()
                .is_ok_and(|agent| agent.visible_conversation_message_count() == 0)
        })
    } else {
        false
    };
    let originally_registered = swarm_members.read().await.contains_key(client_session_id);

    record_transport_closed(client_session_id, client_connection_id, client_connections).await;

    detach_client_attachment(
        client_session_id,
        client_connection_id,
        client_debug_id,
        client_connections,
        client_debug_state,
        swarm_members,
    )
    .await;
    super::session_connections::sync_session_active_products_marker(
        client_session_id,
        client_connections,
        swarm_members,
    )
    .await;

    if processing_task.is_none() {
        // The window is gone, but a running summary belongs to the chat: save
        // it before the chat closes. The chat can be opened again meanwhile.
        super::compaction_finish::finish_compaction(client_session_id, sessions, swarm_members)
            .await;
    }

    if continue_on_disconnect {
        // Remote continuation is a session lifetime policy, not merely a
        // promise to finish the current turn. Idle coordinators must remain
        // addressable for worker reports and future wake turns after EOF.
        // Only transport-owned state was released above.
        if processing_task.is_some() {
            return Ok(Some(event_handle));
        }
        event_handle.abort();
        return Ok(None);
    }

    if allow_reconnect && !idle_reconnect_grace.is_zero() {
        // Empty roots intentionally have no snapshot. A replacement UI/SDK
        // connection needs a bounded opportunity to reclaim the live Agent,
        // without creating history entries for every briefly opened panel.
        // No registry or agent lock is held across the wait. Processing/crash
        // cleanup never enters this path.
        event_handle.abort();
        crate::logging::info(&format!(
            "Retaining idle unsaved session {} for reconnect grace",
            client_session_id
        ));
        let deadline = tokio::time::Instant::now() + idle_reconnect_grace;
        loop {
            if attachment_was_replaced(
                swarm_members,
                client_session_id,
                client_event_tx,
                originally_registered,
            )
            .await
                || client_connections
                    .read()
                    .await
                    .values()
                    .any(|info| info.session_id == client_session_id)
            {
                return Ok(None);
            }
            if tokio::time::Instant::now() >= deadline {
                break;
            }
            tokio::time::sleep_until(std::cmp::min(
                deadline,
                tokio::time::Instant::now() + Duration::from_millis(25),
            ))
            .await;
        }
    }

    // Release stale live ownership before slower cleanup so a reconnecting TUI can
    // reclaim the same session without tripping duplicate-attach guards.
    tokio::task::yield_now().await;

    // Resume claims use this same lock before accessing the sessions map.
    // Keep it through destructive cleanup so a successor cannot be claimed
    // between the check and session/status/control-handle removal.
    let connections = client_connections.write().await;
    let successor_connected = connections
        .values()
        .any(|info| info.session_id == client_session_id);
    let active_turn_owned_elsewhere = processing_task.is_none()
        && crate::turn_cancel_registry::has_active_turn(client_session_id);
    if successor_connected
        || active_turn_owned_elsewhere
        || (allow_reconnect
            && attachment_was_replaced(
                swarm_members,
                client_session_id,
                client_event_tx,
                originally_registered,
            )
            .await)
    {
        crate::logging::info(&format!(
            "Skipping destructive disconnect cleanup for {} because {}",
            client_session_id,
            if active_turn_owned_elsewhere {
                "an active turn is still running"
            } else {
                "another client is still attached"
            }
        ));
        // The lifecycle, not the socket, owns completion bookkeeping. Return
        // its writer handle so it can retain and await the task using the same
        // continuation path as an explicitly detached remote turn. Merely
        // dropping the JoinHandle here would lose completion/status handling.
        if processing_task.is_some() {
            return Ok(Some(event_handle));
        }
        event_handle.abort();
        return Ok(None);
    }

    // A live processing task owns the agent mutex. Abort it before trying to
    // persist the disconnect disposition; otherwise cleanup waits two seconds,
    // times out, and leaves the durable session `Active` precisely when an
    // interrupted desktop turn must become `Crashed`.
    if let Some(handle) = processing_task.take() {
        handle.abort();
        // Wait briefly for the aborted task future (and its strong
        // Arc<Mutex<Agent>> clones) to drop so SessionManager::owners is
        // vacant before the client immediately tries to reconnect.
        let _ = tokio::time::timeout(Duration::from_secs(2), handle).await;
    }

    {
        if let Some(agent_arc) = super::remove_session_entry(sessions, client_session_id).await {
            let lock_result =
                tokio::time::timeout(std::time::Duration::from_secs(2), agent_arc.lock()).await;

            match lock_result {
                Ok(mut agent) => {
                    // Concurrency telemetry delivery blocks (bounded at
                    // ~800ms) and is pure reporting. Finishing it inline held
                    // the server-wide connections lock for ~250ms on every
                    // disconnect, stalling the next client's attach. Detach
                    // the guard and finish it on a blocking worker instead.
                    if let Some(mut concurrency) = agent.take_concurrency_session() {
                        tokio::task::spawn_blocking(move || concurrency.finish());
                    }
                    match disposition {
                        DisconnectDisposition::Closed => {
                            agent.mark_closed();
                        }
                        DisconnectDisposition::Reloading => {
                            agent.mark_crashed(Some(
                                "Server reload interrupted processing".to_string(),
                            ));
                        }
                        DisconnectDisposition::Crashed => {
                            agent.mark_crashed(Some(
                                "Client disconnected while processing".to_string(),
                            ));
                        }
                    }

                    let memory_enabled = agent.memory_enabled();
                    let transcript = if memory_enabled {
                        Some(agent.build_transcript_for_extraction())
                    } else {
                        None
                    };
                    let sid = client_session_id.to_string();
                    let working_dir = agent.working_dir().map(|dir| dir.to_string());
                    drop(agent);
                    let event = match disposition {
                        DisconnectDisposition::Closed => {
                            crate::runtime_memory_log::RuntimeMemoryLogEvent::new(
                                "session_closed",
                                "client_disconnected",
                            )
                        }
                        DisconnectDisposition::Crashed => {
                            crate::runtime_memory_log::RuntimeMemoryLogEvent::new(
                                "session_crashed",
                                "client_disconnected_while_processing",
                            )
                        }
                        DisconnectDisposition::Reloading => {
                            crate::runtime_memory_log::RuntimeMemoryLogEvent::new(
                                "session_reloading",
                                "server_reload_disconnect",
                            )
                        }
                    }
                    .with_session_id(sid.clone())
                    .force_attribution();
                    crate::runtime_memory_log::emit_event(event);
                    if let Some(transcript) = transcript {
                        crate::memory_agent::trigger_final_extraction_with_dir(
                            transcript,
                            sid,
                            working_dir,
                        );
                    }
                }
                Err(_) => {
                    crate::logging::warn(&format!(
                        "Session {} cleanup timed out waiting for agent lock (stuck task); skipping graceful shutdown",
                        client_session_id
                    ));
                }
            }
        }
    }

    {
        let (status, detail) = match disposition {
            DisconnectDisposition::Closed => ("stopped", Some("disconnected".to_string())),
            DisconnectDisposition::Crashed => {
                ("crashed", Some("disconnect while running".to_string()))
            }
            DisconnectDisposition::Reloading => {
                ("stopped", Some("server reload in progress".to_string()))
            }
        };
        update_member_status(
            client_session_id,
            status,
            detail,
            swarm_members,
            swarms_by_id,
            Some(event_history),
            Some(event_counter),
            Some(swarm_event_tx),
        )
        .await;

        let (swarm_id, removed_name) = {
            let mut members = swarm_members.write().await;
            if let Some(member) = members.remove(client_session_id) {
                (member.swarm_id, member.friendly_name)
            } else {
                (None, None)
            }
        };
        crate::session_metrics::forget(client_session_id);
        super::live_status::forget(client_session_id);
        crate::session_effort::forget_session_effort(client_session_id);

        if let Some(ref swarm_id) = swarm_id {
            record_swarm_event(
                event_history,
                event_counter,
                swarm_event_tx,
                client_session_id.to_string(),
                removed_name.clone(),
                Some(swarm_id.clone()),
                SwarmEventType::MemberChange {
                    action: "left".to_string(),
                },
            )
            .await;
            remove_session_from_swarm(
                client_session_id,
                swarm_id,
                swarm_members,
                swarms_by_id,
                swarm_coordinators,
                swarm_plans,
            )
            .await;
        }
        remove_session_channel_subscriptions(
            client_session_id,
            channel_subscriptions,
            channel_subscriptions_by_session,
        )
        .await;
        file_touch.clear_session(client_session_id).await;
    }

    {
        let mut signals = shutdown_signals.write().await;
        signals.remove(client_session_id);
    }
    remove_background_tool_signal(client_session_id);
    remove_session_interrupt_queue(soft_interrupt_queues, client_session_id).await;

    drop(connections);
    event_handle.abort();
    Ok(None)
}

#[cfg(test)]
static DETACHED_RETIRE_GRACE_OVERRIDE_MS: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(u64::MAX);

pub(super) fn detached_session_retire_grace() -> Duration {
    #[cfg(test)]
    {
        let ms = DETACHED_RETIRE_GRACE_OVERRIDE_MS.load(std::sync::atomic::Ordering::Relaxed);
        if ms != u64::MAX {
            return Duration::from_millis(ms);
        }
    }
    IDLE_RECONNECT_GRACE
}

#[cfg(test)]
pub(super) struct DetachedRetireGraceGuard {
    previous: u64,
}

#[cfg(test)]
impl DetachedRetireGraceGuard {
    pub(super) fn set(grace: Duration) -> Self {
        let previous = DETACHED_RETIRE_GRACE_OVERRIDE_MS.swap(
            grace.as_millis().min(u64::MAX as u128 - 1) as u64,
            std::sync::atomic::Ordering::Relaxed,
        );
        Self { previous }
    }
}

#[cfg(test)]
impl Drop for DetachedRetireGraceGuard {
    fn drop(&mut self) {
        DETACHED_RETIRE_GRACE_OVERRIDE_MS
            .store(self.previous, std::sync::atomic::Ordering::Relaxed);
    }
}

/// Whether `session_id` started `other`, directly or through its agents.
fn started(members: &HashMap<String, SwarmMember>, session_id: &str, other: &str) -> bool {
    let mut current = other;
    for _ in 0..members.len() {
        let parent = members
            .get(current)
            .and_then(|member| member.report_back_to_session_id.as_deref());
        match parent {
            Some(parent) if parent == session_id => return other != session_id,
            Some(parent) => current = parent,
            None => return false,
        }
    }
    false
}

/// Whether agents of `session_id` still work, or a window shows the chat of one of
/// them. They report to it, and the window will come back to it.
async fn leads_agents(
    session_id: &str,
    swarm_members: &Arc<RwLock<HashMap<String, SwarmMember>>>,
    client_connections: &Arc<RwLock<HashMap<String, ClientConnectionInfo>>>,
) -> bool {
    let shown: HashSet<String> = {
        let connections = client_connections.read().await;
        let windows = connections
            .values()
            .filter(|info| !info.is_transient_observer);
        windows.map(|info| info.session_id.clone()).collect()
    };
    let members = swarm_members.read().await;
    members.values().any(|member| {
        let ended = matches!(
            member.status.as_str(),
            "ready" | "completed" | "done" | "stopped" | "failed" | "crashed"
        );
        (!ended || shown.contains(&member.session_id))
            && started(&members, session_id, &member.session_id)
    })
}

/// Whether a session was started by one that is still there.
pub(super) fn is_agent(members: &HashMap<String, SwarmMember>, session_id: &str) -> bool {
    let parent = members
        .get(session_id)
        .and_then(|member| member.report_back_to_session_id.as_ref());
    parent.is_some_and(|parent| parent != session_id && members.contains_key(parent))
}

/// Whether an idle session must stay when its window goes to another chat: it is an
/// agent, or it leads agents. Without this the main agent lost its team as soon as
/// its window showed the chat of an agent.
pub(super) async fn team_needs(
    session_id: &str,
    swarm_members: &Arc<RwLock<HashMap<String, SwarmMember>>>,
    client_connections: &Arc<RwLock<HashMap<String, ClientConnectionInfo>>>,
) -> bool {
    let is_agent = is_agent(&*swarm_members.read().await, session_id);
    is_agent || leads_agents(session_id, swarm_members, client_connections).await
}

/// How often a session without a window looks whether its agents still work.
const TEAM_CHECK: Duration = Duration::from_secs(1);

/// Retire a non-headless session whose turn was detached during a cross-session
/// `ResumeSession` switch once the turn completes and no client reattaches
/// within `grace`. Removing the `SwarmMember` drops its headless `drain_tx`
/// channel so the drain task exits cleanly instead of leaking until daemon
/// restart. A summary that is still running is saved first. A session stays as
/// long as it leads agents, and through the turns that their reports start.
#[expect(
    clippy::too_many_arguments,
    reason = "retiring an unclaimed detached session cleans up sessions, swarms, files, channels, and control registries"
)]
pub(super) async fn retire_unclaimed_detached_session(
    session_id: &str,
    sessions: &SessionAgents,
    swarm_members: &Arc<RwLock<HashMap<String, SwarmMember>>>,
    swarms_by_id: &Arc<RwLock<HashMap<String, HashSet<String>>>>,
    swarm_coordinators: &Arc<RwLock<HashMap<String, String>>>,
    swarm_plans: &Arc<RwLock<HashMap<String, VersionedPlan>>>,
    file_touch: &FileTouchService,
    channel_subscriptions: &ChannelSubscriptions,
    channel_subscriptions_by_session: &ChannelSubscriptions,
    client_connections: &Arc<RwLock<HashMap<String, ClientConnectionInfo>>>,
    shutdown_signals: &Arc<RwLock<HashMap<String, InterruptSignal>>>,
    soft_interrupt_queues: &SessionInterruptQueues,
    event_history: &Arc<RwLock<std::collections::VecDeque<SwarmEvent>>>,
    event_counter: &Arc<std::sync::atomic::AtomicU64>,
    swarm_event_tx: &broadcast::Sender<SwarmEvent>,
    grace: Duration,
) -> bool {
    let mut deadline = tokio::time::Instant::now() + grace;
    let mut has_led = false;
    loop {
        let leads = leads_agents(session_id, swarm_members, client_connections).await;
        has_led |= leads;
        let works = crate::turn_cancel_registry::has_active_turn(session_id);
        if client_connections
            .read()
            .await
            .values()
            .any(|info| info.session_id == session_id)
            || (works && !has_led)
            || swarm_members
                .read()
                .await
                .get(session_id)
                .is_some_and(|member| member.is_headless)
            || !sessions.read().await.contains_key(session_id)
        {
            return false;
        }
        if leads || works {
            tokio::time::sleep(TEAM_CHECK.min(grace)).await;
            deadline = tokio::time::Instant::now() + grace;
            continue;
        }
        if super::live_status::is_compacting(session_id) {
            super::compaction_finish::finish_compaction(session_id, sessions, swarm_members).await;
            deadline = tokio::time::Instant::now() + grace;
            continue;
        }
        let now = tokio::time::Instant::now();
        if now >= deadline {
            break;
        }
        tokio::time::sleep_until(std::cmp::min(deadline, now + Duration::from_millis(25))).await;
    }

    // Hold `client_connections` write lock across retirement so a concurrent
    // `ResumeSession` cannot claim this session mid-eviction (same lock order
    // `client_connections` -> `sessions` as `cleanup_client_connection`).
    let connections = client_connections.write().await;
    if connections
        .values()
        .any(|info| info.session_id == session_id)
        || crate::turn_cancel_registry::has_active_turn(session_id)
        || swarm_members
            .read()
            .await
            .get(session_id)
            .is_some_and(|member| member.is_headless)
    {
        return false;
    }

    let mut retired = false;
    if let Some(agent_arc) = super::remove_session_entry(sessions, session_id).await {
        retired = true;
        crate::session_env::remove_session_env(session_id);
        match tokio::time::timeout(Duration::from_secs(2), agent_arc.lock()).await {
            Ok(mut agent) => {
                if let Some(mut concurrency) = agent.take_concurrency_session() {
                    tokio::task::spawn_blocking(move || concurrency.finish());
                }
                agent.mark_closed();
                let memory_enabled = agent.memory_enabled();
                let transcript = if memory_enabled {
                    Some(agent.build_transcript_for_extraction())
                } else {
                    None
                };
                let working_dir = agent.working_dir().map(|dir| dir.to_string());
                drop(agent);
                crate::runtime_memory_log::emit_event(
                    crate::runtime_memory_log::RuntimeMemoryLogEvent::new(
                        "session_closed",
                        "detached_session_retired",
                    )
                    .with_session_id(session_id.to_string())
                    .force_attribution(),
                );
                if let Some(transcript) = transcript {
                    crate::memory_agent::trigger_final_extraction_with_dir(
                        transcript,
                        session_id.to_string(),
                        working_dir,
                    );
                }
            }
            Err(_) => {
                crate::logging::warn(&format!(
                    "Detached session {} retirement timed out waiting for agent lock",
                    session_id
                ));
            }
        }
    }

    update_member_status(
        session_id,
        "stopped",
        Some("detached session retired".to_string()),
        swarm_members,
        swarms_by_id,
        Some(event_history),
        Some(event_counter),
        Some(swarm_event_tx),
    )
    .await;

    let (swarm_id, removed_name) = {
        let mut members = swarm_members.write().await;
        if let Some(member) = members.remove(session_id) {
            retired = true;
            (member.swarm_id, member.friendly_name)
        } else {
            (None, None)
        }
    };
    crate::session_metrics::forget(session_id);
    super::live_status::forget(session_id);
    crate::session_effort::forget_session_effort(session_id);

    if let Some(ref swarm_id) = swarm_id {
        record_swarm_event(
            event_history,
            event_counter,
            swarm_event_tx,
            session_id.to_string(),
            removed_name,
            Some(swarm_id.clone()),
            SwarmEventType::MemberChange {
                action: "left".to_string(),
            },
        )
        .await;
        remove_session_from_swarm(
            session_id,
            swarm_id,
            swarm_members,
            swarms_by_id,
            swarm_coordinators,
            swarm_plans,
        )
        .await;
    }
    remove_session_channel_subscriptions(
        session_id,
        channel_subscriptions,
        channel_subscriptions_by_session,
    )
    .await;
    file_touch.clear_session(session_id).await;
    shutdown_signals.write().await.remove(session_id);
    remove_background_tool_signal(session_id);
    remove_session_interrupt_queue(soft_interrupt_queues, session_id).await;

    drop(connections);
    retired
}

#[cfg(test)]
#[path = "window_closure_tests.rs"]
mod window_closure_tests;

#[cfg(test)]
#[path = "client_disconnect_grace_tests.rs"]
mod grace_tests;

#[cfg(test)]
mod tests {
    use super::{DisconnectDisposition, disconnect_disposition, disconnected_while_processing};

    #[test]
    fn idle_disconnect_is_closed() {
        assert_eq!(disconnect_disposition(false), DisconnectDisposition::Closed);
    }

    #[tokio::test]
    async fn completed_task_overrides_stale_processing_flag() {
        let task = tokio::spawn(async {});
        while !task.is_finished() {
            tokio::task::yield_now().await;
        }
        assert_eq!(
            disconnect_disposition(disconnected_while_processing(true, Some(&task))),
            DisconnectDisposition::Closed
        );
    }

    #[tokio::test]
    async fn unfinished_task_is_processing_even_without_cached_flag() {
        let task = tokio::spawn(std::future::pending::<()>());
        assert!(disconnected_while_processing(false, Some(&task)));
        task.abort();
        assert!(disconnected_while_processing(true, None));
        assert!(!disconnected_while_processing(false, None));
    }

    #[test]
    fn running_disconnect_without_reload_is_crash() {
        let _guard = crate::storage::lock_test_env();
        crate::server::clear_reload_marker();
        assert_eq!(disconnect_disposition(true), DisconnectDisposition::Crashed);
    }

    #[test]
    fn running_disconnect_during_reload_is_expected() {
        let _guard = crate::storage::lock_test_env();
        let runtime = tempfile::TempDir::new().expect("create runtime dir");
        crate::env::set_var("RAYU_RUNTIME_DIR", runtime.path());
        crate::server::clear_reload_marker();
        crate::server::write_reload_state(
            "test-request",
            "test-hash",
            crate::server::ReloadPhase::Starting,
            None,
        );
        assert_eq!(
            disconnect_disposition(true),
            DisconnectDisposition::Reloading
        );
        assert_eq!(disconnect_disposition(false), DisconnectDisposition::Closed);
        crate::server::clear_reload_marker();
        crate::env::remove_var("RAYU_RUNTIME_DIR");
    }

    #[test]
    fn running_disconnect_during_recent_socket_ready_reload_is_expected() {
        let _guard = crate::storage::lock_test_env();
        let runtime = tempfile::TempDir::new().expect("create runtime dir");
        crate::env::set_var("RAYU_RUNTIME_DIR", runtime.path());
        crate::server::clear_reload_marker();
        crate::server::write_reload_state(
            "test-request",
            "test-hash",
            crate::server::ReloadPhase::SocketReady,
            None,
        );
        assert_eq!(
            disconnect_disposition(true),
            DisconnectDisposition::Reloading
        );
        crate::server::clear_reload_marker();
        crate::env::remove_var("RAYU_RUNTIME_DIR");
    }
}
