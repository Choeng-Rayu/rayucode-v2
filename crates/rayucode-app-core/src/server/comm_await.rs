use super::await_members_state::{
    PersistedAwaitMembersState, all_pending_await_members_including_expired, ensure_pending_state,
    load_state, persist_final_response, request_key, save_state,
};
use super::{AwaitMembersRuntime, SwarmEvent, SwarmMember};
use crate::bus::{Bus, BusEvent, SwarmAwaitCompleted, UiActivity};
use crate::protocol::{AwaitedMemberStatus, ServerEvent, format_comm_awaited_members_with_reports};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::{RwLock, broadcast, mpsc};

async fn find_foreign_swarm_requested_ids(
    swarm_id: &str,
    requested_ids: &[String],
    swarm_members: &Arc<RwLock<HashMap<String, SwarmMember>>>,
) -> Vec<String> {
    if requested_ids.is_empty() {
        return Vec::new();
    }
    let members = swarm_members.read().await;
    requested_ids
        .iter()
        .filter(|session_id| {
            members
                .get(session_id.as_str())
                .is_some_and(|member| member.swarm_id.as_deref() != Some(swarm_id))
        })
        .cloned()
        .collect()
}

async fn final_response_contains_foreign_member(
    swarm_id: &str,
    response_members: &[AwaitedMemberStatus],
    swarm_members: &Arc<RwLock<HashMap<String, SwarmMember>>>,
) -> bool {
    let members = swarm_members.read().await;
    response_members.iter().any(|entry| {
        members
            .get(&entry.session_id)
            .is_some_and(|member| member.swarm_id.as_deref() != Some(swarm_id))
    })
}

pub(super) async fn awaited_member_statuses(
    req_session_id: &str,
    swarm_id: &str,
    requested_ids: &[String],
    target_status: &[String],
    swarm_members: &Arc<RwLock<HashMap<String, SwarmMember>>>,
    swarms_by_id: &Arc<RwLock<HashMap<String, HashSet<String>>>>,
) -> Vec<AwaitedMemberStatus> {
    let watch_ids: Vec<String> = if requested_ids.is_empty() {
        let mut watch_ids: Vec<String> = {
            let swarms = swarms_by_id.read().await;
            swarms
                .get(swarm_id)
                .map(|sessions| {
                    sessions
                        .iter()
                        .filter(|session_id| session_id.as_str() != req_session_id)
                        .cloned()
                        .collect()
                })
                .unwrap_or_default()
        };
        watch_ids.sort();
        watch_ids
    } else {
        requested_ids.to_vec()
    };

    let members = swarm_members.read().await;
    watch_ids
        .iter()
        .map(|session_id| {
            let (name, status, completion_report) = members
                .get(session_id)
                .filter(|member| member.swarm_id.as_deref() == Some(swarm_id))
                .map(|member| {
                    (
                        member.friendly_name.clone(),
                        member.status.clone(),
                        member.latest_completion_report.clone(),
                    )
                })
                .unwrap_or((None, "unknown".to_string(), None));
            let done = target_status.contains(&status)
                || (status == "unknown"
                    && (target_status.contains(&"stopped".to_string())
                        || target_status.contains(&"completed".to_string())));
            AwaitedMemberStatus {
                session_id: session_id.clone(),
                friendly_name: name,
                status,
                done,
                completion_report,
            }
        })
        .collect()
}

const MAX_AWAIT_TIMEOUT_SECS: u64 = 24 * 60 * 60;
const MAX_ACTIVE_AWAITS_PER_SESSION: usize = 32;

fn short_member_name(member: &AwaitedMemberStatus) -> String {
    member
        .friendly_name
        .clone()
        .unwrap_or_else(|| rayucode_swarm_core::short_session_id(&member.session_id))
}

pub(super) fn timeout_summary(member_statuses: &[AwaitedMemberStatus]) -> String {
    let pending: Vec<String> = member_statuses
        .iter()
        .filter(|member| !member.done)
        .map(|member| format!("{} ({})", short_member_name(member), member.status))
        .collect();
    format!("Timed out. Still waiting on: {}", pending.join(", "))
}

fn completion_summary(member_statuses: &[AwaitedMemberStatus]) -> String {
    let done_names: Vec<String> = member_statuses.iter().map(short_member_name).collect();
    format!(
        "All {} members are done: {}",
        done_names.len(),
        done_names.join(", ")
    )
}

pub(super) fn completion_mode(mode: Option<&str>) -> &str {
    match mode {
        Some("any") => "any",
        _ => "all",
    }
}

pub(super) fn mode_satisfied(member_statuses: &[AwaitedMemberStatus], mode: Option<&str>) -> bool {
    match completion_mode(mode) {
        "any" => member_statuses.iter().any(|status| status.done),
        _ => member_statuses.iter().all(|status| status.done),
    }
}

pub(super) fn mode_summary(member_statuses: &[AwaitedMemberStatus], mode: Option<&str>) -> String {
    match completion_mode(mode) {
        "any" => {
            let matching: Vec<String> = member_statuses
                .iter()
                .filter(|member| member.done)
                .map(short_member_name)
                .collect();
            format!(
                "Matched {} member{}: {}",
                matching.len(),
                if matching.len() == 1 { "" } else { "s" },
                matching.join(", ")
            )
        }
        _ => completion_summary(member_statuses),
    }
}

pub(super) fn deadline_to_instant(deadline_unix_ms: u64) -> tokio::time::Instant {
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;
    tokio::time::Instant::now() + Duration::from_millis(deadline_unix_ms.saturating_sub(now_ms))
}

pub(super) async fn respond_to_waiters(
    runtime: &AwaitMembersRuntime,
    key: &str,
    completed: bool,
    members: Vec<AwaitedMemberStatus>,
    summary: String,
) {
    for (request_id, client_event_tx) in runtime.take_waiters(key).await {
        let _ = client_event_tx.send(ServerEvent::CommAwaitMembersResponse {
            id: request_id,
            completed,
            members: members.clone(),
            summary: summary.clone(),
            background_started: false,
        });
    }
    runtime.clear_active(key).await;
}

/// Build the swarm-flavored completion notification body delivered to the
/// requesting agent when a backgrounded await finishes. Reuses the same
/// member-status + completion-report rendering as the blocking tool result so
/// the agent sees consistent output whether it waited inline or in the
/// background.
fn background_completion_notification(
    completed: bool,
    summary: &str,
    members: &[AwaitedMemberStatus],
) -> String {
    let reports = HashMap::new();
    let body = format_comm_awaited_members_with_reports(completed, summary, members, &reports);
    format!("🐝 **Swarm await finished**\n\n{}", body)
}

/// Reload the latest persisted pending state for `state.key`, if any. Delivery
/// prefs (background/notify/wake) can be updated by duplicate requests after a
/// watcher captured its own copy at spawn, so re-reading before exit/finalize
/// keeps the watcher in sync with what the requesting tool was last told.
fn refresh_pending_state(state: &PersistedAwaitMembersState) -> Option<PersistedAwaitMembersState> {
    load_state(&state.key).filter(|current| {
        current.created_at_unix_ms == state.created_at_unix_ms && current.is_pending()
    })
}

/// Persist the terminal result, reply to any blocking socket waiters, and, when
/// the await was started in background mode, publish a `SwarmAwaitCompleted`
/// bus event so the server's bus monitor can wake/notify the requesting agent
/// the same way background tasks do.
async fn finalize_await(
    runtime: &AwaitMembersRuntime,
    state: &PersistedAwaitMembersState,
    completed: bool,
    members: Vec<AwaitedMemberStatus>,
    summary: String,
) {
    let _activity = crate::runtime_activity::global()
        .enter_session(&state.session_id)
        .await;
    // Deliver with the latest persisted prefs: a duplicate request may have
    // changed background/notify/wake after the caller captured this copy.
    let state = refresh_pending_state(state).unwrap_or_else(|| state.clone());
    let (state, newly_finalized) =
        persist_final_response(&state, completed, members.clone(), summary.clone());

    if newly_finalized && state.background && (state.notify || state.wake) {
        let notification = background_completion_notification(completed, &summary, &members);
        Bus::global().publish(BusEvent::SwarmAwaitCompleted(SwarmAwaitCompleted {
            session_id: state.session_id.clone(),
            completed,
            summary: summary.clone(),
            notification,
            notify: state.notify,
            wake: state.wake,
        }));
    }

    let Some(result) = state.final_response.as_ref() else {
        crate::logging::error(&format!(
            "Await {} has no final response after finalization",
            state.dependency_id()
        ));
        // Even a violated finalization invariant must release socket waiters.
        respond_to_waiters(
            runtime,
            &state.dependency_id(),
            false,
            members,
            "Await finalization failed: no terminal response was produced".to_string(),
        )
        .await;
        return;
    };
    respond_to_waiters(
        runtime,
        &state.dependency_id(),
        result.completed,
        result.members.clone(),
        result.summary.clone(),
    )
    .await;
}

pub(super) async fn spawn_or_resume_await_members(
    state: PersistedAwaitMembersState,
    req_session_id: String,
    swarm_members: Arc<RwLock<HashMap<String, SwarmMember>>>,
    swarms_by_id: Arc<RwLock<HashMap<String, HashSet<String>>>>,
    swarm_event_tx: broadcast::Sender<SwarmEvent>,
    await_members_runtime: AwaitMembersRuntime,
) {
    let key = state.dependency_id();
    let swarm_id = state.swarm_id.clone();
    let requested_ids = state.requested_ids.clone();
    let target_status = state.target_status.clone();
    let mode = state.mode.clone();

    tokio::spawn(async move {
        let mut event_rx = swarm_event_tx.subscribe();
        let deadline = deadline_to_instant(state.deadline_unix_ms);

        loop {
            let member_statuses = awaited_member_statuses(
                &req_session_id,
                &swarm_id,
                &requested_ids,
                &target_status,
                &swarm_members,
                &swarms_by_id,
            )
            .await;

            if member_statuses.is_empty() {
                let summary = "No other members in swarm to wait for.".to_string();
                finalize_await(&await_members_runtime, &state, true, vec![], summary).await;
                return;
            }

            if mode_satisfied(&member_statuses, mode.as_deref()) {
                let summary = mode_summary(&member_statuses, mode.as_deref());
                finalize_await(
                    &await_members_runtime,
                    &state,
                    true,
                    member_statuses,
                    summary,
                )
                .await;
                return;
            }

            // Blocking waits stop watching once every socket waiter has
            // disconnected. Background watchers have no socket waiter, so they
            // keep running until they resolve or hit the deadline, delivering
            // the result via notify/wake. Re-read the persisted prefs here: a
            // duplicate request may have upgraded this wait to background mode
            // after this watcher was spawned with a blocking-state copy.
            let is_background = refresh_pending_state(&state)
                .map(|latest| latest.background)
                .unwrap_or(state.background);
            if !is_background
                && await_members_runtime
                    .clear_active_if_no_open_waiters(&key)
                    .await
            {
                return;
            }

            tokio::select! {
                _ = tokio::time::sleep_until(deadline) => {
                    let summary = timeout_summary(&member_statuses);
                    finalize_await(&await_members_runtime, &state, false, member_statuses, summary).await;
                    return;
                }
                event = event_rx.recv() => {
                    match event {
                        Ok(event) => {
                            if event.swarm_id.as_deref() != Some(swarm_id.as_str()) {
                                continue;
                            }
                        }
                        Err(broadcast::error::RecvError::Lagged(n)) => {
                            // Dropped events are recoverable: the loop re-reads
                            // member statuses from shared state at the top, so
                            // just keep watching instead of orphaning the wait.
                            crate::logging::info(&format!(
                                "await_members watcher lagged by {} swarm events; re-checking statuses",
                                n
                            ));
                            continue;
                        }
                        Err(broadcast::error::RecvError::Closed) => {
                            await_members_runtime.clear_active(&key).await;
                            return;
                        }
                    }
                }
            }
        }
    });
}

pub(super) struct CommAwaitMembersContext<'a> {
    pub client_event_tx: &'a mpsc::UnboundedSender<ServerEvent>,
    pub swarm_members: &'a Arc<RwLock<HashMap<String, SwarmMember>>>,
    pub swarms_by_id: &'a Arc<RwLock<HashMap<String, HashSet<String>>>>,
    pub swarm_event_tx: &'a broadcast::Sender<SwarmEvent>,
    pub await_members_runtime: &'a AwaitMembersRuntime,
}

#[expect(
    clippy::too_many_arguments,
    reason = "await request carries protocol fields plus delivery flags; grouping would churn many call sites"
)]
pub(super) async fn handle_comm_await_members(
    id: u64,
    req_session_id: String,
    target_status: Vec<String>,
    requested_ids: Vec<String>,
    mode: Option<String>,
    timeout_secs: Option<u64>,
    background: bool,
    notify: bool,
    wake: bool,
    ctx: CommAwaitMembersContext<'_>,
) {
    let swarm_id = {
        let members = ctx.swarm_members.read().await;
        members
            .get(&req_session_id)
            .and_then(|member| member.swarm_id.clone())
    };

    if let Some(swarm_id) = swarm_id {
        let foreign_ids =
            find_foreign_swarm_requested_ids(&swarm_id, &requested_ids, ctx.swarm_members).await;
        if !foreign_ids.is_empty() {
            let _ = ctx.client_event_tx.send(ServerEvent::Error {
                id,
                message: format!(
                    "Cannot await session(s) outside your swarm: {}",
                    foreign_ids.join(", ")
                ),
                retry_after_secs: None,
            });
            return;
        }

        let key = request_key(
            &req_session_id,
            &swarm_id,
            &requested_ids,
            &target_status,
            mode.as_deref(),
        );
        let mut persisted = load_state(&key);

        let initial_statuses = awaited_member_statuses(
            &req_session_id,
            &swarm_id,
            &requested_ids,
            &target_status,
            ctx.swarm_members,
            ctx.swarms_by_id,
        )
        .await;

        if let Some(final_response) = persisted
            .as_ref()
            .filter(|state| state.swarm_id == swarm_id)
            .and_then(|state| state.final_response.clone())
        {
            let has_foreign = final_response_contains_foreign_member(
                &swarm_id,
                &final_response.members,
                ctx.swarm_members,
            )
            .await;
            let current_still_satisfies = !has_foreign
                && (initial_statuses.is_empty()
                    || mode_satisfied(&initial_statuses, mode.as_deref()));
            if current_still_satisfies {
                let _ = ctx
                    .client_event_tx
                    .send(ServerEvent::CommAwaitMembersResponse {
                        id,
                        completed: final_response.completed,
                        members: final_response.members,
                        summary: final_response.summary,
                        background_started: false,
                    });
                return;
            }

            persisted = None;
        }

        if initial_statuses.is_empty() {
            let _ = ctx
                .client_event_tx
                .send(ServerEvent::CommAwaitMembersResponse {
                    id,
                    completed: true,
                    members: vec![],
                    summary: "No other members in swarm to wait for.".to_string(),
                    background_started: false,
                });
            return;
        }

        // Already satisfied right now: answer inline regardless of background
        // mode. There is nothing to wait for, so the agent should get the
        // result immediately instead of a "watching in background" stub.
        if mode_satisfied(&initial_statuses, mode.as_deref()) {
            let summary = mode_summary(&initial_statuses, mode.as_deref());
            let _ = ctx
                .client_event_tx
                .send(ServerEvent::CommAwaitMembersResponse {
                    id,
                    completed: true,
                    members: initial_statuses,
                    summary,
                    background_started: false,
                });
            return;
        }

        let clamped_timeout_secs = timeout_secs
            .unwrap_or(3600)
            .clamp(1, MAX_AWAIT_TIMEOUT_SECS);
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;
        let requested_deadline = now_ms.saturating_add(clamped_timeout_secs.saturating_mul(1000));
        let mut state = persisted.unwrap_or_else(|| {
            ensure_pending_state(
                &key,
                &req_session_id,
                &swarm_id,
                &requested_ids,
                &target_status,
                mode.as_deref(),
                requested_deadline,
                background,
                notify,
                wake,
            )
        });

        // When reusing a persisted pending state (e.g. a resumed call after
        // reload, or a duplicate request), let the latest call's delivery prefs
        // win so the watcher and tool response stay in sync. The deadline is
        // intentionally preserved from the original request.
        if state.background != background || state.notify != notify || state.wake != wake {
            state.background = background;
            state.notify = notify;
            state.wake = wake;
            save_state(&state);
        }

        let already_expired = state.deadline_unix_ms <= now_ms;
        // A completed generation may still be draining socket waiters while
        // this new one starts. Never share runtime ownership between them.
        let runtime_key = state.dependency_id();

        if !already_expired
            && !ctx.await_members_runtime.is_active(&runtime_key).await
            && ctx
                .await_members_runtime
                .active_count_for_session(&req_session_id)
                .await
                >= MAX_ACTIVE_AWAITS_PER_SESSION
        {
            let _ = ctx.client_event_tx.send(ServerEvent::Error {
                id,
                message: format!(
                    "Too many concurrent await_members watchers for session (limit {MAX_ACTIVE_AWAITS_PER_SESSION}). Wait for existing watches to resolve."
                ),
                retry_after_secs: Some(5),
            });
            return;
        }

        // Background mode: hand off to a detached watcher and answer the tool
        // immediately so the requesting turn stays responsive. Completion is
        // delivered later via notify/wake.
        if background {
            let dependency_id = state.dependency_id();
            if already_expired {
                let summary = timeout_summary(&initial_statuses);
                finalize_await(
                    ctx.await_members_runtime,
                    &state,
                    false,
                    initial_statuses.clone(),
                    summary.clone(),
                )
                .await;
                // Answer the requesting tool call directly: no waiter was
                // registered for this request (waiters are only added in the
                // blocking branch), so without this the socket call would hang
                // until its client-side timeout.
                let _ = ctx
                    .client_event_tx
                    .send(ServerEvent::CommAwaitMembersResponse {
                        id,
                        completed: false,
                        members: initial_statuses,
                        summary,
                        background_started: false,
                    });
                return;
            }

            if ctx
                .await_members_runtime
                .mark_active_for_session_if_new(&runtime_key, &req_session_id)
                .await
            {
                publish_await_started_card(&state, &initial_statuses);
                spawn_or_resume_await_members(
                    state,
                    req_session_id,
                    ctx.swarm_members.clone(),
                    ctx.swarms_by_id.clone(),
                    ctx.swarm_event_tx.clone(),
                    ctx.await_members_runtime.clone(),
                )
                .await;
            }

            let summary = format!(
                "{}\n\nDependency ID: `{dependency_id}`. Set todo.waiting_on to [\"{dependency_id}\"] for work that must wait. It blocks only while this await is pending and releases on completion or timeout, including across reloads.",
                background_started_summary(&initial_statuses, mode.as_deref(), wake)
            );
            let _ = ctx
                .client_event_tx
                .send(ServerEvent::CommAwaitMembersResponse {
                    id,
                    completed: false,
                    members: initial_statuses,
                    summary,
                    background_started: true,
                });
            return;
        }

        // Blocking mode: register a socket waiter and claim watcher ownership
        // atomically under one lock so an exiting watcher cannot orphan it.
        if already_expired {
            ctx.await_members_runtime
                .add_waiter(&runtime_key, id, ctx.client_event_tx)
                .await;
            let summary = timeout_summary(&initial_statuses);
            let _ =
                persist_final_response(&state, false, initial_statuses.clone(), summary.clone());
            respond_to_waiters(
                ctx.await_members_runtime,
                &runtime_key,
                false,
                initial_statuses,
                summary,
            )
            .await;
            return;
        }

        if ctx
            .await_members_runtime
            .register_waiter_and_claim_active(
                &runtime_key,
                &req_session_id,
                id,
                ctx.client_event_tx,
            )
            .await
        {
            spawn_or_resume_await_members(
                state,
                req_session_id,
                ctx.swarm_members.clone(),
                ctx.swarms_by_id.clone(),
                ctx.swarm_event_tx.clone(),
                ctx.await_members_runtime.clone(),
            )
            .await;
        }
    } else {
        let _ = ctx.client_event_tx.send(ServerEvent::Error {
            id,
            message: "Not in a swarm. Use a git repository to enable swarm features.".to_string(),
            retry_after_secs: None,
        });
    }
}

/// One-line summary returned to the tool when a wait is handed off to a
/// background watcher.
fn background_started_summary(
    member_statuses: &[AwaitedMemberStatus],
    mode: Option<&str>,
    wake: bool,
) -> String {
    let pending: Vec<String> = member_statuses
        .iter()
        .filter(|member| !member.done)
        .map(short_member_name)
        .collect();
    let scope = match completion_mode(mode) {
        "any" => "any of",
        _ => "all of",
    };
    let delivery = if wake {
        "You'll be woken with the result when it resolves."
    } else {
        "A notification will appear when it resolves."
    };
    if pending.is_empty() {
        format!("Watching swarm members in the background. {}", delivery)
    } else {
        format!(
            "Watching {} {} in the background. {}",
            scope,
            pending.join(", "),
            delivery
        )
    }
}

/// Emit a swarm-flavored "await started" activity card so attached clients show
/// that a background watcher is now running for this session.
fn publish_await_started_card(
    state: &PersistedAwaitMembersState,
    member_statuses: &[AwaitedMemberStatus],
) {
    if !state.notify {
        return;
    }
    let pending: Vec<String> = member_statuses
        .iter()
        .filter(|member| !member.done)
        .map(short_member_name)
        .collect();
    let watching = if pending.is_empty() {
        "swarm members".to_string()
    } else {
        pending.join(", ")
    };
    Bus::global().publish(BusEvent::UiActivity(UiActivity::background(
        Some(state.session_id.clone()),
        format!(
            "🐝 **Swarm await started** · watching `{}`\n\nRayu is waiting for these members in the background and will report back when they finish.",
            watching
        ),
        Some(format!("Swarm await started · {}", watching)),
    )));
}

/// Re-spawn detached watchers for every pending background `await_members`
/// state after a server (re)start. Blocking waits are intentionally skipped:
/// their requesting tool call is parked on a socket that no longer exists, and
/// the agent is told to rerun the wait after reload. Background waits, by
/// contrast, deliver via notify/wake, so they can resume transparently.
pub(super) async fn resume_background_awaits(
    swarm_members: &Arc<RwLock<HashMap<String, SwarmMember>>>,
    swarms_by_id: &Arc<RwLock<HashMap<String, HashSet<String>>>>,
    swarm_event_tx: &broadcast::Sender<SwarmEvent>,
    await_members_runtime: &AwaitMembersRuntime,
) {
    let pending: Vec<PersistedAwaitMembersState> = all_pending_await_members_including_expired()
        .into_iter()
        .filter(|state| state.background)
        .collect();
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;

    let mut resumed = 0usize;
    let mut expired = 0usize;
    for state in pending {
        // Deadline passed while the server was down: the wait can never
        // resolve, so finalize it as a timeout now so the promised
        // notify/wake still fires instead of the await silently vanishing.
        if state.deadline_unix_ms <= now_ms {
            let member_statuses = awaited_member_statuses(
                &state.session_id,
                &state.swarm_id,
                &state.requested_ids,
                &state.target_status,
                swarm_members,
                swarms_by_id,
            )
            .await;
            let (completed, summary) = if member_statuses.is_empty() {
                (true, "No other members in swarm to wait for.".to_string())
            } else if mode_satisfied(&member_statuses, state.mode.as_deref()) {
                (true, mode_summary(&member_statuses, state.mode.as_deref()))
            } else {
                (false, timeout_summary(&member_statuses))
            };
            finalize_await(
                await_members_runtime,
                &state,
                completed,
                member_statuses,
                summary,
            )
            .await;
            expired += 1;
            continue;
        }

        let key = state.dependency_id();
        if await_members_runtime.mark_active_if_new(&key).await {
            let req_session_id = state.session_id.clone();
            spawn_or_resume_await_members(
                state,
                req_session_id,
                swarm_members.clone(),
                swarms_by_id.clone(),
                swarm_event_tx.clone(),
                await_members_runtime.clone(),
            )
            .await;
            resumed += 1;
        }
    }

    if resumed > 0 || expired > 0 {
        crate::logging::info(&format!(
            "Resumed {} background swarm await watcher(s) after startup ({} finalized as expired)",
            resumed, expired
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    fn make_member(
        session_id: &str,
        swarm_id: &str,
        friendly_name: &str,
        status: &str,
        report: Option<&str>,
    ) -> SwarmMember {
        let (event_tx, _rx) = mpsc::unbounded_channel();
        SwarmMember {
            session_id: session_id.to_string(),
            event_tx,
            event_txs: HashMap::new(),
            working_dir: None,
            swarm_id: Some(swarm_id.to_string()),
            swarm_enabled: true,
            status: status.to_string(),
            detail: None,
            friendly_name: Some(friendly_name.to_string()),
            report_back_to_session_id: None,
            latest_completion_report: report.map(str::to_string),
            role: "agent".to_string(),
            joined_at: Instant::now(),
            last_status_change: Instant::now(),
            is_headless: true,
            output_tail: None,
            todo_progress: None,
            todo_items: Vec::new(),
            runtime: crate::protocol::SwarmMemberRuntime::default(),
            task_label: None,
        }
    }

    #[tokio::test]
    async fn await_members_rejects_foreign_swarm_explicit_ids_without_leaking_report() {
        let _env_lock = crate::storage::lock_test_env();
        let home = tempfile::tempdir().expect("tempdir");
        let prev_home = std::env::var_os("RAYU_HOME");
        crate::env::set_var("RAYU_HOME", home.path());

        let swarm_members = Arc::new(RwLock::new(HashMap::from([
            (
                "coord-a".to_string(),
                make_member("coord-a", "swarm-a", "eagle", "running", None),
            ),
            (
                "worker-b".to_string(),
                make_member(
                    "worker-b",
                    "swarm-b",
                    "secret-bear",
                    "completed",
                    Some("CONFIDENTIAL SWARM B REPORT"),
                ),
            ),
        ])));
        let swarms_by_id = Arc::new(RwLock::new(HashMap::from([
            (
                "swarm-a".to_string(),
                HashSet::from(["coord-a".to_string()]),
            ),
            (
                "swarm-b".to_string(),
                HashSet::from(["worker-b".to_string()]),
            ),
        ])));
        let (swarm_event_tx, _) = broadcast::channel(8);
        let (client_event_tx, mut client_event_rx) = mpsc::unbounded_channel();
        let runtime = AwaitMembersRuntime::default();

        handle_comm_await_members(
            99,
            "coord-a".to_string(),
            vec!["completed".to_string()],
            vec!["worker-b".to_string()],
            Some("all".to_string()),
            Some(5),
            false,
            false,
            false,
            CommAwaitMembersContext {
                client_event_tx: &client_event_tx,
                swarm_members: &swarm_members,
                swarms_by_id: &swarms_by_id,
                swarm_event_tx: &swarm_event_tx,
                await_members_runtime: &runtime,
            },
        )
        .await;

        match client_event_rx.recv().await {
            Some(ServerEvent::Error { id, message, .. }) => {
                assert_eq!(id, 99);
                assert!(message.contains("outside your swarm"), "{message}");
                assert!(!message.contains("CONFIDENTIAL SWARM B REPORT"));
                assert!(!message.contains("secret-bear"));
            }
            other => panic!("expected cross-swarm Error, got {other:?}"),
        }

        // Direct status lookup also refuses to read foreign-swarm member state.
        let statuses = awaited_member_statuses(
            "coord-a",
            "swarm-a",
            &["worker-b".to_string()],
            &["completed".to_string()],
            &swarm_members,
            &swarms_by_id,
        )
        .await;
        assert_eq!(statuses.len(), 1);
        assert_eq!(statuses[0].status, "unknown");
        assert_eq!(statuses[0].friendly_name, None);
        assert_eq!(statuses[0].completion_report, None);

        // Cached responses referencing a foreign member are detected and skipped.
        let tainted = vec![AwaitedMemberStatus {
            session_id: "worker-b".to_string(),
            friendly_name: Some("secret-bear".to_string()),
            status: "completed".to_string(),
            done: true,
            completion_report: Some("CONFIDENTIAL SWARM B REPORT".to_string()),
        }];
        assert!(final_response_contains_foreign_member("swarm-a", &tainted, &swarm_members).await);

        if let Some(prev) = prev_home {
            crate::env::set_var("RAYU_HOME", prev);
        } else {
            crate::env::remove_var("RAYU_HOME");
        }
    }
}
