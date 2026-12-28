use crate::protocol::{AwaitedMemberStatus, ServerEvent};
use crate::server::durable_state::{
    hashed_request_key, load_json_state, now_unix_ms, save_json_state, state_dir,
};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{RwLock, mpsc};

const AWAIT_MEMBERS_DIR: &str = "rayu-await-members";
const FINAL_STATE_TTL: Duration = Duration::from_secs(6 * 60 * 60);
const PENDING_STATE_TTL: Duration = Duration::from_secs(24 * 60 * 60);
static STATE_WRITE: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PersistedAwaitMembersResult {
    pub completed: bool,
    pub members: Vec<AwaitedMemberStatus>,
    pub summary: String,
    pub resolved_at_unix_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PersistedAwaitMembersState {
    pub key: String,
    pub session_id: String,
    pub swarm_id: String,
    pub target_status: Vec<String>,
    pub requested_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    pub created_at_unix_ms: u64,
    pub deadline_unix_ms: u64,
    /// When true, the wait runs as a detached background watcher that delivers
    /// its result via notify/wake instead of blocking the requesting turn.
    /// Background watchers are auto-resumed at server startup after a reload.
    #[serde(default)]
    pub background: bool,
    /// Surface a completion notification card to attached clients.
    #[serde(default = "default_true")]
    pub notify: bool,
    /// Wake an idle requesting agent on completion (or soft-interrupt if busy).
    #[serde(default = "default_true")]
    pub wake: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub final_response: Option<PersistedAwaitMembersResult>,
}

fn default_true() -> bool {
    true
}

impl PersistedAwaitMembersState {
    pub fn dependency_id(&self) -> String {
        crate::todo::await_dependency::dependency_id(&self.key, self.created_at_unix_ms)
    }

    pub fn is_pending(&self) -> bool {
        self.final_response.is_none()
    }

    pub fn remaining_timeout(&self) -> Duration {
        let now = now_unix_ms();
        Duration::from_millis(self.deadline_unix_ms.saturating_sub(now))
    }
}

#[derive(Clone)]
struct AwaitMembersWaiter {
    request_id: u64,
    client_event_tx: mpsc::UnboundedSender<ServerEvent>,
}

#[derive(Default)]
struct AwaitSyncState {
    active_keys: HashSet<String>,
    active_session_by_key: HashMap<String, String>,
    waiters: HashMap<String, Vec<AwaitMembersWaiter>>,
}

#[derive(Clone, Default)]
pub(crate) struct AwaitMembersRuntime {
    sync: Arc<RwLock<AwaitSyncState>>,
}

impl AwaitMembersRuntime {
    pub(super) async fn active_count_for_session(&self, session_id: &str) -> usize {
        let sync = self.sync.read().await;
        sync.active_session_by_key
            .values()
            .filter(|owner| owner.as_str() == session_id)
            .count()
    }

    pub(super) async fn is_active(&self, key: &str) -> bool {
        self.sync.read().await.active_keys.contains(key)
    }

    /// Atomically register a blocking waiter and claim watcher ownership so a
    /// completing watcher cannot drain waiters before ownership is observed or
    /// orphan the new waiter.
    pub(super) async fn register_waiter_and_claim_active(
        &self,
        key: &str,
        session_id: &str,
        request_id: u64,
        client_event_tx: &mpsc::UnboundedSender<ServerEvent>,
    ) -> bool {
        let mut sync = self.sync.write().await;
        sync.waiters
            .entry(key.to_string())
            .or_default()
            .push(AwaitMembersWaiter {
                request_id,
                client_event_tx: client_event_tx.clone(),
            });
        let inserted = sync.active_keys.insert(key.to_string());
        if inserted {
            sync.active_session_by_key
                .insert(key.to_string(), session_id.to_string());
        }
        inserted
    }

    pub(super) async fn add_waiter(
        &self,
        key: &str,
        request_id: u64,
        client_event_tx: &mpsc::UnboundedSender<ServerEvent>,
    ) {
        let mut sync = self.sync.write().await;
        sync.waiters
            .entry(key.to_string())
            .or_default()
            .push(AwaitMembersWaiter {
                request_id,
                client_event_tx: client_event_tx.clone(),
            });
    }

    pub(super) async fn mark_active_if_new(&self, key: &str) -> bool {
        let mut sync = self.sync.write().await;
        sync.active_keys.insert(key.to_string())
    }

    pub(super) async fn mark_active_for_session_if_new(&self, key: &str, session_id: &str) -> bool {
        let mut sync = self.sync.write().await;
        let inserted = sync.active_keys.insert(key.to_string());
        if inserted {
            sync.active_session_by_key
                .insert(key.to_string(), session_id.to_string());
        }
        inserted
    }

    pub(super) async fn clear_active(&self, key: &str) {
        let mut sync = self.sync.write().await;
        sync.active_keys.remove(key);
        sync.active_session_by_key.remove(key);
    }

    /// Atomically prune closed waiters and, if none remain, clear the active
    /// key under the same write lock so a concurrent waiter cannot be orphaned.
    pub(super) async fn clear_active_if_no_open_waiters(&self, key: &str) -> bool {
        let mut sync = self.sync.write().await;
        let remaining = match sync.waiters.get_mut(key) {
            Some(entries) => {
                entries.retain(|waiter| !waiter.client_event_tx.is_closed());
                let remaining = entries.len();
                if remaining == 0 {
                    sync.waiters.remove(key);
                }
                remaining
            }
            None => 0,
        };
        if remaining == 0 {
            sync.active_keys.remove(key);
            sync.active_session_by_key.remove(key);
            true
        } else {
            false
        }
    }

    pub(super) async fn take_waiters(
        &self,
        key: &str,
    ) -> Vec<(u64, mpsc::UnboundedSender<ServerEvent>)> {
        let mut sync = self.sync.write().await;
        sync.waiters
            .remove(key)
            .unwrap_or_default()
            .into_iter()
            .map(|waiter| (waiter.request_id, waiter.client_event_tx))
            .collect()
    }
}

fn is_stale(state: &PersistedAwaitMembersState) -> bool {
    let now = now_unix_ms();
    if let Some(final_response) = &state.final_response {
        now.saturating_sub(final_response.resolved_at_unix_ms) > FINAL_STATE_TTL.as_millis() as u64
    } else {
        now.saturating_sub(state.deadline_unix_ms) > PENDING_STATE_TTL.as_millis() as u64
    }
}

pub(super) fn request_key(
    session_id: &str,
    swarm_id: &str,
    requested_ids: &[String],
    target_status: &[String],
    mode: Option<&str>,
) -> String {
    let mut requested = requested_ids.to_vec();
    requested.sort();

    let mut target = target_status.to_vec();
    target.sort();

    hashed_request_key(
        session_id,
        "await_members",
        &[
            swarm_id.to_string(),
            requested.join("\u{1f}"),
            target.join("\u{1f}"),
            mode.unwrap_or("all").to_string(),
        ],
    )
}

pub(super) fn load_state(key: &str) -> Option<PersistedAwaitMembersState> {
    load_json_state(AWAIT_MEMBERS_DIR, key, is_stale)
}

pub(crate) fn save_state(state: &PersistedAwaitMembersState) {
    let _guard = STATE_WRITE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(current) = load_state(&state.key)
        && (current.created_at_unix_ms > state.created_at_unix_ms
            || (current.created_at_unix_ms == state.created_at_unix_ms
                && current.final_response.is_some()))
    {
        return;
    }
    save_state_unlocked(state);
}

fn save_state_unlocked(state: &PersistedAwaitMembersState) {
    save_json_state(AWAIT_MEMBERS_DIR, &state.key, state, "await_members state");
    invalidate_pending_scan();
}

/// Subscribe only to the exact generation validated by the todo tool. A
/// completion racing this write must never be replaced with pending state.
pub(crate) fn subscribe_dependency(id: &str, session_id: &str) -> anyhow::Result<()> {
    set_dependency_delivery(id, session_id, true, true)
}

pub fn set_dependency_delivery(
    id: &str,
    session_id: &str,
    notify: bool,
    wake: bool,
) -> anyhow::Result<()> {
    let _guard = STATE_WRITE.lock().unwrap_or_else(|e| e.into_inner());
    let Some(dependency) = crate::todo::await_dependency::load(&crate::storage::runtime_dir(), id)
    else {
        return Ok(()); // It completed and was replaced after validation.
    };
    anyhow::ensure!(
        dependency.session_id == session_id,
        "Await dependency belongs to another session"
    );
    if let Some(mut state) = load_state(&dependency.key)
        && state.dependency_id() == id
        && state.is_pending()
    {
        state.notify = notify;
        state.wake = wake;
        save_state_unlocked(&state);
    }
    Ok(())
}

/// Snapshot of the await-state directory, reused while the directory is
/// unchanged. Every resume History asks for one session's pending awaits, and
/// rescanning hundreds of state files per client during a reconnect storm cost
/// tens of ms each. Writes in this process invalidate it directly, since the
/// directory mtime alone can miss same-tick updates.
struct PendingScan {
    dir_mtime: Option<std::time::SystemTime>,
    built_at: std::time::Instant,
    states: Vec<PersistedAwaitMembersState>,
}

static PENDING_SCAN: std::sync::Mutex<Option<PendingScan>> = std::sync::Mutex::new(None);
const PENDING_SCAN_TTL: Duration = Duration::from_secs(5);

fn invalidate_pending_scan() {
    *PENDING_SCAN
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
}

#[expect(
    clippy::too_many_arguments,
    reason = "pending await state mirrors persisted fields and existing call sites"
)]
pub(super) fn ensure_pending_state(
    key: &str,
    session_id: &str,
    swarm_id: &str,
    requested_ids: &[String],
    target_status: &[String],
    mode: Option<&str>,
    deadline_unix_ms: u64,
    background: bool,
    notify: bool,
    wake: bool,
) -> PersistedAwaitMembersState {
    let _guard = STATE_WRITE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(existing) = load_state(key).filter(PersistedAwaitMembersState::is_pending) {
        return existing;
    }

    let state = PersistedAwaitMembersState {
        key: key.to_string(),
        session_id: session_id.to_string(),
        swarm_id: swarm_id.to_string(),
        target_status: target_status.to_vec(),
        requested_ids: requested_ids.to_vec(),
        mode: mode.map(str::to_string),
        created_at_unix_ms: load_state(key)
            .map(|old| now_unix_ms().max(old.created_at_unix_ms.saturating_add(1)))
            .unwrap_or_else(now_unix_ms),
        deadline_unix_ms,
        background,
        notify,
        wake,
        final_response: None,
    };
    save_state_unlocked(&state);
    state
}

pub(super) fn persist_final_response(
    state: &PersistedAwaitMembersState,
    completed: bool,
    members: Vec<AwaitedMemberStatus>,
    summary: String,
) -> (PersistedAwaitMembersState, bool) {
    let _guard = STATE_WRITE.lock().unwrap_or_else(|e| e.into_inner());
    let current = load_state(&state.key);
    let superseded = current
        .as_ref()
        .is_some_and(|current| current.created_at_unix_ms > state.created_at_unix_ms);
    let mut next = current
        .filter(|current| current.created_at_unix_ms == state.created_at_unix_ms)
        .unwrap_or_else(|| state.clone());
    if next.final_response.is_some() {
        return (next, false);
    }
    next.final_response = Some(PersistedAwaitMembersResult {
        completed,
        members,
        summary,
        resolved_at_unix_ms: now_unix_ms(),
    });
    if !superseded {
        save_state_unlocked(&next);
    }
    (next, !superseded)
}

pub fn pending_await_members_for_session(session_id: &str) -> Vec<PersistedAwaitMembersState> {
    let mut pending: Vec<PersistedAwaitMembersState> = all_pending_await_members()
        .into_iter()
        .filter(|state| state.session_id == session_id)
        .collect();
    pending.sort_by_key(|state| state.deadline_unix_ms);
    pending
}

/// Load every still-pending await state across all sessions, pruning stale
/// files as a side effect. Used both for per-session lookups and for resuming
/// backgrounded watchers after a server reload.
pub(super) fn all_pending_await_members() -> Vec<PersistedAwaitMembersState> {
    let now = now_unix_ms();
    all_pending_await_members_including_expired()
        .into_iter()
        .filter(|state| state.deadline_unix_ms > now)
        .collect()
}

/// Like [`all_pending_await_members`], but also returns pending states whose
/// deadline has already passed (still within the pending TTL). Startup resume
/// uses this so background awaits that expired while the server was down can
/// be finalized with a timeout instead of silently dropping the promised
/// notify/wake.
pub(super) fn all_pending_await_members_including_expired() -> Vec<PersistedAwaitMembersState> {
    let dir_mtime = std::fs::metadata(state_dir(AWAIT_MEMBERS_DIR))
        .and_then(|meta| meta.modified())
        .ok();
    {
        let guard = PENDING_SCAN
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(scan) = guard.as_ref()
            && scan.dir_mtime.is_some()
            && scan.dir_mtime == dir_mtime
            && scan.built_at.elapsed() < PENDING_SCAN_TTL
        {
            return scan.states.clone();
        }
    }
    let states = scan_pending_await_members_including_expired();
    *PENDING_SCAN
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(PendingScan {
        dir_mtime,
        built_at: std::time::Instant::now(),
        states: states.clone(),
    });
    states
}

fn scan_pending_await_members_including_expired() -> Vec<PersistedAwaitMembersState> {
    let dir = state_dir(AWAIT_MEMBERS_DIR);
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };

    let mut pending = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        // Backups and leftovers are no states. Each scan would warn about them again.
        if path.extension().is_none_or(|ending| ending != "json") || !path.is_file() {
            continue;
        }

        let Ok(state) = crate::storage::read_json::<PersistedAwaitMembersState>(&path) else {
            continue;
        };
        if is_stale(&state) {
            let _ = std::fs::remove_file(path);
            continue;
        }
        if state.is_pending() {
            pending.push(state);
        }
    }

    pending
}
