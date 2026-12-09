//! Session process-ownership markers under the historical `~/.rayu/active_pids` name.
//!
//! “Active” means a process owns the session, not that a window is open, a client
//! is connected, or a model is generating. In server mode, the owning PID is the
//! daemon's PID and can be shared by many sessions, including disconnected ones.
//! Markers can outlive their owner, so consumers needing live sessions must check
//! PID liveness (as [`session_presence`] does).
//!
//! This is pure filesystem state keyed by session ID, used to discover session
//! ownership (and to map a PID back to one of its sessions). It
//! lives in the storage crate because it only needs [`rayu_dir`] and is a
//! low-level concern shared by session management, dictation, and crash
//! recovery, none of which should pull the full `session` module into scope.

use crate::rayu_dir;
use std::path::PathBuf;

/// Directory holding one ownership marker per session ID (`~/.rayu/active_pids`).
/// Each file contains the owning process PID, not a client/window PID in server mode.
pub fn active_pids_dir() -> Option<PathBuf> {
    rayu_dir().ok().map(|d| d.join("active_pids"))
}

/// Directory holding per-session "currently streaming" markers. A marker file
/// exists only while a session is actively generating a model response. The
/// file content is the owning process PID so stale markers (from crashed
/// processes) can be detected and ignored.
pub fn streaming_pids_dir() -> Option<std::path::PathBuf> {
    rayu_dir().ok().map(|d| d.join("streaming_pids"))
}

/// Directory holding markers for internal sessions (debug/test sessions and
/// spawned children such as swarm workers). These sessions keep their normal
/// active-pid lifecycle markers, but presence UIs like the menu bar indicator
/// only want to show top-level sessions the user opened directly, so internal
/// ones are flagged here and filtered out of user-facing counts (issue #508).
pub fn internal_pids_dir() -> Option<std::path::PathBuf> {
    rayu_dir().ok().map(|d| d.join("internal_pids"))
}

/// Flag (or unflag) `session_id` as an internal session for presence UIs.
pub fn set_session_internal(session_id: &str, internal: bool) {
    let Some(dir) = internal_pids_dir() else {
        return;
    };
    if internal {
        let _ = std::fs::create_dir_all(&dir);
        let _ = std::fs::write(dir.join(session_id), "");
    } else {
        let _ = std::fs::remove_file(dir.join(session_id));
    }
}

/// Whether `session_id` is flagged as an internal session.
pub fn session_is_internal(session_id: &str) -> bool {
    internal_pids_dir().is_some_and(|dir| dir.join(session_id).exists())
}

/// Record that `session_id` is owned by process `pid`.
pub fn register_active_pid(session_id: &str, pid: u32) {
    if let Some(dir) = active_pids_dir() {
        let _ = std::fs::create_dir_all(&dir);
        let _ = std::fs::write(dir.join(session_id), pid.to_string());
    }
    register_active_product(session_id, pid);
}

/// Remove the active-PID record for `session_id`, if present.
pub fn unregister_active_pid(session_id: &str) {
    if let Some(dir) = active_pids_dir() {
        let _ = std::fs::remove_file(dir.join(session_id));
    }
    if let Some(dir) = active_products_dir() {
        let _ = std::fs::remove_file(dir.join(session_id));
    }
    // A closed session is never streaming, and its internal flag is moot.
    unmark_streaming(session_id);
    set_session_internal(session_id, false);
}

/// Directory holding, per live session, which product's process owns it
/// (`~/.rayu/active_products/<session_id>` containing `<product> <pid>`).
///
/// CLI, VS Code and Desktop each run their own daemon over the same shared
/// `~/.rayu/sessions`. A transcript is one linear log, so only one daemon may
/// run turns for a session at a time; this marker lets a second product see
/// the session is live elsewhere instead of loading a second, diverging copy.
/// It is a sidecar so the long-standing `active_pids` format stays exactly as
/// older readers expect.
pub fn active_products_dir() -> Option<PathBuf> {
    rayu_dir().ok().map(|d| d.join("active_products"))
}

fn register_active_product(session_id: &str, pid: u32) {
    if !is_plain_file_name(session_id) {
        return;
    }
    let Some(dir) = active_products_dir() else {
        return;
    };
    let product = rayucode_core::product::Product::current();
    let _ = std::fs::create_dir_all(&dir);
    let _ = std::fs::write(dir.join(session_id), format!("{} {pid}", product.as_str()));
}

/// A session id usable as one file name inside `active_products/`.
fn is_plain_file_name(session_id: &str) -> bool {
    !session_id.is_empty()
        && session_id != "."
        && session_id != ".."
        && !session_id.contains(['/', '\\', '\0'])
}

/// The product whose live process owns `session_id`, when that is a product
/// other than the running one. `None` when the session is not live, is owned
/// by this product, or its owner has exited (stale markers are ignored).
pub fn session_owned_by_other_product(session_id: &str) -> Option<rayucode_core::product::Product> {
    let product = session_owner_product(session_id)?;
    if product == rayucode_core::product::Product::current() {
        return None;
    }
    Some(product)
}

/// The product whose live process owns `session_id` (including the current
/// product), or `None` when the session is not live or its owner exited.
pub fn session_owner_product(session_id: &str) -> Option<rayucode_core::product::Product> {
    if !is_plain_file_name(session_id) {
        return None;
    }
    let path = active_products_dir()?.join(session_id);
    let raw = std::fs::read_to_string(path).ok()?;
    let mut parts = raw.split_whitespace();
    let product = rayucode_core::product::Product::parse(parts.next()?)?;
    let pid = parts.next()?.parse::<u32>().ok()?;
    if !process_is_running(pid) {
        return None;
    }
    Some(product)
}

/// Live `(session_id, product)` entries across all running product daemons.
pub fn live_product_sessions() -> Vec<(String, rayucode_core::product::Product)> {
    let Some(dir) = active_products_dir() else {
        return Vec::new();
    };
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if let Some(product) = session_owner_product(&name) {
            out.push((name, product));
        }
    }
    out
}

/// Directory storing per-product daemon socket metadata
/// (`~/.rayu/product_sockets/<product>.json`). Kept separate from plain-text
/// `active_products/<session_id>` so older binaries keep full compatibility
/// while newer daemons can route cross-product Telegram turns and commands to
/// whichever product daemon owns a live session.
pub fn product_sockets_dir() -> Option<PathBuf> {
    rayu_dir().ok().map(|d| d.join("product_sockets"))
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct ProductSocketRecord {
    product: String,
    pid: u32,
    socket_path: PathBuf,
}

/// Record the running product daemon's internal socket path in
/// `~/.rayu/product_sockets/<product>.json` (0o700 dir, 0o600 file).
pub fn register_product_socket(socket_path: &std::path::Path) {
    let Some(dir) = product_sockets_dir() else {
        return;
    };
    let product = rayucode_core::product::Product::current();
    let path = dir.join(format!("{}.json", product.as_str()));
    let record = ProductSocketRecord {
        product: product.as_str().to_string(),
        pid: std::process::id(),
        socket_path: socket_path.to_path_buf(),
    };
    let _ = crate::write_json_secret(&path, &record);
}

/// Remove the running product's socket registry file if it is still owned by
/// `expected_pid`, avoiding races with a replacement daemon.
pub fn unregister_product_socket(expected_pid: u32) {
    let Some(dir) = product_sockets_dir() else {
        return;
    };
    let product = rayucode_core::product::Product::current();
    let path = dir.join(format!("{}.json", product.as_str()));
    let Ok(raw) = std::fs::read_to_string(&path) else {
        return;
    };
    let Ok(record) = serde_json::from_str::<ProductSocketRecord>(&raw) else {
        return;
    };
    if record.pid == expected_pid {
        let _ = std::fs::remove_file(&path);
    }
}

/// Verify that `socket_path` is a real local socket owned by the current user
/// (and not a symlink or another user's socket).
fn is_trusted_socket_path(socket_path: &std::path::Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{FileTypeExt, MetadataExt};
        let Ok(meta) = std::fs::symlink_metadata(socket_path) else {
            return false;
        };
        if meta.file_type().is_symlink() {
            return false;
        }
        if meta.uid() != unsafe { libc::geteuid() } {
            return false;
        }
        meta.file_type().is_socket()
    }
    #[cfg(not(unix))]
    {
        socket_path.exists()
    }
}

/// Candidate default socket locations for `product` when a live session exists
/// for that product but its `product_sockets/<product>.json` record is absent
/// or stale.
fn fallback_socket_candidates(product: rayucode_core::product::Product) -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    if let Ok(rayu_home) = rayu_dir()
        && product == rayucode_core::product::Product::Desktop
    {
        candidates.push(
            rayu_home
                .join("desktop-instance")
                .join("run")
                .join("rayu.sock"),
        );
    }
    let base = crate::base_runtime_dir();
    let default_dir = match product.runtime_subdir() {
        Some(subdir) => base.join(subdir),
        None => base,
    };
    candidates.push(default_dir.join("rayu.sock"));
    candidates
}

#[cfg(unix)]
fn socket_accepts_connection(socket_path: &std::path::Path) -> bool {
    std::os::unix::net::UnixStream::connect(socket_path).is_ok()
}

#[cfg(not(unix))]
fn socket_accepts_connection(socket_path: &std::path::Path) -> bool {
    socket_path.exists()
}

/// Resolve the live daemon socket path for `product`, if its registered PID is
/// still alive and its socket path is reachable (or if a live session for that
/// product exists and its canonical default socket accepts connections).
pub fn product_socket_for(product: rayucode_core::product::Product) -> Option<PathBuf> {
    if let Some(dir) = product_sockets_dir()
        && let Ok(raw) = std::fs::read_to_string(dir.join(format!("{}.json", product.as_str())))
        && let Ok(record) = serde_json::from_str::<ProductSocketRecord>(&raw)
        && rayucode_core::product::Product::parse(&record.product) == Some(product)
        && process_is_running(record.pid)
        && is_trusted_socket_path(&record.socket_path)
        && socket_accepts_connection(&record.socket_path)
    {
        return Some(record.socket_path);
    }

    // Fallback: only probe canonical product sockets when this RAYU_HOME has a
    // live session recorded for `product` (prevents probing unrelated host
    // sockets in sandboxed tests or when the product isn't running here).
    let has_live_session = live_product_sessions()
        .into_iter()
        .any(|(_, owner)| owner == product);
    if !has_live_session {
        return None;
    }

    fallback_socket_candidates(product)
        .into_iter()
        .find(|candidate| is_trusted_socket_path(candidate) && socket_accepts_connection(candidate))
}

/// Remove every active-PID marker owned by `pid`, returning
/// `(removed, failed)`.
///
/// Used at server startup after an exec-based reload. `exec` preserves the
/// daemon PID, so markers written by the previous process image still look live
/// to [`session_presence`]'s liveness check, yet the fresh image owns no
/// sessions until clients reconnect and re-register via `mark_active`. Reaping
/// them here keeps presence counts honest. Crash-restart is unaffected: a
/// genuinely new process has a different PID, so its markers are left for crash
/// recovery.
///
/// `failed` is non-zero when a marker could not be unlinked.
pub fn prune_active_pids_owned_by(pid: u32) -> (usize, usize) {
    let Some(dir) = active_pids_dir() else {
        return (0, 0);
    };
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return (0, 0);
    };

    let owned: Vec<String> = entries
        .filter_map(|entry| entry.ok())
        .filter(|entry| {
            std::fs::read_to_string(entry.path())
                .ok()
                .and_then(|raw| raw.trim().parse::<u32>().ok())
                == Some(pid)
        })
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();

    let mut removed = 0;
    let mut failed = 0;
    for session_id in &owned {
        unregister_active_pid(session_id);
        // `unregister_active_pid` discards filesystem errors, so confirm the
        // marker is actually gone. A failed unlink leaves it live; count it as
        // failed rather than reporting a prune that did not happen.
        if dir.join(session_id).exists() {
            failed += 1;
        } else {
            removed += 1;
        }
    }
    (removed, failed)
}

/// Mark a session as actively streaming a model response.
pub fn mark_streaming(session_id: &str) {
    if let Some(dir) = streaming_pids_dir() {
        let _ = std::fs::create_dir_all(&dir);
        let _ = std::fs::write(dir.join(session_id), std::process::id().to_string());
    }
}

/// Clear the streaming marker for a session (turn finished or interrupted).
pub fn unmark_streaming(session_id: &str) {
    if let Some(dir) = streaming_pids_dir() {
        let _ = std::fs::remove_file(dir.join(session_id));
    }
}

/// Session IDs whose streaming marker names a live process, i.e. every session
/// some rayu process (normally the shared daemon) is running a turn for right
/// now. Cheaper than [`session_presence`]: it reads only the handful of
/// streaming markers, never the whole active-PID registry, so clients such as
/// the desktop sidebar can poll it every second for sessions they have not
/// attached to.
pub fn streaming_session_ids() -> Vec<String> {
    let Some(dir) = streaming_pids_dir() else {
        return Vec::new();
    };
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .filter_map(|entry| entry.ok())
        .filter(|entry| {
            std::fs::read_to_string(entry.path())
                .ok()
                .and_then(|raw| raw.trim().parse::<u32>().ok())
                .is_some_and(process_is_running)
        })
        .map(|entry| entry.file_name().to_string_lossy().to_string())
        .collect()
}

/// RAII guard that marks a session as streaming for its lifetime and clears the
/// marker on drop. This guarantees the marker is cleared on every exit path
/// (normal return, `?` propagation, interrupt, or panic) so the menu bar count
/// never gets stuck showing a phantom streaming session.
pub struct StreamingGuard {
    session_id: String,
}

impl StreamingGuard {
    pub fn new(session_id: impl Into<String>) -> Self {
        let session_id = session_id.into();
        mark_streaming(&session_id);
        Self { session_id }
    }
}

impl Drop for StreamingGuard {
    fn drop(&mut self) {
        unmark_streaming(&self.session_id);
    }
}

/// Find one session ID registered to the given process ID, without a liveness check.
/// A daemon may own multiple sessions, so the returned session is not necessarily
/// connected to a client or focused in a window.
pub fn find_active_session_id_by_pid(pid: u32) -> Option<String> {
    let dir = active_pids_dir()?;
    for entry in std::fs::read_dir(dir).ok()? {
        let entry = entry.ok()?;
        let session_id = entry.file_name().to_string_lossy().to_string();
        let stored = std::fs::read_to_string(entry.path()).ok()?;
        if stored.trim().parse::<u32>().ok()? == pid {
            return Some(session_id);
        }
    }
    None
}

/// List session IDs with ownership markers in `~/.rayu/active_pids`.
/// Does not check PID liveness or whether a client/window is connected.
pub fn active_session_ids() -> Vec<String> {
    let Some(dir) = active_pids_dir() else {
        return Vec::new();
    };
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };

    entries
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.file_name().to_string_lossy().to_string())
        .collect()
}

#[cfg(unix)]
fn process_is_running(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    let result = unsafe { libc::kill(pid as libc::pid_t, 0) };
    result == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

#[cfg(not(unix))]
fn process_is_running(pid: u32) -> bool {
    // Best-effort fallback for platforms where this low-level storage crate does
    // not have a process API. The active PID file is still useful, and stale
    // entries are cleaned up by higher-level session lifecycle code.
    pid != 0
}

/// Live snapshot of how many rayu sessions are running, and how many of those
/// are actively streaming a model response right now. Used by the menu bar
/// indicator (`rayu menubar`) and any other presence UI.
/// These are process-owned session counts, not open-window or connected-client counts.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SessionCounts {
    /// Number of live sessions (registered PID is still running).
    pub total: usize,
    /// Number of live sessions currently streaming a model response.
    pub streaming: usize,
}

/// Live presence info for one running session, derived from the active-pid
/// registry and the streaming markers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionPresence {
    /// Session ID, e.g. `session_fox_1234567890_deadbeef`.
    pub session_id: String,
    /// PID of the process that owns the session.
    pub pid: u32,
    /// Whether the session is actively streaming a model response right now.
    pub streaming: bool,
    /// When the current streaming turn started (streaming marker mtime), if
    /// the session is streaming. Lets presence UIs show "working for 2m".
    pub streaming_since: Option<std::time::SystemTime>,
    /// Whether this is an internal session (debug/test or a spawned child
    /// such as a swarm worker) that user-facing presence UIs should hide.
    pub internal: bool,
}

/// Snapshot per-session presence by scanning the active-pid registry and
/// streaming markers, skipping any entries whose owning process is no longer
/// alive. This is a cheap O(n) scan over a handful of tiny files; used by the
/// menu bar indicator and other presence UI.
/// A live owner does not imply a connected client or an open window.
pub fn session_presence() -> Vec<SessionPresence> {
    let Some(active_dir) = active_pids_dir() else {
        return Vec::new();
    };
    let Ok(entries) = std::fs::read_dir(&active_dir) else {
        return Vec::new();
    };

    let streaming_dir = streaming_pids_dir();
    let internal_dir = internal_pids_dir();
    let mut sessions = Vec::new();

    for entry in entries.filter_map(|entry| entry.ok()) {
        let path = entry.path();
        let session_id = entry.file_name().to_string_lossy().to_string();
        let Some(pid) = std::fs::read_to_string(&path)
            .ok()
            .and_then(|raw| raw.trim().parse::<u32>().ok())
        else {
            continue;
        };
        if !process_is_running(pid) {
            continue;
        }

        let marker_path = streaming_dir.as_ref().map(|dir| dir.join(&session_id));
        let streaming = marker_path.as_ref().is_some_and(|marker| {
            std::fs::read_to_string(marker)
                .ok()
                .and_then(|raw| raw.trim().parse::<u32>().ok())
                .is_some_and(process_is_running)
        });
        let streaming_since = if streaming {
            marker_path
                .as_ref()
                .and_then(|marker| std::fs::metadata(marker).ok())
                .and_then(|meta| meta.modified().ok())
        } else {
            None
        };

        sessions.push(SessionPresence {
            internal: internal_dir
                .as_ref()
                .is_some_and(|dir| dir.join(&session_id).exists()),
            session_id,
            pid,
            streaming,
            streaming_since,
        });
    }

    sessions
}

/// Compute the current session counts from [`session_presence`].
pub fn session_counts() -> SessionCounts {
    let sessions = session_presence();
    SessionCounts {
        total: sessions.len(),
        streaming: sessions.iter().filter(|s| s.streaming).count(),
    }
}

/// [`session_presence`] filtered to sessions the user opened directly,
/// excluding internal debug/test sessions and spawned children such as swarm
/// workers (issue #508). Used by the menu bar indicator.
pub fn user_session_presence() -> Vec<SessionPresence> {
    session_presence()
        .into_iter()
        .filter(|s| !s.internal)
        .collect()
}

/// Session counts over [`user_session_presence`] only.
pub fn user_session_counts() -> SessionCounts {
    let sessions = user_session_presence();
    SessionCounts {
        total: sessions.len(),
        streaming: sessions.iter().filter(|s| s.streaming).count(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Serialize tests that mutate `RAYU_HOME`.
    fn lock_env() -> std::sync::MutexGuard<'static, ()> {
        crate::test_rayu_home_lock()
    }

    #[test]
    fn session_counts_counts_live_and_streaming_only() {
        let _guard = lock_env();
        let temp = tempfile::tempdir().expect("tempdir");
        rayucode_core::env::set_var("RAYU_HOME", temp.path());

        let live = std::process::id();
        // Pick a PID that is almost certainly dead.
        let dead = 999_999u32;

        // live + streaming
        register_active_pid("session_alpha", live);
        mark_streaming("session_alpha");
        // live + not streaming
        register_active_pid("session_beta", live);
        // dead session (should be ignored entirely)
        register_active_pid("session_gamma", dead);
        // live session whose streaming marker points at a dead pid (ignored for streaming)
        register_active_pid("session_delta", live);
        if let Some(dir) = streaming_pids_dir() {
            let _ = std::fs::write(dir.join("session_delta"), dead.to_string());
        }

        let mut streaming_ids = streaming_session_ids();
        streaming_ids.sort();
        assert_eq!(streaming_ids, vec!["session_alpha".to_string()]);

        let counts = session_counts();
        assert_eq!(counts.total, 3, "three live sessions expected");
        assert_eq!(
            counts.streaming, 1,
            "only one live streaming session expected"
        );

        // Per-session presence reports the same view, keyed by session.
        let sessions = session_presence();
        assert_eq!(sessions.len(), 3);
        let by_id = |id: &str| {
            sessions
                .iter()
                .find(|s| s.session_id == id)
                .unwrap_or_else(|| panic!("{id} should be present"))
        };
        assert!(by_id("session_alpha").streaming);
        assert!(!by_id("session_beta").streaming);
        assert!(!by_id("session_delta").streaming);
        assert_eq!(by_id("session_alpha").pid, live);
        assert!(!sessions.iter().any(|s| s.session_id == "session_gamma"));

        // Clearing the streaming marker drops the streaming count.
        unmark_streaming("session_alpha");
        assert_eq!(session_counts().streaming, 0);

        // Unregistering also clears any leftover streaming marker.
        register_active_pid("session_epsilon", live);
        mark_streaming("session_epsilon");
        assert_eq!(session_counts().streaming, 1);
        unregister_active_pid("session_epsilon");
        assert_eq!(session_counts().streaming, 0);

        rayucode_core::env::remove_var("RAYU_HOME");
    }

    #[test]
    fn streaming_guard_marks_and_clears_on_drop() {
        let _guard = lock_env();
        let temp = tempfile::tempdir().expect("tempdir");
        rayucode_core::env::set_var("RAYU_HOME", temp.path());

        register_active_pid("session_guard", std::process::id());
        assert_eq!(session_counts().streaming, 0);
        {
            let _streaming = StreamingGuard::new("session_guard");
            assert_eq!(session_counts().streaming, 1);
        }
        assert_eq!(session_counts().streaming, 0);

        rayucode_core::env::remove_var("RAYU_HOME");
    }

    /// Issue #508: internal (debug/child) sessions stay in the raw registry
    /// but are excluded from user-facing presence and counts.
    #[test]
    fn user_session_counts_exclude_internal_sessions() {
        let _guard = lock_env();
        let temp = tempfile::tempdir().expect("tempdir");
        rayucode_core::env::set_var("RAYU_HOME", temp.path());

        let live = std::process::id();
        register_active_pid("session_user", live);
        register_active_pid("session_worker", live);
        set_session_internal("session_worker", true);
        mark_streaming("session_worker");

        assert!(session_is_internal("session_worker"));
        assert!(!session_is_internal("session_user"));

        // Raw view keeps everything (lifecycle/crash detection needs it).
        assert_eq!(session_counts().total, 2);
        assert_eq!(session_counts().streaming, 1);

        // User-facing view hides the internal worker.
        let user_counts = user_session_counts();
        assert_eq!(user_counts.total, 1);
        assert_eq!(user_counts.streaming, 0);
        let user_sessions = user_session_presence();
        assert_eq!(user_sessions.len(), 1);
        assert_eq!(user_sessions[0].session_id, "session_user");

        // Unflagging restores visibility; unregistering clears the flag file.
        set_session_internal("session_worker", false);
        assert_eq!(user_session_counts().total, 2);
        set_session_internal("session_worker", true);
        unregister_active_pid("session_worker");
        assert!(!session_is_internal("session_worker"));

        rayucode_core::env::remove_var("RAYU_HOME");
    }

    /// Regression for stale markers left by an exec-based reload: markers that
    /// claim our own PID are reaped, others are left for crash recovery, and
    /// companion streaming/internal markers go with the pruned session.
    #[test]
    fn prune_active_pids_owned_by_removes_only_that_pid_and_companions() {
        let _guard = lock_env();
        let temp = tempfile::tempdir().expect("tempdir");
        rayucode_core::env::set_var("RAYU_HOME", temp.path());

        let me = std::process::id();
        let other = 999_999u32;
        register_active_pid("session_mine", me);
        register_active_pid("session_theirs", other);
        mark_streaming("session_mine");
        set_session_internal("session_mine", true);

        assert_eq!(
            prune_active_pids_owned_by(me),
            (1, 0),
            "only our own marker"
        );
        let ids = active_session_ids();
        assert!(!ids.contains(&"session_mine".to_string()));
        assert!(ids.contains(&"session_theirs".to_string()));

        // Pruning a session clears its companion markers too.
        assert!(!session_is_internal("session_mine"));
        if let Some(dir) = streaming_pids_dir() {
            assert!(!dir.join("session_mine").exists());
        }

        // Idempotent: nothing left to prune on a second pass.
        assert_eq!(prune_active_pids_owned_by(me), (0, 0));

        rayucode_core::env::remove_var("RAYU_HOME");
    }

    /// A marker that cannot be unlinked must not be reported as pruned, since
    /// `unregister_active_pid` swallows filesystem errors.
    #[cfg(unix)]
    #[test]
    fn prune_counts_only_successful_deletions() {
        use std::os::unix::fs::PermissionsExt;

        let _guard = lock_env();
        // Root ignores the directory write bit, so unlink would succeed anyway.
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let temp = tempfile::tempdir().expect("tempdir");
        rayucode_core::env::set_var("RAYU_HOME", temp.path());

        let me = std::process::id();
        register_active_pid("session_mine", me);

        let dir = active_pids_dir().expect("active_pids dir");
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o555))
            .expect("make markers undeletable");

        // A failed unlink is reported as failed, not as a prune.
        assert_eq!(prune_active_pids_owned_by(me), (0, 1));
        assert!(active_session_ids().contains(&"session_mine".to_string()));

        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755))
            .expect("restore write access");
        assert_eq!(prune_active_pids_owned_by(me), (1, 0));

        rayucode_core::env::remove_var("RAYU_HOME");
    }

    #[test]
    fn live_session_of_another_product_is_reported_and_stale_ones_are_not() {
        use rayucode_core::product::{Product, RAYU_PRODUCT_ENV};
        let _guard = lock_env();
        let temp = tempfile::tempdir().expect("tempdir");
        rayucode_core::env::set_var("RAYU_HOME", temp.path());

        // The CLI daemon (this process) owns the session.
        rayucode_core::env::remove_var(RAYU_PRODUCT_ENV);
        register_active_pid("session_shared", std::process::id());
        assert_eq!(session_owned_by_other_product("session_shared"), None);

        // Desktop sees it as live in the CLI.
        rayucode_core::env::set_var(RAYU_PRODUCT_ENV, "desktop");
        assert_eq!(
            session_owned_by_other_product("session_shared"),
            Some(Product::Cli)
        );

        // A dead owner never blocks.
        let dir = active_products_dir().unwrap();
        std::fs::write(dir.join("session_stale"), "cli 999999").unwrap();
        assert_eq!(session_owned_by_other_product("session_stale"), None);

        // Closing the session clears the marker.
        unregister_active_pid("session_shared");
        assert_eq!(session_owned_by_other_product("session_shared"), None);

        rayucode_core::env::remove_var(RAYU_PRODUCT_ENV);
        rayucode_core::env::remove_var("RAYU_HOME");
    }

    #[test]
    fn product_socket_registry_tracks_live_owners_and_guards_pid() {
        use rayucode_core::product::{Product, RAYU_PRODUCT_ENV};
        let _guard = lock_env();
        let temp = tempfile::tempdir().expect("tempdir");
        rayucode_core::env::set_var("RAYU_HOME", temp.path());

        let desktop_sock = temp.path().join("desktop with spaces").join("rayu.sock");
        std::fs::create_dir_all(desktop_sock.parent().unwrap()).unwrap();
        #[cfg(unix)]
        let _listener = std::os::unix::net::UnixListener::bind(&desktop_sock).unwrap();
        #[cfg(not(unix))]
        std::fs::write(&desktop_sock, "").unwrap();

        rayucode_core::env::set_var(RAYU_PRODUCT_ENV, "desktop");
        register_product_socket(&desktop_sock);
        assert_eq!(
            product_socket_for(Product::Desktop),
            Some(desktop_sock.clone())
        );

        // Wrong PID must not clobber the active daemon's socket record.
        unregister_product_socket(std::process::id().wrapping_add(1));
        assert_eq!(
            product_socket_for(Product::Desktop),
            Some(desktop_sock.clone())
        );

        // Matching PID removes it cleanly.
        unregister_product_socket(std::process::id());
        assert_eq!(product_socket_for(Product::Desktop), None);

        // Regular files (non-sockets) are rejected on Unix.
        #[cfg(unix)]
        {
            let fake_file = temp.path().join("fake.sock");
            std::fs::write(&fake_file, "").unwrap();
            register_product_socket(&fake_file);
            assert_eq!(product_socket_for(Product::Desktop), None);
            unregister_product_socket(std::process::id());
        }

        // Canonical Desktop fallback under RAYU_HOME/desktop-instance/run/rayu.sock
        // resolves when a live Desktop session exists even without product_sockets/*.json,
        // or when the primary record points to an unresponsive/stale socket.
        #[cfg(unix)]
        {
            let fallback_sock = temp
                .path()
                .join("desktop-instance")
                .join("run")
                .join("rayu.sock");
            std::fs::create_dir_all(fallback_sock.parent().unwrap()).unwrap();
            let _fallback_listener =
                std::os::unix::net::UnixListener::bind(&fallback_sock).unwrap();
            register_active_pid("session_desktop_fallback", std::process::id());
            assert_eq!(
                product_socket_for(Product::Desktop),
                Some(fallback_sock.clone())
            );

            // A dead primary socket (listener dropped) falls through to the live fallback.
            let dead_primary = temp.path().join("dead-primary.sock");
            {
                let _dead_listener = std::os::unix::net::UnixListener::bind(&dead_primary).unwrap();
            }
            register_product_socket(&dead_primary);
            assert_eq!(product_socket_for(Product::Desktop), Some(fallback_sock));
            unregister_product_socket(std::process::id());
            unregister_active_pid("session_desktop_fallback");
        }

        rayucode_core::env::remove_var(RAYU_PRODUCT_ENV);
        rayucode_core::env::remove_var("RAYU_HOME");
    }
}
