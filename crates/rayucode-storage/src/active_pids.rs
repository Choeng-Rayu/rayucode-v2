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
        #[cfg(windows)]
        {
            let _ = write_marker_atomic(&dir, session_id, &pid.to_string());
        }
        #[cfg(not(windows))]
        {
            let _ = std::fs::create_dir_all(&dir);
            let _ = std::fs::write(dir.join(session_id), pid.to_string());
        }
    }
    register_active_product(session_id, pid);
}

/// Remove the active-PID record for `session_id`, if present.
pub fn unregister_active_pid(session_id: &str) {
    #[cfg(windows)]
    {
        if marker_is_owned_by_another_live_process(session_id) {
            return;
        }
    }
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

fn write_marker_atomic(
    dir: &std::path::Path,
    session_id: &str,
    content: &str,
) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let dir_meta = std::fs::symlink_metadata(dir)?;
    if dir_meta.file_type().is_symlink() || !dir_meta.is_dir() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "refusing to write active-pids marker in a symlinked or non-directory path",
        ));
    }
    let _ = rayucode_core::fs::set_directory_permissions_owner_only(dir);
    let target = dir.join(session_id);
    if let Ok(existing) = std::fs::symlink_metadata(&target)
        && existing.file_type().is_symlink()
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "refusing to overwrite symlinked active-pids entry",
        ));
    }
    let nonce: u64 = rand::random();
    let tmp = dir.join(format!(
        ".{session_id}.tmp.{}.{nonce:016x}",
        std::process::id()
    ));
    let result = (|| -> std::io::Result<()> {
        use std::io::Write;
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = opts.open(&tmp)?;
        file.write_all(content.as_bytes())?;
        drop(file);
        #[cfg(not(unix))]
        {
            let _ = rayucode_core::fs::set_permissions_owner_only(&tmp);
        }
        if let Ok(existing) = std::fs::symlink_metadata(&target)
            && existing.file_type().is_symlink()
        {
            let _ = std::fs::remove_file(&tmp);
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "refusing to overwrite symlinked active-pids entry",
            ));
        }
        crate::rename_replace_with_retry(&tmp, &target)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

fn write_active_product_atomic(dir: &std::path::Path, session_id: &str, content: &str) {
    let _ = write_marker_atomic(dir, session_id, content);
}

fn register_active_product(session_id: &str, pid: u32) {
    register_session_active_products(
        session_id,
        pid,
        &[rayucode_core::product::Product::current()],
    );
}

/// Record the owning daemon PID and all currently attached interactive products
/// for `session_id` in `~/.rayu/active_products/<session_id>`.
///
/// Format is strictly backward compatible with older readers:
/// `<primary_product> <pid>[ <extra_product>...]`
/// Old readers parse tokens 0 and 1 (`<primary_product>` and `<pid>`); newer
/// readers also parse any trailing attached product ids.
pub fn register_session_active_products(
    session_id: &str,
    pid: u32,
    products: &[rayucode_core::product::Product],
) {
    if !is_plain_file_name(session_id) {
        return;
    }
    let Some(dir) = active_products_dir() else {
        return;
    };
    let mut deduped: Vec<rayucode_core::product::Product> = Vec::with_capacity(products.len());
    for &product in products {
        if !deduped.contains(&product) {
            deduped.push(product);
        }
    }
    if deduped.is_empty() {
        deduped.push(rayucode_core::product::Product::current());
    }
    let mut parts = Vec::with_capacity(deduped.len() + 1);
    parts.push(deduped[0].as_str().to_string());
    parts.push(pid.to_string());
    for extra in &deduped[1..] {
        parts.push(extra.as_str().to_string());
    }
    write_active_product_atomic(&dir, session_id, &parts.join(" "));
}

/// A session id usable as one file name inside `active_products/` (SEC-8).
fn is_plain_file_name(session_id: &str) -> bool {
    !session_id.is_empty()
        && session_id.len() <= 128
        && session_id != "."
        && session_id != ".."
        && !session_id.contains(['/', '\\', '\0'])
        && !session_id
            .chars()
            .any(|ch| ch.is_control() || ch.is_whitespace())
}

fn read_active_product_record(
    session_id: &str,
) -> Option<(
    rayucode_core::product::Product,
    u32,
    Vec<rayucode_core::product::Product>,
)> {
    if !is_plain_file_name(session_id) {
        return None;
    }
    let dir = active_products_dir()?;
    if std::fs::symlink_metadata(&dir)
        .ok()
        .is_some_and(|meta| meta.file_type().is_symlink())
    {
        return None;
    }
    let path = dir.join(session_id);
    if std::fs::symlink_metadata(&path)
        .ok()
        .is_some_and(|meta| meta.file_type().is_symlink())
    {
        return None;
    }
    let (raw, modified) = read_marker_text(&path)?;
    let mut parts = raw.split_whitespace();
    let primary = rayucode_core::product::Product::parse(parts.next()?)?;
    let pid = parts.next()?.parse::<u32>().ok()?;
    if !process_record_is_live(pid, modified) {
        return None;
    }
    let mut products = vec![primary];
    for extra in parts {
        if let Some(parsed) = rayucode_core::product::Product::parse(extra)
            && !products.contains(&parsed)
        {
            products.push(parsed);
        }
    }
    products.sort_by_key(|p| p.as_str());
    Some((primary, pid, products))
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

/// The foreign live daemon (`pid != std::process::id()`) that owns `session_id`,
/// if any. Returns `None` when the session is not live, is owned by THIS daemon
/// process (allowing multi-UI mirroring inside the shared daemon), or its owner
/// exited.
pub fn session_owned_by_other_daemon(
    session_id: &str,
) -> Option<(rayucode_core::product::Product, u32)> {
    let (primary, pid, _) = read_active_product_record(session_id)?;
    if pid == std::process::id() {
        return None;
    }
    Some((primary, pid))
}

/// The product whose live process owns `session_id` (including the current
/// product), or `None` when the session is not live or its owner exited.
pub fn session_owner_product(session_id: &str) -> Option<rayucode_core::product::Product> {
    read_active_product_record(session_id).map(|(primary, _, _)| primary)
}

/// All live products attached to `session_id` (canonical sorted order), or
/// empty when the session is not live or its owner exited.
pub fn session_active_products(session_id: &str) -> Vec<rayucode_core::product::Product> {
    read_active_product_record(session_id)
        .map(|(_, _, products)| products)
        .unwrap_or_default()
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
    #[cfg(windows)]
    {
        use std::path::{Component, Prefix};

        // Windows named pipes have no filesystem object, so trust is in the
        // logical endpoint that derives the pipe name: a local absolute path,
        // not a device namespace path (`\\.\pipe\...`), and not an existing
        // symlink or regular file squatting on that path.
        if !socket_path.is_absolute() {
            return false;
        }
        let mut components = socket_path.components();
        match components.next() {
            Some(Component::Prefix(prefix)) if matches!(prefix.kind(), Prefix::Disk(_)) => {}
            _ => return false,
        }
        if !components
            .all(|component| matches!(component, Component::Normal(_) | Component::RootDir))
        {
            return false;
        }
        match std::fs::symlink_metadata(socket_path) {
            Ok(meta) if meta.file_type().is_symlink() || meta.is_file() => return false,
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return false,
        }
        true
    }
    #[cfg(not(any(unix, windows)))]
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

#[cfg(windows)]
fn socket_accepts_connection(socket_path: &std::path::Path) -> bool {
    // Probe the real named pipe derived from `socket_path` through the same
    // transport the daemon listens on; a stale filesystem file or unrelated
    // path must not look reachable.
    rayucode_transport::is_socket_path(socket_path)
}

#[cfg(not(any(unix, windows)))]
fn socket_accepts_connection(socket_path: &std::path::Path) -> bool {
    socket_path.exists()
}

/// Resolve the live daemon socket path for `product`, if its registered PID is
/// still alive and its socket path is reachable (or if a live session for that
/// product exists and its canonical default socket accepts connections).
pub fn product_socket_for(product: rayucode_core::product::Product) -> Option<PathBuf> {
    if let Some(dir) = product_sockets_dir()
        && let record_path = dir.join(format!("{}.json", product.as_str()))
        && let Some((raw, modified)) = read_marker_text(&record_path)
        && let Ok(record) = serde_json::from_str::<ProductSocketRecord>(&raw)
        && rayucode_core::product::Product::parse(&record.product) == Some(product)
        && process_record_is_live(record.pid, modified)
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
/// Remove `active_products/` markers whose owner process is gone. They were
/// only ever removed through `unregister_active_pid`, so every session that
/// had a client attached left one behind (200+ a day on a busy machine), and
/// every `live_product_sessions()` call walked and parsed all of them.
/// Returns how many were removed.
pub fn prune_dead_active_products() -> usize {
    let Some(dir) = active_products_dir() else {
        return 0;
    };
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return 0;
    };
    let mut removed = 0;
    for entry in entries.filter_map(|entry| entry.ok()) {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if !is_plain_file_name(name) || !path.is_file() {
            continue;
        }
        if product_marker_owner_is_live(&path).is_none() && std::fs::remove_file(&path).is_ok() {
            removed += 1;
        }
    }
    removed
}

/// Remove `session_id`'s products marker when it was written by `pid` (the
/// last client of that session in this daemon detached). A marker owned by
/// another live daemon is left alone.
pub fn clear_session_active_products_owned_by(session_id: &str, pid: u32) {
    if !is_plain_file_name(session_id) {
        return;
    }
    let Some(dir) = active_products_dir() else {
        return;
    };
    let path = dir.join(session_id);
    let owner = read_marker_text(&path).and_then(|(raw, _)| {
        let mut parts = raw.split_whitespace();
        parts.next()?;
        parts.next()?.parse::<u32>().ok()
    });
    if owner == Some(pid) {
        let _ = std::fs::remove_file(path);
    }
}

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
        .filter(|entry| pid_marker_owner_is_live(&entry.path()).is_some())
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

#[cfg(windows)]
fn marker_is_owned_by_another_live_process(session_id: &str) -> bool {
    active_pids_dir()
        .map(|dir| dir.join(session_id))
        .as_deref()
        .and_then(pid_marker_owner_is_live)
        .is_some_and(|pid| pid != std::process::id())
        || active_products_dir()
            .map(|dir| dir.join(session_id))
            .as_deref()
            .and_then(product_marker_owner_is_live)
            .is_some_and(|pid| pid != std::process::id())
}

fn read_marker_text(path: &std::path::Path) -> Option<(String, Option<std::time::SystemTime>)> {
    use std::io::Read;

    let mut file = std::fs::File::open(path).ok()?;
    let modified = file.metadata().ok().and_then(|meta| meta.modified().ok());
    let mut raw = String::new();
    file.read_to_string(&mut raw).ok()?;
    Some((raw, modified))
}

fn read_pid_marker(path: &std::path::Path) -> Option<(u32, Option<std::time::SystemTime>)> {
    let (raw, modified) = read_marker_text(path)?;
    let pid = raw.trim().parse::<u32>().ok()?;
    Some((pid, modified))
}

fn pid_marker_owner_is_live(path: &std::path::Path) -> Option<u32> {
    let (pid, modified) = read_pid_marker(path)?;
    process_record_is_live(pid, modified).then_some(pid)
}

fn product_marker_owner_is_live(path: &std::path::Path) -> Option<u32> {
    let (raw, modified) = read_marker_text(path)?;
    let mut parts = raw.split_whitespace();
    parts.next()?;
    let pid = parts.next()?.parse::<u32>().ok()?;
    process_record_is_live(pid, modified).then_some(pid)
}

/// Whether a marker written for `pid` is still owned by a live process.
///
/// On Windows, when the marker's modified time is clearly older than the
/// current process instance's creation time, the PID was reused after the
/// original owner exited and the record is stale. A two-second safety margin
/// accommodates coarse filesystem timestamps on FAT volumes. When the process
/// cannot be inspected (access denied), the marker is kept conservatively.
#[cfg(windows)]
fn process_record_is_live(pid: u32, marker_modified: Option<std::time::SystemTime>) -> bool {
    use rayucode_core::process::{ProcessLiveness, process_info};

    const COARSE_TIMESTAMP_MARGIN: std::time::Duration = std::time::Duration::from_secs(2);

    let info = process_info(pid);
    if !info.liveness.is_conservatively_running() {
        return false;
    }
    if info.liveness == ProcessLiveness::Running
        && let (Some(started), Some(modified)) = (info.start_time, marker_modified)
        && modified
            .checked_add(COARSE_TIMESTAMP_MARGIN)
            .is_some_and(|modified| modified < started)
    {
        return false;
    }
    true
}

#[cfg(unix)]
fn process_record_is_live(pid: u32, _marker_modified: Option<std::time::SystemTime>) -> bool {
    if pid == 0 {
        return false;
    }
    let result = unsafe { libc::kill(pid as libc::pid_t, 0) };
    result == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

#[cfg(not(any(unix, windows)))]
fn process_record_is_live(pid: u32, _marker_modified: Option<std::time::SystemTime>) -> bool {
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
        let Some((pid, modified)) = read_pid_marker(&path) else {
            continue;
        };
        if !process_record_is_live(pid, modified) {
            continue;
        }

        let marker_path = streaming_dir.as_ref().map(|dir| dir.join(&session_id));
        let streaming = marker_path
            .as_ref()
            .is_some_and(|marker| pid_marker_owner_is_live(marker).is_some());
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

    /// A real local listener for the current platform: a Unix domain socket on
    /// Unix, or an owner-only named pipe on Windows.
    struct TestListener {
        #[cfg(unix)]
        listener: Option<std::os::unix::net::UnixListener>,
        #[cfg(windows)]
        runtime: Option<tokio::runtime::Runtime>,
        #[cfg(windows)]
        listener: Option<rayucode_transport::Listener>,
    }

    impl TestListener {
        fn bind(path: &std::path::Path) -> Self {
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).expect("create socket dir");
            }
            #[cfg(unix)]
            {
                Self {
                    listener: Some(
                        std::os::unix::net::UnixListener::bind(path).expect("bind unix socket"),
                    ),
                }
            }
            #[cfg(windows)]
            {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("tokio runtime");
                let listener = runtime
                    .block_on(async { rayucode_transport::Listener::bind(path) })
                    .expect("bind named pipe");
                Self {
                    runtime: Some(runtime),
                    listener: Some(listener),
                }
            }
        }

        fn close(&mut self) {
            #[cfg(unix)]
            {
                self.listener.take();
            }
            #[cfg(windows)]
            {
                self.listener.take();
                self.runtime.take();
            }
        }
    }

    #[cfg(windows)]
    fn spawn_sleeping_child() -> std::process::Child {
        use std::process::{Command, Stdio};
        Command::new("cmd.exe")
            .args(["/C", "ping -n 30 127.0.0.1 >NUL"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn sleeping child")
    }

    #[cfg(unix)]
    fn spawn_sleeping_child() -> std::process::Child {
        use std::process::{Command, Stdio};
        Command::new("sleep")
            .arg("30")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn sleeping child")
    }

    fn spawn_exited_child() -> u32 {
        let mut child = spawn_sleeping_child();
        let pid = child.id();
        let _ = child.kill();
        let _ = child.wait();
        pid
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
    fn multi_product_active_markers_preserve_legacy_prefix_and_reject_symlinks() {
        use rayucode_core::product::Product;
        let _guard = lock_env();
        let temp = tempfile::tempdir().expect("tempdir");
        rayucode_core::env::set_var("RAYU_HOME", temp.path());

        let me = std::process::id();
        register_session_active_products(
            "session_mirrored",
            me,
            &[Product::Desktop, Product::Vscode, Product::Desktop],
        );
        // Legacy readers still parse token 0 (`desktop`) and token 1 (`<pid>`).
        let raw = std::fs::read_to_string(active_products_dir().unwrap().join("session_mirrored"))
            .unwrap();
        let tokens: Vec<&str> = raw.split_whitespace().collect();
        assert_eq!(tokens[0], "desktop");
        assert_eq!(tokens[1], me.to_string());
        assert_eq!(
            session_active_products("session_mirrored"),
            vec![Product::Desktop, Product::Vscode]
        );
        // Same PID -> not owned by another daemon (allows multi-UI mirroring).
        assert_eq!(session_owned_by_other_daemon("session_mirrored"), None);

        // Foreign live PID (parent pid or init pid 1 on Unix) IS reported as another daemon.
        #[cfg(unix)]
        {
            let other_live_pid = unsafe { libc::getppid() as u32 };
            if other_live_pid > 0 && other_live_pid != me {
                register_session_active_products(
                    "session_foreign",
                    other_live_pid,
                    &[Product::Vscode],
                );
                assert_eq!(
                    session_owned_by_other_daemon("session_foreign"),
                    Some((Product::Vscode, other_live_pid))
                );
            }
        }

        // Traversal / invalid session IDs and symlinks are ignored (SEC-8).
        register_session_active_products("../escape", me, &[Product::Cli]);
        assert!(session_active_products("../escape").is_empty());
        #[cfg(unix)]
        {
            let victim = temp.path().join("victim");
            std::fs::write(&victim, "original").unwrap();
            let link = active_products_dir().unwrap().join("session_symlink");
            std::os::unix::fs::symlink(&victim, &link).unwrap();
            register_session_active_products("session_symlink", me, &[Product::Cli]);
            assert_eq!(std::fs::read_to_string(&victim).unwrap(), "original");
            assert!(session_active_products("session_symlink").is_empty());
        }

        rayucode_core::env::remove_var("RAYU_HOME");
    }

    #[test]
    fn product_socket_registry_tracks_live_owners_and_guards_pid() {
        use rayucode_core::product::{Product, RAYU_PRODUCT_ENV};
        let _guard = lock_env();
        let temp = tempfile::tempdir().expect("tempdir");
        rayucode_core::env::set_var("RAYU_HOME", temp.path());

        let desktop_sock = temp.path().join("desktop with spaces").join("rayu.sock");
        let mut listener = TestListener::bind(&desktop_sock);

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

        // A stale registry entry whose listener has gone away is not live.
        listener.close();
        register_product_socket(&desktop_sock);
        assert_eq!(product_socket_for(Product::Desktop), None);
        unregister_product_socket(std::process::id());

        // A regular file is not a local socket or named pipe on any platform.
        let fake_file = temp.path().join("fake.sock");
        std::fs::write(&fake_file, "").unwrap();
        register_product_socket(&fake_file);
        assert_eq!(product_socket_for(Product::Desktop), None);
        unregister_product_socket(std::process::id());

        // Canonical Desktop fallback under RAYU_HOME/desktop-instance/run/rayu.sock
        // resolves when a live Desktop session exists even without product_sockets/*.json,
        // or when the primary record points to an unresponsive/stale socket.
        let fallback_sock = temp
            .path()
            .join("desktop-instance")
            .join("run")
            .join("rayu.sock");
        let _fallback_listener = TestListener::bind(&fallback_sock);
        register_active_pid("session_desktop_fallback", std::process::id());
        assert_eq!(
            product_socket_for(Product::Desktop),
            Some(fallback_sock.clone())
        );

        // A dead primary socket (listener gone) falls through to the live fallback.
        let dead_primary = temp.path().join("dead-primary.sock");
        {
            let mut dead_listener = TestListener::bind(&dead_primary);
            dead_listener.close();
        }
        register_product_socket(&dead_primary);
        assert_eq!(product_socket_for(Product::Desktop), Some(fallback_sock));
        unregister_product_socket(std::process::id());
        unregister_active_pid("session_desktop_fallback");

        rayucode_core::env::remove_var(RAYU_PRODUCT_ENV);
        rayucode_core::env::remove_var("RAYU_HOME");
    }

    #[test]
    fn exited_child_owner_is_stale_and_live_child_records_are_not_deleted() {
        let _guard = lock_env();
        let temp = tempfile::tempdir().expect("tempdir");
        rayucode_core::env::set_var("RAYU_HOME", temp.path());

        // A dead child's record is ignored by presence counts.
        let dead_child = spawn_exited_child();
        register_active_pid("session_exited_child", dead_child);
        assert_eq!(session_counts().total, 0);
        assert!(session_presence().is_empty());
        unregister_active_pid("session_exited_child");

        // Another live process's marker must survive our unregister call.
        let mut live_child = spawn_sleeping_child();
        let child_pid = live_child.id();
        register_active_pid("session_live_child", child_pid);
        assert_eq!(session_counts().total, 1);
        unregister_active_pid("session_live_child");
        #[cfg(windows)]
        {
            assert!(
                active_session_ids().contains(&"session_live_child".to_string()),
                "unregister must not delete a marker owned by another live process"
            );
            assert_eq!(session_counts().total, 1);
        }
        #[cfg(not(windows))]
        assert_eq!(session_counts().total, 0);

        // Once that process exits, the marker is stale and can be removed.
        let _ = live_child.kill();
        let _ = live_child.wait();
        assert_eq!(session_counts().total, 0);
        unregister_active_pid("session_live_child");
        assert!(!active_session_ids().contains(&"session_live_child".to_string()));

        rayucode_core::env::remove_var("RAYU_HOME");
    }

    #[cfg(windows)]
    #[test]
    fn marker_older_than_process_creation_is_rejected_as_reused_pid() {
        use std::time::UNIX_EPOCH;

        let _guard = lock_env();
        let temp = tempfile::tempdir().expect("tempdir");
        rayucode_core::env::set_var("RAYU_HOME", temp.path());

        let me = std::process::id();
        register_active_pid("session_reused_pid", me);
        let marker = active_pids_dir()
            .expect("active_pids dir")
            .join("session_reused_pid");
        let file = std::fs::OpenOptions::new()
            .write(true)
            .open(&marker)
            .expect("open marker");
        file.set_modified(UNIX_EPOCH).expect("age marker");
        drop(file);

        assert_eq!(
            session_counts().total,
            0,
            "a marker written before this process instance started belongs to a reused PID"
        );
        unregister_active_pid("session_reused_pid");

        rayucode_core::env::remove_var("RAYU_HOME");
    }

    #[cfg(windows)]
    #[test]
    fn exited_child_with_still_active_exit_code_is_stale() {
        use std::process::{Command, Stdio};

        let _guard = lock_env();
        let temp = tempfile::tempdir().expect("tempdir");
        rayucode_core::env::set_var("RAYU_HOME", temp.path());

        let mut child = Command::new("cmd.exe")
            .args(["/C", "exit", "259"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn child");
        let pid = child.id();
        assert_eq!(
            child.wait().expect("wait for child").code(),
            Some(259),
            "retained Child keeps the exited process queryable"
        );

        register_active_pid("session_exit_259", pid);
        assert_eq!(session_counts().total, 0);

        unregister_active_pid("session_exit_259");
        assert!(!active_session_ids().contains(&"session_exit_259".to_string()));

        rayucode_core::env::remove_var("RAYU_HOME");
    }
}

#[cfg(test)]
mod product_marker_prune_tests {
    use super::*;

    /// Markers left by dead processes are pruned; the live owner's stays. A
    /// session's own marker is removed only by the daemon that wrote it.
    #[test]
    fn dead_product_markers_are_pruned_and_owner_clear_is_scoped() {
        let _guard = crate::test_rayu_home_lock();
        let temp = tempfile::tempdir().expect("tempdir");
        rayucode_core::env::set_var("RAYU_HOME", temp.path());
        let dir = active_products_dir().expect("dir");
        std::fs::create_dir_all(&dir).unwrap();

        let mut child = std::process::Command::new("true").spawn().expect("spawn");
        let dead = child.id();
        child.wait().unwrap();
        let me = std::process::id();
        std::fs::write(dir.join("session_dead"), format!("cli {dead}")).unwrap();
        std::fs::write(dir.join("session_live"), format!("cli {me}")).unwrap();

        assert_eq!(prune_dead_active_products(), 1);
        assert!(!dir.join("session_dead").exists());
        assert!(dir.join("session_live").exists());

        clear_session_active_products_owned_by("session_live", me + 1);
        assert!(
            dir.join("session_live").exists(),
            "another daemon's clear is ignored"
        );
        clear_session_active_products_owned_by("session_live", me);
        assert!(!dir.join("session_live").exists());

        rayucode_core::env::remove_var("RAYU_HOME");
    }
}
