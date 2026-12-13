//! Session-scoped permission modes.
//!
//! A mode a client picks belongs to the session, not to the socket that
//! picked it. Every client attached to a session, the session's swarm
//! workers, and the session after a daemon reload all see the same mode. A
//! session absent from this registry falls back to its connection's default
//! (Ask for interactive clients, Full Manage for legacy ones).
//!
//! Workers record their coordinating session so approvals they need can be
//! routed to a client attached to that session.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, LazyLock, Mutex, Weak};

use serde::{Deserialize, Serialize};

use super::permission_gate::PermissionConnection;
use crate::protocol::PermissionMode;

/// Bound on how far approval routing walks up a worker -> coordinator chain.
const MAX_PARENT_DEPTH: usize = 8;
/// Most recently changed sessions kept on disk; older entries fall back to
/// their connection default.
const MAX_PERSISTED: usize = 2000;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct Entry {
    mode: PermissionMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    parent: Option<String>,
    /// Unix seconds of the last change, for pruning.
    #[serde(default)]
    updated: u64,
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

fn prune(entries: &mut HashMap<String, Entry>) {
    if entries.len() <= MAX_PERSISTED {
        return;
    }
    let mut ages: Vec<u64> = entries.values().map(|entry| entry.updated).collect();
    ages.sort_unstable_by(|a, b| b.cmp(a));
    let cutoff = ages[MAX_PERSISTED - 1];
    entries.retain(|_, entry| entry.updated >= cutoff);
}

#[derive(Default)]
struct State {
    loaded: bool,
    entries: HashMap<String, Entry>,
    /// Sessions whose mode changed since their running turn last rebuilt its
    /// tool list. Lets a change from any attached client reach the turn.
    invalidated: HashSet<String>,
    /// Interactive connections that can answer prompts for a session. Ordered
    /// so index 0 is the primary/turn-owning prompter and additional attached
    /// UIs sit behind it without hijacking an active turn's approvals (`SEC-3`).
    prompters: HashMap<String, Vec<Weak<PermissionConnection>>>,
    /// Effective mode observed in a live turn for sessions without an
    /// explicit entry (for example the connection default), so a worker
    /// spawned from that turn inherits what its coordinator actually runs.
    observed: HashMap<String, PermissionMode>,
    /// Last restrictive mode the model was told about, per session.
    announced: HashMap<String, PermissionMode>,
}

static STATE: LazyLock<Mutex<State>> = LazyLock::new(|| Mutex::new(State::default()));

fn with_state<T>(f: impl FnOnce(&mut State) -> T) -> T {
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    if !state.loaded {
        state.loaded = true;
        state.entries = load();
    }
    f(&mut state)
}

#[cfg(not(test))]
fn store_path() -> std::path::PathBuf {
    crate::storage::durable_state_dir().join("permission_modes.json")
}

#[cfg(not(test))]
fn load() -> HashMap<String, Entry> {
    let path = store_path();
    if !path.exists() {
        return HashMap::new();
    }
    match crate::storage::read_json(&path) {
        Ok(entries) => entries,
        Err(error) => {
            crate::logging::warn(&format!(
                "permission modes: ignoring unreadable {}: {error}",
                path.display()
            ));
            HashMap::new()
        }
    }
}

#[cfg(test)]
fn load() -> HashMap<String, Entry> {
    HashMap::new()
}

#[cfg(not(test))]
fn persist(entries: &HashMap<String, Entry>) {
    let path = store_path();
    if let Some(dir) = path.parent()
        && let Err(error) = crate::storage::ensure_dir(dir)
    {
        crate::logging::warn(&format!(
            "permission modes: cannot create store dir: {error}"
        ));
        return;
    }
    if let Err(error) = crate::storage::write_json(&path, entries) {
        crate::logging::warn(&format!("permission modes: failed to persist: {error}"));
    }
}

#[cfg(test)]
fn persist(_entries: &HashMap<String, Entry>) {}

/// Explicit mode recorded for `session_id`, if any.
pub(crate) fn mode(session_id: &str) -> Option<PermissionMode> {
    with_state(|state| state.entries.get(session_id).map(|entry| entry.mode))
}

/// Explicit or observed effective mode recorded for `session_id`, if any.
pub(crate) fn effective_mode(session_id: &str) -> Option<PermissionMode> {
    with_state(|state| {
        state
            .entries
            .get(session_id)
            .map(|entry| entry.mode)
            .or_else(|| state.observed.get(session_id).copied())
    })
}

fn mode_permissiveness_rank(mode: PermissionMode) -> u8 {
    match mode {
        PermissionMode::Plan => 0,
        PermissionMode::Default => 1,
        PermissionMode::AcceptEdits => 2,
        PermissionMode::FullManage | PermissionMode::Orchestrator => 3,
    }
}

fn has_ancestor(entries: &HashMap<String, Entry>, session_id: &str, ancestor: &str) -> bool {
    let mut current = session_id;
    for _ in 0..MAX_PARENT_DEPTH {
        let Some(parent) = entries
            .get(current)
            .and_then(|entry| entry.parent.as_deref())
        else {
            return false;
        };
        if parent == ancestor {
            return true;
        }
        current = parent;
    }
    false
}

/// Parse a stored or user-supplied mode: wire ids (`accept_edits`), camelCase
/// client ids (`acceptEdits`) and UI labels (`Auto-edit`, `Full Manage`).
/// Desktop has stored labels in automation `permission_mode` fields.
pub(crate) fn parse_lenient(value: &str) -> Option<PermissionMode> {
    let key: String = value
        .trim()
        .chars()
        .filter(|c| !matches!(c, '_' | '-' | ' '))
        .flat_map(char::to_lowercase)
        .collect();
    match key.as_str() {
        "default" | "ask" | "askbeforechanges" => Some(PermissionMode::Default),
        "acceptedits" | "autoedit" | "code" => Some(PermissionMode::AcceptEdits),
        "plan" | "planfirst" | "architect" | "readonly" => Some(PermissionMode::Plan),
        "fullmanage" | "fullaccess" | "bypasspermissions" | "auto" | "yolo" => {
            Some(PermissionMode::FullManage)
        }
        "orchestrator" | "orchestrate" | "orchestratormode" => Some(PermissionMode::Orchestrator),
        _ => None,
    }
}

/// Record `mode` for a child session the daemon spawned for `parent`, linked
/// so approvals route to a client attached to the parent.
pub(crate) fn seed_child(parent: &str, child: &str, mode: PermissionMode) {
    if parent == child || child.is_empty() {
        return;
    }
    with_state(|state| {
        state.entries.insert(
            child.to_string(),
            Entry {
                mode,
                parent: (!parent.is_empty()).then(|| parent.to_string()),
                updated: now_secs(),
            },
        );
        state.invalidated.insert(child.to_string());
        prune(&mut state.entries);
        persist(&state.entries);
    });
}

/// Record `mode` as the session's mode, keeping any worker parent link.
///
/// When a coordinating session reduces its effective worker ceiling (for
/// example switching from `Orchestrator`/`FullManage` down to `AcceptEdits`,
/// `Default`, or `Plan`), live descendant workers that are more permissive than
/// the new ceiling are tightened to match and marked invalidated so running
/// turns re-evaluate tool permissions immediately. Never widens a descendant
/// that is already in a stricter mode.
pub(crate) fn set_mode(session_id: &str, mode: PermissionMode) {
    if session_id.is_empty() {
        return;
    }
    with_state(|state| {
        let now = now_secs();
        let entry = state
            .entries
            .entry(session_id.to_string())
            .or_insert(Entry {
                mode,
                parent: None,
                updated: 0,
            });
        entry.mode = mode;
        entry.updated = now;
        state.invalidated.insert(session_id.to_string());

        let target_cap = worker_mode(mode);
        let cap_rank = mode_permissiveness_rank(target_cap);
        let descendants_to_tighten: Vec<String> = state
            .entries
            .iter()
            .filter(|(child_id, child_entry)| {
                child_id.as_str() != session_id
                    && mode_permissiveness_rank(child_entry.mode) > cap_rank
                    && has_ancestor(&state.entries, child_id, session_id)
            })
            .map(|(child_id, _)| child_id.clone())
            .collect();
        for child_id in descendants_to_tighten {
            if let Some(child_entry) = state.entries.get_mut(&child_id) {
                child_entry.mode = target_cap;
                child_entry.updated = now;
                state.invalidated.insert(child_id);
            }
        }

        prune(&mut state.entries);
        persist(&state.entries);
    });
}

/// Consume the "mode changed" flag for a running turn of `session_id`.
pub(crate) fn take_invalidated(session_id: &str) -> bool {
    with_state(|state| state.invalidated.remove(session_id))
}

/// Remember the mode a live turn of `session_id` is enforcing.
pub(crate) fn observe_effective_mode(session_id: &str, mode: PermissionMode) {
    with_state(|state| {
        state.observed.insert(session_id.to_string(), mode);
    });
}

/// Whether the model must be told the session now runs under `mode`.
/// Plan and Orchestrator hide tools, so the model needs to know why and
/// what to do instead. Returns `true` once per change into or out of a
/// restrictive mode.
pub(crate) fn needs_mode_notice(session_id: &str, mode: PermissionMode) -> bool {
    let restrictive =
        |mode: PermissionMode| matches!(mode, PermissionMode::Plan | PermissionMode::Orchestrator);
    with_state(|state| {
        let previous = state.announced.get(session_id).copied();
        let changed = match previous {
            Some(previous) => previous != mode && (restrictive(previous) || restrictive(mode)),
            None => restrictive(mode),
        };
        state.announced.insert(session_id.to_string(), mode);
        changed
    })
}

/// Mode a worker runs under when spawned by a coordinator in `parent`.
/// Orchestrator restricts only the coordinator itself: its workers are the
/// ones meant to make the changes, so they get Full Manage.
fn worker_mode(parent: PermissionMode) -> PermissionMode {
    match parent {
        PermissionMode::Orchestrator => PermissionMode::FullManage,
        other => other,
    }
}

fn resolve_parent_worker_mode(parent: &str) -> Option<PermissionMode> {
    let (direct, prompter) = with_state(|state| {
        let direct = state
            .entries
            .get(parent)
            .map(|entry| entry.mode)
            .or_else(|| state.observed.get(parent).copied());
        let prompter = if direct.is_none() {
            state.prompters.get(parent).and_then(|list| {
                list.iter()
                    .filter_map(Weak::upgrade)
                    .find(|connection| connection.can_prompt())
            })
        } else {
            None
        };
        (direct, prompter)
    });
    // Call `connection.mode_for` strictly outside `with_state` because
    // `mode_for` reads `permission_modes::mode` under the same mutex.
    let parent_mode = direct.or_else(|| prompter.map(|connection| connection.mode_for(parent)))?;
    Some(worker_mode(parent_mode))
}

/// Give a newly spawned worker its coordinator's mode and link it to the
/// coordinator for approval routing. Returns the inherited mode.
pub(crate) fn inherit_for_worker(parent: &str, child: &str) -> Option<PermissionMode> {
    if parent == child {
        return None;
    }
    let mode = resolve_parent_worker_mode(parent)?;
    with_state(|state| {
        state.entries.insert(
            child.to_string(),
            Entry {
                mode,
                parent: Some(parent.to_string()),
                updated: now_secs(),
            },
        );
        state.invalidated.insert(child.to_string());
        prune(&mut state.entries);
        persist(&state.entries);
        Some(mode)
    })
}

/// Same as [`inherit_for_worker`], without writing `permission_modes.json`,
/// for short-lived in-process inline swarm tasks cleaned up via [`forget`].
pub(crate) fn inherit_ephemeral_for_worker(parent: &str, child: &str) -> Option<PermissionMode> {
    if parent == child {
        return None;
    }
    let mode = resolve_parent_worker_mode(parent)?;
    with_state(|state| {
        state.entries.insert(
            child.to_string(),
            Entry {
                mode,
                parent: Some(parent.to_string()),
                updated: now_secs(),
            },
        );
        state.invalidated.insert(child.to_string());
        Some(mode)
    })
}

/// Remove in-memory permission-mode state for a closed or ephemeral session.
pub(crate) fn forget(session_id: &str) {
    if session_id.is_empty() {
        return;
    }
    with_state(|state| {
        state.entries.remove(session_id);
        state.invalidated.remove(session_id);
        state.observed.remove(session_id);
        state.announced.remove(session_id);
        state.prompters.remove(session_id);
    });
}

/// Whether `session_id` is a swarm worker linked to a coordinating session.
pub(crate) fn is_worker(session_id: &str) -> bool {
    with_state(|state| {
        state
            .entries
            .get(session_id)
            .is_some_and(|entry| entry.parent.is_some())
    })
}

/// Make `connection` an approver for prompts raised on `session_id`.
///
/// Security (`SEC-3`):
/// - Never overwrite the active turn's primary prompter while a turn is running.
/// - When multiple interactive UIs attach to a session without an explicit mode,
///   retain the most restrictive observed mode (lowest `mode_permissiveness_rank`)
///   so attaching a `FullManage` CLI never silently escalates a `Default` Ask session.
pub(crate) fn register_prompter(session_id: &str, connection: &Arc<PermissionConnection>) {
    if session_id.is_empty() || !connection.is_interactive() {
        return;
    }
    let own_mode = connection.own_mode();
    let active_turn = crate::turn_cancel_registry::has_active_turn(session_id);
    with_state(|state| {
        state.prompters.retain(|_, list| {
            list.retain(|weak| weak.strong_count() > 0);
            !list.is_empty()
        });
        let entry = state.prompters.entry(session_id.to_string()).or_default();
        let weak = Arc::downgrade(connection);
        let already_present = entry.iter().any(|existing| Weak::ptr_eq(existing, &weak));
        if !already_present {
            let has_live_primary = entry
                .first()
                .and_then(Weak::upgrade)
                .is_some_and(|c| c.can_prompt());
            if active_turn && has_live_primary {
                // Keep the turn-initiating client pinned at index 0.
                entry.push(weak);
            } else if !has_live_primary {
                entry.insert(0, weak);
            } else {
                // Preserve existing attached peer as primary; append new peer.
                entry.push(weak);
            }
        }

        // Anti-escalation (`SEC-3`): if the session already has an observed mode
        // from an attached peer and no explicit `SetPermissionMode` override,
        // keep the most restrictive mode across all attached peers.
        if !state.entries.contains_key(session_id) {
            match state.observed.get_mut(session_id) {
                Some(existing) => {
                    if mode_permissiveness_rank(own_mode) < mode_permissiveness_rank(*existing) {
                        *existing = own_mode;
                    }
                }
                None => {
                    state.observed.insert(session_id.to_string(), own_mode);
                }
            }
        }
    });
}

/// Whether at least one live interactive prompter is currently attached to `session_id`.
pub(crate) fn has_live_prompter(session_id: &str) -> bool {
    if session_id.is_empty() {
        return false;
    }
    with_state(|state| {
        state.prompters.get(session_id).is_some_and(|list| {
            list.iter()
                .filter_map(Weak::upgrade)
                .any(|connection| connection.can_prompt())
        })
    })
}

/// Compute the effective implicit permission mode when `session_id` has no
/// explicit `SetPermissionMode` entry: returns the most restrictive mode
/// (lowest `mode_permissiveness_rank`) across `own_mode` and every live
/// interactive prompter attached to `session_id` (`SEC-3`).
pub(crate) fn most_restrictive_attached_mode(
    session_id: &str,
    own_mode: PermissionMode,
) -> PermissionMode {
    if session_id.is_empty() {
        return own_mode;
    }
    let live_prompters: Vec<Arc<PermissionConnection>> = with_state(|state| {
        state
            .prompters
            .get(session_id)
            .map(|list| {
                list.iter()
                    .filter_map(Weak::upgrade)
                    .filter(|connection| connection.can_prompt())
                    .collect()
            })
            .unwrap_or_default()
    });
    let mut effective = own_mode;
    for peer in live_prompters {
        let peer_mode = peer.own_mode();
        if mode_permissiveness_rank(peer_mode) < mode_permissiveness_rank(effective) {
            effective = peer_mode;
        }
    }
    effective
}

/// Find a live interactive client that can approve a prompt raised by a turn
/// of `session_id` that has no interactive client of its own: first another
/// client attached to the same session, then a client attached to a
/// coordinator up the worker chain.
pub(crate) fn approver_for(session_id: &str) -> Option<(String, Arc<PermissionConnection>)> {
    with_state(|state| {
        let mut current = session_id.to_string();
        for _ in 0..=MAX_PARENT_DEPTH {
            if let Some(connection) = state.prompters.get(&current).and_then(|list| {
                list.iter()
                    .filter_map(Weak::upgrade)
                    .find(|connection| connection.can_prompt())
            }) {
                return Some((current, connection));
            }
            current = state.entries.get(&current)?.parent.clone()?;
        }
        None
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::sync::mpsc;

    fn unique(prefix: &str) -> String {
        crate::id::new_id(prefix)
    }

    #[test]
    fn set_mode_is_visible_and_flags_invalidation_once() {
        let session = unique("pm-set");
        assert_eq!(mode(&session), None);
        set_mode(&session, PermissionMode::Plan);
        assert_eq!(mode(&session), Some(PermissionMode::Plan));
        assert!(take_invalidated(&session));
        assert!(!take_invalidated(&session));
    }

    #[test]
    fn worker_inherits_explicit_then_observed_parent_mode() {
        let parent = unique("pm-parent");
        let child = unique("pm-child");
        assert_eq!(inherit_for_worker(&parent, &child), None);
        assert!(!is_worker(&child));

        observe_effective_mode(&parent, PermissionMode::FullManage);
        assert_eq!(
            inherit_for_worker(&parent, &child),
            Some(PermissionMode::FullManage)
        );

        set_mode(&parent, PermissionMode::Plan);
        let second = unique("pm-child2");
        assert_eq!(
            inherit_for_worker(&parent, &second),
            Some(PermissionMode::Plan)
        );
        assert!(is_worker(&second));
        assert_eq!(mode(&second), Some(PermissionMode::Plan));

        set_mode(&parent, PermissionMode::Orchestrator);
        let third = unique("pm-child3");
        assert_eq!(
            inherit_for_worker(&parent, &third),
            Some(PermissionMode::FullManage),
            "orchestrator workers are the ones that edit"
        );
    }

    #[test]
    fn approver_walks_up_nested_workers_to_interactive_client() {
        let root = unique("pm-root");
        let mid = unique("pm-mid");
        let leaf = unique("pm-leaf");
        set_mode(&root, PermissionMode::Default);
        inherit_for_worker(&root, &mid);
        inherit_for_worker(&mid, &leaf);
        assert!(approver_for(&leaf).is_none());

        let (tx, _rx) = mpsc::unbounded_channel();
        let connection = Arc::new(PermissionConnection::new(tx));
        register_prompter(&root, &connection);
        let (approver_session, _) = approver_for(&leaf).expect("root approves");
        assert_eq!(approver_session, root);
        let (same_session, _) = approver_for(&root).expect("peer on same session");
        assert_eq!(same_session, root);

        connection.close();
        assert!(
            approver_for(&leaf).is_none(),
            "closed clients cannot approve"
        );
    }

    #[test]
    fn worker_inherits_from_registered_interactive_prompter_before_first_turn() {
        let coord = unique("pm-prompter-coord");
        let worker = unique("pm-prompter-worker");
        let (tx, _rx) = mpsc::unbounded_channel();
        let connection = Arc::new(PermissionConnection::new(tx));
        register_prompter(&coord, &connection);

        assert_eq!(
            inherit_for_worker(&coord, &worker),
            Some(PermissionMode::Default)
        );
        assert_eq!(mode(&worker), Some(PermissionMode::Default));
        assert!(is_worker(&worker));

        let ephemeral = unique("pm-ephemeral");
        assert_eq!(
            inherit_ephemeral_for_worker(&coord, &ephemeral),
            Some(PermissionMode::Default)
        );
        forget(&ephemeral);
        assert_eq!(mode(&ephemeral), None);
        assert!(!is_worker(&ephemeral));
    }

    #[test]
    fn attaching_full_manage_cli_never_escalates_default_desktop_session_sec3() {
        let session = unique("pm-sec3-anti-escalation");
        let (desktop_tx, _desktop_rx) = mpsc::unbounded_channel();
        let desktop = Arc::new(PermissionConnection::new(desktop_tx));
        desktop.configure_interactive(true, Some(PermissionMode::Default));
        register_prompter(&session, &desktop);

        let (cli_tx, _cli_rx) = mpsc::unbounded_channel();
        let cli = Arc::new(PermissionConnection::new(cli_tx));
        cli.configure_interactive(true, Some(PermissionMode::FullManage));
        register_prompter(&session, &cli);

        // Both Desktop and CLI MUST observe Default (Ask) — never silently escalated to FullManage.
        assert_eq!(desktop.mode_for(&session), PermissionMode::Default);
        assert_eq!(cli.mode_for(&session), PermissionMode::Default);
        assert_eq!(effective_mode(&session), Some(PermissionMode::Default));

        // Desktop remains the primary prompter (CLI did not hijack index 0).
        let (_, primary) = approver_for(&session).expect("primary prompter");
        assert!(Arc::ptr_eq(&primary, &desktop));

        // Explicit SetPermissionMode updates both clients cleanly.
        set_mode(&session, PermissionMode::AcceptEdits);
        assert_eq!(desktop.mode_for(&session), PermissionMode::AcceptEdits);
        assert_eq!(cli.mode_for(&session), PermissionMode::AcceptEdits);

        // Closing both interactive prompters leaves no approver (fail closed).
        desktop.close();
        cli.close();
        assert!(approver_for(&session).is_none());
        forget(&session);
    }

    #[test]
    fn mode_notice_fires_once_per_restrictive_transition() {
        let session = unique("pm-notice");
        assert!(!needs_mode_notice(&session, PermissionMode::Default));
        assert!(needs_mode_notice(&session, PermissionMode::Plan));
        assert!(!needs_mode_notice(&session, PermissionMode::Plan));
        assert!(needs_mode_notice(&session, PermissionMode::Orchestrator));
        assert!(needs_mode_notice(&session, PermissionMode::FullManage));
        assert!(!needs_mode_notice(&session, PermissionMode::AcceptEdits));
    }

    #[test]
    fn parse_lenient_accepts_wire_ids_client_ids_and_labels() {
        for (raw, expected) in [
            ("default", PermissionMode::Default),
            ("Ask", PermissionMode::Default),
            ("accept_edits", PermissionMode::AcceptEdits),
            ("acceptEdits", PermissionMode::AcceptEdits),
            ("Auto-edit", PermissionMode::AcceptEdits),
            ("auto-edit", PermissionMode::AcceptEdits),
            ("Plan", PermissionMode::Plan),
            ("full_manage", PermissionMode::FullManage),
            ("Full Manage", PermissionMode::FullManage),
            ("fullManage", PermissionMode::FullManage),
            ("orchestrator", PermissionMode::Orchestrator),
        ] {
            assert_eq!(parse_lenient(raw), Some(expected), "{raw}");
        }
        assert_eq!(parse_lenient("nonsense"), None);
        assert_eq!(parse_lenient(""), None);
    }

    #[test]
    fn prune_keeps_most_recent_entries() {
        let mut entries: HashMap<String, Entry> = (0..(MAX_PERSISTED as u64 + 10))
            .map(|index| {
                (
                    format!("s{index}"),
                    Entry {
                        mode: PermissionMode::Plan,
                        parent: None,
                        updated: index,
                    },
                )
            })
            .collect();
        prune(&mut entries);
        assert_eq!(entries.len(), MAX_PERSISTED);
        assert!(!entries.contains_key("s0"));
        assert!(entries.contains_key(&format!("s{}", MAX_PERSISTED + 9)));
    }

    #[test]
    fn coordinator_downgrade_cascades_to_live_workers_and_grandchildren() {
        let coordinator = unique("pm-coord");
        let worker = unique("pm-worker");
        let grandchild = unique("pm-grandchild");
        let already_strict = unique("pm-strict");
        let unrelated = unique("pm-other");

        set_mode(&coordinator, PermissionMode::Orchestrator);
        assert_eq!(
            inherit_for_worker(&coordinator, &worker),
            Some(PermissionMode::FullManage)
        );
        assert_eq!(
            inherit_for_worker(&worker, &grandchild),
            Some(PermissionMode::FullManage)
        );
        seed_child(&coordinator, &already_strict, PermissionMode::Plan);
        set_mode(&unrelated, PermissionMode::FullManage);

        // Drain initial invalidation flags before testing the downgrade cascade.
        for id in [
            &coordinator,
            &worker,
            &grandchild,
            &already_strict,
            &unrelated,
        ] {
            let _ = take_invalidated(id);
        }

        // Downgrading coordinator to Default tightens FullManage descendants
        // without touching an already-stricter child or an unrelated session.
        set_mode(&coordinator, PermissionMode::Default);
        assert_eq!(mode(&worker), Some(PermissionMode::Default));
        assert_eq!(mode(&grandchild), Some(PermissionMode::Default));
        assert_eq!(mode(&already_strict), Some(PermissionMode::Plan));
        assert_eq!(mode(&unrelated), Some(PermissionMode::FullManage));
        assert!(take_invalidated(&worker));
        assert!(take_invalidated(&grandchild));
        assert!(!take_invalidated(&already_strict));
        assert!(!take_invalidated(&unrelated));

        // Further downgrade to Plan tightens everyone under the coordinator to Plan.
        set_mode(&coordinator, PermissionMode::Plan);
        assert_eq!(mode(&worker), Some(PermissionMode::Plan));
        assert_eq!(mode(&grandchild), Some(PermissionMode::Plan));
        assert!(take_invalidated(&worker));
        assert!(take_invalidated(&grandchild));

        // Widening the coordinator back to FullManage/Orchestrator must NOT
        // silently widen children that are currently in Plan.
        set_mode(&coordinator, PermissionMode::Orchestrator);
        assert_eq!(mode(&worker), Some(PermissionMode::Plan));
        assert_eq!(mode(&grandchild), Some(PermissionMode::Plan));
        assert_eq!(mode(&already_strict), Some(PermissionMode::Plan));
        assert!(!take_invalidated(&worker));
        assert!(!take_invalidated(&grandchild));
    }
}
