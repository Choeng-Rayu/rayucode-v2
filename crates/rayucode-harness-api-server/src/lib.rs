//! Harness API bridge: exposes the stable versioned harness API on its own
//! Unix socket and translates to the internal (legacy) rayu protocol.
//!
//! Architecture (see `docs/ECOSYSTEM.md` and `docs/MULTI_PRODUCT_ARCHITECTURE.md`):
//! - Listens on `base_runtime_dir()/rayu-api.sock` (`$XDG_RUNTIME_DIR/rayu-api.sock`,
//!   or `RAYU_API_SOCKET`).
//! - For each API client, dials the daemon socket (`RAYU_SOCKET` or
//!   `base_runtime_dir()/rayu.sock`) and speaks `subscribe`/`message`/... on its
//!   behalf.
//! - Translation is JSON-to-JSON so this crate does not depend on the heavy
//!   internal protocol types and cannot be broken by additive internal
//!   changes.
//!
//! This keeps the daemon untouched while the API surface stabilizes. Once
//! proven, the same translation can move in-process behind a `hello` sniff on
//! the main socket.
// Tests hold the std env/home serialization lock across awaits on purpose.
#![cfg_attr(test, allow(clippy::await_holding_lock))]

pub mod allocator;
pub mod background_progress;
pub mod capabilities;
pub mod timing;
pub mod translate;

#[cfg(all(test, unix))]
mod external_sessions_tests;
#[cfg(all(test, unix))]
mod session_presence_tests;
#[cfg(all(test, unix))]
mod stdio_tests;
#[cfg(all(test, unix))]
mod v1_16_contract_tests;

use anyhow::{Context, Result};
use rayucode_harness_api::{API_VERSION_MAJOR, ApiEvent, ErrorCode, ServerFrame};
use serde_json::Value;
use std::path::PathBuf;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, BufWriter};
// Unix sockets on Unix, named pipes on Windows, one API. Without this the
// bridge simply did not compile for Windows, so the SDK could not run there at
// all.
use rayucode_transport::{Listener, Stream};

// Socket paths live in `rayucode-harness-api` so clients and the bridge can never
// resolve different directories (they once did, and the desktop app could not
// connect as a result).
pub use rayucode_harness_api::{
    api_socket_path, legacy_socket_path, shared_api_socket_path, shared_legacy_socket_path,
};

/// Bound initial `hello` handshake wait so stalled sockets cannot exhaust shared
/// bridge file descriptors (`SEC-7`).
const DEFAULT_HELLO_HANDSHAKE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);
/// Minimum cooldown after an invalid or failed `upgrade_runtime` attempt (`SEC-7`).
const UPGRADE_FAILURE_COOLDOWN: std::time::Duration = std::time::Duration::from_secs(30);

/// Frames above this size are transient (history, transcripts, file reads).
/// Their buffers are released instead of pinning that capacity for the rest
/// of the connection, and the allocator is asked to return the pages.
const LARGE_FRAME_BYTES: usize = 256 * 1024;

fn release_large_frame(buffer: &mut Vec<u8>) {
    if buffer.capacity() > LARGE_FRAME_BYTES {
        *buffer = Vec::new();
        allocator::trim();
    }
}

/// Freshness TTL for cached daemon capabilities on the same socket identity.
const DAEMON_CAPS_TTL: std::time::Duration = std::time::Duration::from_secs(30);
/// Freshness TTL for cached `daemon_user_connections` presence snapshots.
const USER_CONNECTIONS_TTL: std::time::Duration = std::time::Duration::from_secs(2);
/// Freshness TTL for cached external session disk scans in `list_sessions`.
const EXTERNAL_SESSIONS_TTL: std::time::Duration = std::time::Duration::from_secs(30);
/// Cap cached external-session entries to bound memory across varied filters.
const EXTERNAL_SESSIONS_CACHE_MAX: usize = 16;

#[derive(Debug, Clone, PartialEq, Eq)]
struct SocketIdentity {
    #[cfg(unix)]
    dev: u64,
    #[cfg(unix)]
    ino: u64,
    modified: Option<std::time::SystemTime>,
}

fn socket_identity(socket: &std::path::Path) -> Option<SocketIdentity> {
    let Ok(meta) = std::fs::metadata(socket) else {
        return None;
    };
    let modified = match meta.modified() {
        Ok(ts) => Some(ts),
        Err(err) => {
            rayucode_base::logging::debug(&format!(
                "socket_identity mtime unavailable for {}: {err}",
                socket.display()
            ));
            None
        }
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Some(SocketIdentity {
            dev: meta.dev(),
            ino: meta.ino(),
            modified,
        })
    }
    #[cfg(not(unix))]
    {
        Some(SocketIdentity { modified })
    }
}

#[derive(Clone)]
struct CachedDaemonCaps {
    caps: Vec<String>,
    fetched_at: std::time::Instant,
    identity: Option<SocketIdentity>,
}

/// Last successful capability snapshot per legacy daemon socket path.
///
/// Serving fresh snapshots avoids dialing a second disposable socket on every
/// `hello` (eliminating 1.5 s timeout stalls when the daemon is busy), while
/// socket identity checks invalidate immediately after a daemon restart.
static DAEMON_CAPS_CACHE: std::sync::OnceLock<
    std::sync::Mutex<std::collections::HashMap<PathBuf, CachedDaemonCaps>>,
> = std::sync::OnceLock::new();

fn cache_daemon_capabilities(socket: &std::path::Path, caps: &[String]) {
    let cache = DAEMON_CAPS_CACHE.get_or_init(|| std::sync::Mutex::new(Default::default()));
    let entry = CachedDaemonCaps {
        caps: caps.to_vec(),
        fetched_at: std::time::Instant::now(),
        identity: socket_identity(socket),
    };
    if let Ok(mut guard) = cache.lock() {
        guard.insert(socket.to_path_buf(), entry);
    }
}

fn cached_daemon_capabilities_entry(socket: &std::path::Path) -> Option<CachedDaemonCaps> {
    let cache = DAEMON_CAPS_CACHE.get()?;
    cache.lock().ok()?.get(socket).cloned()
}

/// Capabilities the native daemon advertises in its ping reply. `None` means
/// the live probe failed (does not consult the cache).
///
/// Probe only an old, universally supported control request on a disposable
/// connection. Older daemons close that connection after ping, and may close
/// connections receiving unknown requests. Never probe on the session stream.
async fn daemon_capabilities(socket: &std::path::Path) -> Option<Vec<String>> {
    let probe = async {
        let mut stream = Stream::connect(socket).await.ok()?;
        write_json_line(&mut stream, &serde_json::json!({"type":"ping", "id":0}))
            .await
            .ok()?;
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        read_frame(&mut reader, &mut line).await.ok()?;
        let reply: Value = serde_json::from_str(&line).ok()?;
        if reply["type"] != "pong" || reply["id"] != 0 {
            return None;
        }
        Some(
            reply["capabilities"]
                .as_array()
                .map(|caps| {
                    caps.iter()
                        .filter_map(|cap| cap.as_str().map(str::to_string))
                        .collect::<Vec<String>>()
                })
                .unwrap_or_default(),
        )
    };
    let result = tokio::time::timeout(std::time::Duration::from_millis(1500), probe)
        .await
        .ok()
        .flatten();
    if let Some(ref caps) = result {
        cache_daemon_capabilities(socket, caps);
    }
    result
}

/// Resolve daemon capabilities for `hello`.
///
/// Reuses a fresh cached snapshot for the same socket identity without dialing
/// a redundant disposable connection. Falls back to a stale snapshot for the
/// same socket identity if a refresh probe times out while the daemon is busy.
async fn daemon_capabilities_for_hello(socket: &std::path::Path) -> Option<Vec<String>> {
    let current_id = socket_identity(socket);
    let cached = cached_daemon_capabilities_entry(socket)
        .filter(|entry| entry.identity.is_some() && entry.identity == current_id);
    if let Some(ref entry) = cached
        && entry.fetched_at.elapsed() < DAEMON_CAPS_TTL
    {
        return Some(entry.caps.clone());
    }
    daemon_capabilities(socket)
        .await
        .or_else(|| cached.map(|entry| entry.caps))
}

#[derive(Clone, Default)]
struct DaemonPresenceSnapshot {
    ids: std::collections::HashSet<String>,
    active_products: std::collections::HashMap<String, Vec<String>>,
}

#[derive(Clone)]
struct CachedUserConnections {
    snapshot: DaemonPresenceSnapshot,
    fetched_at: std::time::Instant,
    identity: Option<SocketIdentity>,
}

static USER_CONNECTIONS_CACHE: std::sync::OnceLock<
    std::sync::Mutex<std::collections::HashMap<PathBuf, CachedUserConnections>>,
> = std::sync::OnceLock::new();

async fn daemon_user_connections_cached(
    socket: &std::path::Path,
    force_refresh: bool,
) -> DaemonPresenceSnapshot {
    let current_id = socket_identity(socket);
    let cached = USER_CONNECTIONS_CACHE
        .get()
        .and_then(|cache| cache.lock().ok())
        .and_then(|guard| guard.get(socket).cloned())
        .filter(|entry| entry.identity.is_some() && entry.identity == current_id);
    if !force_refresh
        && let Some(ref entry) = cached
        && entry.fetched_at.elapsed() < USER_CONNECTIONS_TTL
    {
        return entry.snapshot.clone();
    }
    match daemon_user_connections_live(socket).await {
        Some(snapshot) => {
            let cache =
                USER_CONNECTIONS_CACHE.get_or_init(|| std::sync::Mutex::new(Default::default()));
            if let Ok(mut guard) = cache.lock() {
                guard.insert(
                    socket.to_path_buf(),
                    CachedUserConnections {
                        snapshot: snapshot.clone(),
                        fetched_at: std::time::Instant::now(),
                        identity: current_id,
                    },
                );
            }
            snapshot
        }
        None => cached.map(|entry| entry.snapshot).unwrap_or_default(),
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct ExternalSessionsCacheKey {
    roots_signature: Vec<Option<PathBuf>>,
    antigravity_dirs: Vec<PathBuf>,
    scan_limit: usize,
    sources: Vec<String>,
}

#[derive(Clone)]
struct CachedExternalSessions {
    sessions: Vec<rayucode_base::import::discovery::ExternalSessionSummary>,
    fetched_at: std::time::Instant,
    dir_mtimes: Vec<Option<std::time::SystemTime>>,
}

static EXTERNAL_SESSIONS_CACHE: std::sync::OnceLock<
    std::sync::Mutex<std::collections::HashMap<ExternalSessionsCacheKey, CachedExternalSessions>>,
> = std::sync::OnceLock::new();

fn invalidate_external_sessions_cache() {
    if let Some(cache) = EXTERNAL_SESSIONS_CACHE.get()
        && let Ok(mut guard) = cache.lock()
    {
        guard.clear();
    }
}

fn external_roots_key_and_mtimes(
    roots: &rayucode_base::import::discovery::DiscoveryRoots,
    scan_limit: usize,
    sources: &[String],
) -> (ExternalSessionsCacheKey, Vec<Option<std::time::SystemTime>>) {
    let mut normalized_sources = sources.to_vec();
    normalized_sources.sort();
    normalized_sources.dedup();
    let root_paths = vec![
        roots.claude_projects_dir.clone(),
        roots.claude_desktop_sessions_dir.clone(),
        roots.codex_sessions_dir.clone(),
        roots.codex_global_state_path.clone(),
        roots.cursor_projects_dir.clone(),
        roots.opencode_sessions_dir.clone(),
        roots.pi_sessions_dir.clone(),
    ];
    let mut mtimes = Vec::with_capacity(root_paths.len() + roots.antigravity_dirs.len());
    for p in &root_paths {
        mtimes.push(
            p.as_ref()
                .and_then(|path| std::fs::metadata(path).ok())
                .and_then(|m| m.modified().ok()),
        );
    }
    for p in &roots.antigravity_dirs {
        mtimes.push(std::fs::metadata(p).ok().and_then(|m| m.modified().ok()));
    }
    let key = ExternalSessionsCacheKey {
        roots_signature: root_paths,
        antigravity_dirs: roots.antigravity_dirs.clone(),
        scan_limit,
        sources: normalized_sources,
    };
    (key, mtimes)
}

async fn list_external_sessions_cached(
    scan_limit: usize,
    sources: Vec<String>,
    force_refresh: bool,
) -> Vec<rayucode_base::import::discovery::ExternalSessionSummary> {
    tokio::task::spawn_blocking(move || {
        let roots = rayucode_base::import::discovery::DiscoveryRoots::default_from_env();
        let (key, dir_mtimes) = external_roots_key_and_mtimes(&roots, scan_limit, &sources);
        if !force_refresh
            && let Some(cache) = EXTERNAL_SESSIONS_CACHE.get()
            && let Ok(guard) = cache.lock()
            && let Some(entry) = guard.get(&key)
            && entry.fetched_at.elapsed() < EXTERNAL_SESSIONS_TTL
            && entry.dir_mtimes == dir_mtimes
        {
            return entry.sessions.clone();
        }
        let scanned = rayucode_base::import::discovery::list_external_sessions_with_roots(
            &roots,
            scan_limit,
            Some(sources.as_slice()),
        );
        let cache =
            EXTERNAL_SESSIONS_CACHE.get_or_init(|| std::sync::Mutex::new(Default::default()));
        if let Ok(mut guard) = cache.lock() {
            if guard.len() >= EXTERNAL_SESSIONS_CACHE_MAX
                && !guard.contains_key(&key)
                && let Some(oldest_key) = guard
                    .iter()
                    .min_by_key(|(_, v)| v.fetched_at)
                    .map(|(k, _)| k.clone())
            {
                guard.remove(&oldest_key);
            }
            guard.insert(
                key,
                CachedExternalSessions {
                    sessions: scanned.clone(),
                    fetched_at: std::time::Instant::now(),
                    dir_mtimes,
                },
            );
        }
        scanned
    })
    .await
    .unwrap_or_default()
}

/// Fresh source-daemon connections and active-product sets. A disposable Ping
/// never subscribes, resumes, or creates a session. Returns `None` on transient
/// connect/timeout failure so callers avoid caching an empty presence snapshot
/// over a good one.
async fn daemon_user_connections_live(socket: &std::path::Path) -> Option<DaemonPresenceSnapshot> {
    let probe = async {
        let mut stream = Stream::connect(socket)
            .await
            .context("connect presence probe")?;
        write_json_line(&mut stream, &serde_json::json!({"type":"ping", "id":0})).await?;
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        read_frame(&mut reader, &mut line).await?;
        let reply: Value = serde_json::from_str(&line).context("parse presence pong")?;
        if reply["type"] != "pong" || reply["id"] != 0 {
            anyhow::bail!("presence probe received an uncorrelated reply");
        }
        // Older daemons do not advertise connection presence.
        let ids: std::collections::HashSet<String> =
            if reply["user_connected_session_ids"].is_null() {
                std::collections::HashSet::new()
            } else {
                let raw: Vec<String> =
                    serde_json::from_value(reply["user_connected_session_ids"].clone())
                        .context("parse connected session IDs")?;
                raw.into_iter().filter(|id| !id.is_empty()).collect()
            };
        let active_products: std::collections::HashMap<String, Vec<String>> =
            if reply["session_active_products"].is_null() {
                std::collections::HashMap::new()
            } else {
                serde_json::from_value(reply["session_active_products"].clone()).unwrap_or_default()
            };
        Ok::<_, anyhow::Error>(DaemonPresenceSnapshot {
            ids,
            active_products,
        })
    };
    match tokio::time::timeout(std::time::Duration::from_millis(500), probe).await {
        Ok(Ok(snapshot)) => Some(snapshot),
        Ok(Err(error)) => {
            eprintln!("Harness presence snapshot unavailable: {error:#}");
            None
        }
        Err(_) => {
            eprintln!("Harness presence probe timed out, preserving last presence snapshot");
            None
        }
    }
}

#[cfg(test)]
async fn daemon_user_connections(socket: &std::path::Path) -> std::collections::HashSet<String> {
    daemon_user_connections_live(socket)
        .await
        .map(|snapshot| snapshot.ids)
        .unwrap_or_default()
}

/// Largest single request frame accepted from an API client, in bytes.
///
/// `read_line` grows its buffer until it finds a newline, so a client that
/// never sends one makes the bridge allocate without bound: one connection can
/// exhaust the host's memory, and the bridge serves every client on the
/// machine. A 32 MiB aggregate PDF budget expands to ~43 MiB of base64,
/// so 64 MiB leaves room for metadata while retaining a finite frame bound.
const MAX_FRAME_BYTES: u64 = 64 * 1024 * 1024;

/// Read one newline-delimited frame, refusing to buffer more than
/// `MAX_FRAME_BYTES`. Returns `Ok(0)` at end of stream, like `read_line`.
async fn read_frame<R>(reader: &mut R, line: &mut String) -> std::io::Result<usize>
where
    R: tokio::io::AsyncBufRead + Unpin,
{
    line.clear();
    let mut limited = tokio::io::AsyncReadExt::take(reader, MAX_FRAME_BYTES);
    let read = limited.read_line(line).await?;
    // A full buffer with no terminator means the frame exceeded the cap (or is
    // exactly at it and unterminated); either way it cannot be trusted.
    if read as u64 == MAX_FRAME_BYTES && !line.ends_with('\n') {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("frame exceeds {MAX_FRAME_BYTES} byte limit"),
        ));
    }
    Ok(read)
}

/// Cancellation-safe variant for the multiplexed client loop. Tokio guarantees
/// `read_until` retains bytes already appended to `frame` when another select
/// branch wins, unlike `read_line` with a temporary String.
async fn read_frame_bytes<R>(reader: &mut R, frame: &mut Vec<u8>) -> std::io::Result<usize>
where
    R: tokio::io::AsyncBufRead + Unpin,
{
    // A cancelled read retains its prefix. Limit the remaining bytes, not
    // each invocation separately, or repeated cancellation defeats the cap.
    let remaining = MAX_FRAME_BYTES.saturating_sub(frame.len() as u64);
    let mut limited = tokio::io::AsyncReadExt::take(reader, remaining);
    limited.read_until(b'\n', frame).await?;
    if frame.len() as u64 >= MAX_FRAME_BYTES && !frame.ends_with(b"\n") {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("frame exceeds {MAX_FRAME_BYTES} byte limit"),
        ));
    }
    Ok(frame.len())
}

/// Run the bridge accept loop forever.
#[cfg(unix)]
pub(crate) struct InstanceLock {
    _file: std::fs::File,
    path: PathBuf,
}

#[cfg(unix)]
impl Drop for InstanceLock {
    fn drop(&mut self) {
        use std::os::unix::fs::MetadataExt;

        // Best effort: unlink only if the path still points to our locked inode
        // so we never remove a replacement lock held by another bridge.
        let same_inode = self
            ._file
            .metadata()
            .ok()
            .zip(std::fs::metadata(&self.path).ok())
            .is_some_and(|(held, on_disk)| {
                held.dev() == on_disk.dev() && held.ino() == on_disk.ino()
            });
        if same_inode {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

#[cfg(unix)]
pub(crate) fn read_lock_pid(api_socket: &std::path::Path) -> Option<u32> {
    let raw = std::fs::read_to_string(api_socket.with_extension("lock")).ok()?;
    let pid = raw.trim().parse::<u32>().ok()?;
    (pid > 1).then_some(pid)
}

/// Take the exclusive bridge lock beside the API socket, or report that a live
/// bridge already holds it. `flock` is released by the kernel when the holder
/// dies, so a crashed bridge never wedges the next one out.
#[cfg(unix)]
pub(crate) fn single_instance_lock(api_socket: &std::path::Path) -> Result<Option<InstanceLock>> {
    use std::io::{Seek, SeekFrom, Write};
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::MetadataExt;

    let path = api_socket.with_extension("lock");
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).ok();
    }
    for _ in 0..16 {
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .open(&path)
            .with_context(|| format!("open bridge lock {}", path.display()))?;
        let taken = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0;
        if !taken {
            return Ok(None);
        }

        let locked_meta = file.metadata()?;
        match std::fs::metadata(&path) {
            Ok(path_meta)
                if path_meta.dev() == locked_meta.dev() && path_meta.ino() == locked_meta.ino() =>
            {
                let _ = file.set_len(0);
                let _ = file.seek(SeekFrom::Start(0));
                let _ = writeln!(file, "{}", std::process::id());
                let _ = file.flush();
                return Ok(Some(InstanceLock { _file: file, path }));
            }
            Ok(_) => continue,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
            Err(err) => return Err(err.into()),
        }
    }
    Ok(None)
}

#[cfg(unix)]
async fn socket_is_connectable(api_socket: &std::path::Path) -> bool {
    tokio::time::timeout(
        std::time::Duration::from_millis(150),
        tokio::net::UnixStream::connect(api_socket),
    )
    .await
    .is_ok_and(|res| res.is_ok())
}

#[cfg(windows)]
async fn pipe_is_connectable(api_socket: &std::path::Path) -> bool {
    tokio::time::timeout(
        std::time::Duration::from_millis(150),
        Stream::connect(api_socket),
    )
    .await
    .is_ok_and(|res| res.is_ok())
}

/// Records the owning Windows bridge PID alongside `api_socket` (mirroring
/// Unix's `rayu-api.lock` PID record) so Desktop/VS Code upgrades can reliably
/// locate and stop a previous Windows bridge before launching the new binary.
#[cfg(windows)]
struct WindowsBridgePidFile {
    path: PathBuf,
    pid: u32,
}

#[cfg(windows)]
impl WindowsBridgePidFile {
    fn create(api_socket: &std::path::Path) -> Option<Self> {
        let path = api_socket.with_extension("lock");
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let pid = std::process::id();
        std::fs::write(&path, format!("{pid}\n")).ok()?;
        Some(Self { path, pid })
    }
}

#[cfg(windows)]
impl Drop for WindowsBridgePidFile {
    fn drop(&mut self) {
        if let Ok(raw) = std::fs::read_to_string(&self.path)
            && raw.trim().parse::<u32>().ok() == Some(self.pid)
        {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

struct BridgeUpgradeController {
    single_flight: tokio::sync::Mutex<()>,
    last_failed_at: std::sync::Mutex<Option<std::time::Instant>>,
    cooldown: std::time::Duration,
    upgrade_tx: tokio::sync::mpsc::Sender<rayucode_build_support::VerifiedUpgradeCandidate>,
}

impl BridgeUpgradeController {
    fn new(
        upgrade_tx: tokio::sync::mpsc::Sender<rayucode_build_support::VerifiedUpgradeCandidate>,
    ) -> Self {
        Self {
            single_flight: tokio::sync::Mutex::new(()),
            last_failed_at: std::sync::Mutex::new(None),
            cooldown: UPGRADE_FAILURE_COOLDOWN,
            upgrade_tx,
        }
    }

    fn cooldown_remaining(&self) -> Option<std::time::Duration> {
        let guard = self
            .last_failed_at
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let last = (*guard)?;
        let elapsed = last.elapsed();
        (elapsed < self.cooldown).then(|| self.cooldown - elapsed)
    }

    fn record_failure(&self) {
        *self
            .last_failed_at
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(std::time::Instant::now());
    }
}

#[cfg(any(unix, windows))]
fn strip_runtime_identity_env(command: &mut std::process::Command) {
    for key in [
        "RAYU_RUNTIME_RELEASE_SEMVER",
        "RAYU_RUNTIME_RELEASE_GIT_HASH",
        "RAYU_RUNTIME_RELEASE_GIT_DATE",
        "RAYU_RUNTIME_RELEASE_GIT_TAG",
        "RAYU_READY_FD",
    ] {
        command.env_remove(key);
    }
}

/// Perform self-upgrade of the local harness API bridge process once the daemon
/// has accepted the idle upgrade (`SEC-1`).
fn perform_bridge_self_upgrade(
    verified: &rayucode_build_support::VerifiedUpgradeCandidate,
    api_socket: &std::path::Path,
    legacy_socket: &std::path::Path,
) -> Result<()> {
    rayucode_build_support::reverify_managed_upgrade_candidate(verified)
        .context("bridge upgrade candidate changed before exec")?;
    let mut command = std::process::Command::new(&verified.path);
    command
        .args(["--no-update", "api-bridge", "--api-socket"])
        .arg(api_socket)
        .env("RAYU_SOCKET", legacy_socket)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    strip_runtime_identity_env(&mut command);

    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // `File::open` and `UnixListener` set `CLOEXEC` by default on Unix, so
        // exec atomically closes the old listener and flock on success while
        // keeping the old bridge intact if exec returns an error.
        let err = command.exec();
        Err(err).context("exec replacement api-bridge failed")
    }

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command
            .args(["--wait-for-pid", &std::process::id().to_string()])
            .creation_flags(CREATE_NEW_PROCESS_GROUP | DETACHED_PROCESS | CREATE_NO_WINDOW);
        let _child = command
            .spawn()
            .context("spawn replacement Windows api-bridge failed")?;
        return Ok(());
    }

    #[cfg(not(any(unix, windows)))]
    {
        let _ = command;
        anyhow::bail!("bridge self-upgrade is unsupported on this platform");
    }
}

async fn forward_daemon_upgrade_runtime(
    legacy_socket: &std::path::Path,
    candidate_path: &std::path::Path,
) -> Result<(String, String)> {
    let mut stream = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        Stream::connect(legacy_socket),
    )
    .await
    .context("timed out connecting to daemon for upgrade_runtime")?
    .context("failed to connect to daemon for upgrade_runtime")?;
    write_json_line(
        &mut stream,
        &serde_json::json!({
            "type": "upgrade_runtime",
            "id": 1,
            "candidate": candidate_path.display().to_string(),
        }),
    )
    .await?;
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        line.clear();
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            anyhow::bail!("timed out awaiting daemon upgrade_runtime status");
        }
        let n = tokio::time::timeout(remaining, read_frame(&mut reader, &mut line))
            .await
            .context("timed out awaiting daemon upgrade_runtime status")??;
        if n == 0 {
            anyhow::bail!("daemon closed connection before reporting upgrade_runtime status");
        }
        if line.trim().is_empty() {
            continue;
        }
        let reply: Value = serde_json::from_str(line.trim())?;
        match reply["type"].as_str() {
            Some("ack") => continue,
            Some("reload_progress") => {
                let step = reply["step"].as_str().unwrap_or("failed").to_string();
                let message = reply["message"]
                    .as_str()
                    .unwrap_or("Runtime upgrade status reported.")
                    .to_string();
                return Ok((step, message));
            }
            Some("error") => {
                let message = reply["message"]
                    .as_str()
                    .unwrap_or("Daemon rejected runtime upgrade.")
                    .to_string();
                let lower = message.to_ascii_lowercase();
                if lower.contains("unknown") || lower.contains("unsupported") {
                    return Ok((
                        "unsupported".to_string(),
                        format!(
                            "Connected Rayu daemon does not support live runtime upgrades (missing `shared_daemon_v1` capability): {message}"
                        ),
                    ));
                }
                return Ok(("invalid".to_string(), message));
            }
            _ => continue,
        }
    }
}

async fn handle_upgrade_runtime_request(
    api_id: u64,
    request: &Value,
    legacy_socket: &std::path::Path,
    upgrade_controller: Option<&std::sync::Arc<BridgeUpgradeController>>,
    shared_daemon_supported: bool,
) -> (
    ServerFrame,
    Option<rayucode_build_support::VerifiedUpgradeCandidate>,
) {
    let Some(controller) = upgrade_controller else {
        return (
            ServerFrame::reply(
                api_id,
                ApiEvent::Error {
                    code: ErrorCode::InvalidRequest,
                    message: "upgrade_runtime is not permitted over stdio or remote connections"
                        .into(),
                    detail_code: None,
                    model_code: None,
                    request_url: None,
                    retry_after_secs: None,
                    notice: None,
                },
            ),
            None,
        );
    };
    if !shared_daemon_supported {
        return (
            ServerFrame::reply(
                api_id,
                ApiEvent::UpgradeRuntimeResult {
                    status: "unsupported".into(),
                    message: "Connected Rayu daemon does not support live runtime upgrades (missing `shared_daemon_v1` capability); restart or update the daemon.".into(),
                    version: None,
                },
            ),
            None,
        );
    }
    let Ok(_flight_guard) = controller.single_flight.try_lock() else {
        return (
            ServerFrame::reply(
                api_id,
                ApiEvent::UpgradeRuntimeResult {
                    status: "busy".into(),
                    message: "Another runtime upgrade is already in progress.".into(),
                    version: None,
                },
            ),
            None,
        );
    };
    if let Some(wait) = controller.cooldown_remaining() {
        return (
            ServerFrame::reply(
                api_id,
                ApiEvent::UpgradeRuntimeResult {
                    status: "invalid".into(),
                    message: format!(
                        "Runtime upgrade temporarily rate-limited after a recent failed attempt (retry in {}s).",
                        wait.as_secs().max(1)
                    ),
                    version: None,
                },
            ),
            None,
        );
    }
    let Some(candidate_str) = request["candidate"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        controller.record_failure();
        return (
            ServerFrame::reply(
                api_id,
                ApiEvent::UpgradeRuntimeResult {
                    status: "invalid".into(),
                    message: "upgrade_runtime requires a non-empty local candidate path.".into(),
                    version: None,
                },
            ),
            None,
        );
    };
    let candidate_owned = PathBuf::from(candidate_str);
    let verified = match tokio::task::spawn_blocking(move || {
        rayucode_build_support::verify_managed_upgrade_candidate(&candidate_owned)
    })
    .await
    {
        Ok(Ok(verified)) => verified,
        Ok(Err(error)) => {
            controller.record_failure();
            return (
                ServerFrame::reply(
                    api_id,
                    ApiEvent::UpgradeRuntimeResult {
                        status: "invalid".into(),
                        message: format!("Runtime upgrade candidate rejected: {error}"),
                        version: None,
                    },
                ),
                None,
            );
        }
        Err(_) => {
            controller.record_failure();
            return (
                ServerFrame::reply(
                    api_id,
                    ApiEvent::UpgradeRuntimeResult {
                        status: "failed".into(),
                        message: "Runtime upgrade candidate verification task failed.".into(),
                        version: None,
                    },
                ),
                None,
            );
        }
    };

    let (step, message) = match forward_daemon_upgrade_runtime(legacy_socket, &verified.path).await
    {
        Ok(res) => res,
        Err(error) => {
            controller.record_failure();
            return (
                ServerFrame::reply(
                    api_id,
                    ApiEvent::UpgradeRuntimeResult {
                        status: "failed".into(),
                        message: format!("Runtime upgrade failed: {error}"),
                        version: None,
                    },
                ),
                None,
            );
        }
    };

    match step.as_str() {
        "upgrading" => (
            ServerFrame::reply(
                api_id,
                ApiEvent::UpgradeRuntimeResult {
                    status: "upgrading".into(),
                    message,
                    version: Some(verified.version.clone()),
                },
            ),
            Some(verified),
        ),
        "unchanged" => {
            let bridge_older = rayucode_build_support::parse_strict_semver(&verified.version)
                .ok()
                .zip(
                    rayucode_build_support::parse_strict_semver(
                        rayucode_build_meta::update_semver(),
                    )
                    .ok(),
                )
                .is_some_and(|(cand, cur)| cand > cur);
            if bridge_older {
                (
                    ServerFrame::reply(
                        api_id,
                        ApiEvent::UpgradeRuntimeResult {
                            status: "upgrading".into(),
                            message:
                                "Daemon is already up to date; upgrading API bridge while idle."
                                    .into(),
                            version: Some(verified.version.clone()),
                        },
                    ),
                    Some(verified),
                )
            } else {
                (
                    ServerFrame::reply(
                        api_id,
                        ApiEvent::UpgradeRuntimeResult {
                            status: "unchanged".into(),
                            message,
                            version: Some(verified.version),
                        },
                    ),
                    None,
                )
            }
        }
        "busy" | "unsupported" => (
            ServerFrame::reply(
                api_id,
                ApiEvent::UpgradeRuntimeResult {
                    status: step,
                    message,
                    version: None,
                },
            ),
            None,
        ),
        _ => {
            controller.record_failure();
            let normalized = if step == "failed" {
                "failed".into()
            } else {
                "invalid".into()
            };
            (
                ServerFrame::reply(
                    api_id,
                    ApiEvent::UpgradeRuntimeResult {
                        status: normalized,
                        message,
                        version: None,
                    },
                ),
                None,
            )
        }
    }
}

pub async fn run_bridge(api_socket: PathBuf, legacy_socket: PathBuf) -> Result<()> {
    run_bridge_with_watchdog(api_socket, legacy_socket, std::time::Duration::from_secs(2)).await
}

async fn run_bridge_with_watchdog(
    api_socket: PathBuf,
    legacy_socket: PathBuf,
    watchdog_interval: std::time::Duration,
) -> Result<()> {
    // Only one bridge may own the socket.
    //
    // This is the fix for clients seeing "disconnected: harness API stream
    // closed" at random: every desktop client spawned a bridge on demand, and
    // each new bridge unlinked the live socket and bound its own. The older
    // bridges kept running with their connected clients, but the *pathname*
    // now pointed at the newest one, and each reconnect churned the same way.
    // Whoever lost the race had its clients dropped. Refusing to start when a
    // live bridge holds the lock makes on-demand spawning idempotent, which is
    // what every caller already assumes.
    #[cfg(unix)]
    let _lock = match single_instance_lock(&api_socket)? {
        Some(lock) => lock,
        None => {
            // Confirm another bridge is genuinely accepting connections on
            // `api_socket` (briefly waiting in case it is between flock and
            // bind). If the lock is held by an orphaned bridge whose socket
            // file was unlinked, report an explicit error instead of exiting
            // silently with code 0.
            let mut reachable = false;
            for attempt in 0..5 {
                if socket_is_connectable(&api_socket).await {
                    reachable = true;
                    break;
                }
                if attempt < 4 {
                    tokio::time::sleep(std::time::Duration::from_millis(80)).await;
                }
            }
            if reachable {
                eprintln!(
                    "harness API bridge: another bridge already owns {}; exiting",
                    api_socket.display()
                );
                return Ok(());
            }
            let holder = read_lock_pid(&api_socket)
                .map(|pid| format!(" by pid {pid}"))
                .unwrap_or_default();
            anyhow::bail!(
                "harness API bridge: lock {} is held{holder} but socket {} is unreachable",
                api_socket.with_extension("lock").display(),
                api_socket.display()
            );
        }
    };
    // A stale socket file blocks bind on Unix. On Windows there is no file to
    // remove: the pipe namespace is not the filesystem. Safe to unlink here
    // only because we hold the exclusive lock above, so no live bridge owns it.
    #[cfg(unix)]
    let _ = std::fs::remove_file(&api_socket);
    if let Some(parent) = api_socket.parent() {
        std::fs::create_dir_all(parent).ok();
    }
    // `mut` only on Windows: the named-pipe listener republishes a pipe
    // instance on every accept, so accepting takes `&mut self`. Unix's
    // UnixListener::accept takes `&self`, and an unconditional `mut` there is
    // an unused_mut warning, so the binding is declared per platform rather
    // than warning on every build.
    #[cfg(windows)]
    if pipe_is_connectable(&api_socket).await {
        eprintln!(
            "harness API bridge: another bridge already owns {}; exiting",
            api_socket.display()
        );
        return Ok(());
    }
    #[cfg(windows)]
    let mut listener = Listener::bind(&api_socket)
        .with_context(|| format!("bind API socket {}", api_socket.display()))?;
    #[cfg(windows)]
    let _win_pid_file = WindowsBridgePidFile::create(&api_socket);
    #[cfg(unix)]
    let listener = Listener::bind(&api_socket)
        .with_context(|| format!("bind API socket {}", api_socket.display()))?;
    // Restrict the socket to its owner, matching the daemon socket it fronts.
    //
    // Without this the bridge widens access to everything behind it: the
    // daemon socket is 0600, but a default-umask bind here produced 0755, so
    // any local user could drive sessions, read transcripts, and spend the
    // owner's provider tokens. A bridge must never be more permissive than
    // the thing it bridges to.
    //
    // Unix only: a Windows named pipe carries an ACL rather than a file mode,
    // and the transport applies it when publishing the pipe.
    #[cfg(unix)]
    let bound_socket_id = {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        std::fs::set_permissions(&api_socket, std::fs::Permissions::from_mode(0o600))
            .with_context(|| format!("restrict API socket {}", api_socket.display()))?;
        std::fs::metadata(&api_socket)
            .ok()
            .map(|meta| (meta.dev(), meta.ino()))
    };
    #[cfg(unix)]
    let mut socket_watchdog = {
        let mut interval = tokio::time::interval(watchdog_interval);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        interval.tick().await;
        interval
    };
    #[cfg(not(unix))]
    let _ = watchdog_interval;
    eprintln!(
        "harness API bridge: listening on {} -> {}",
        api_socket.display(),
        legacy_socket.display()
    );
    let (config_tx, _) = tokio::sync::broadcast::channel::<ServerFrame>(64);
    let (upgrade_tx, mut upgrade_rx) =
        tokio::sync::mpsc::channel::<rayucode_build_support::VerifiedUpgradeCandidate>(1);
    let upgrade_controller = std::sync::Arc::new(BridgeUpgradeController::new(upgrade_tx));
    loop {
        #[cfg(unix)]
        let accept_res = tokio::select! {
            biased;
            Some(verified) = upgrade_rx.recv() => {
                match perform_bridge_self_upgrade(&verified, &api_socket, &legacy_socket) {
                    Ok(()) => return Ok(()),
                    Err(error) => {
                        eprintln!("harness API bridge: self-upgrade failed; keeping existing bridge: {error:#}");
                        continue;
                    }
                }
            }
            res = listener.accept() => res,
            _ = socket_watchdog.tick() => {
                if let Some((expected_dev, expected_ino)) = bound_socket_id {
                    use std::os::unix::fs::MetadataExt;
                    let still_ours = std::fs::metadata(&api_socket)
                        .ok()
                        .is_some_and(|meta| meta.dev() == expected_dev && meta.ino() == expected_ino);
                    if !still_ours {
                        eprintln!(
                            "harness API bridge: socket {} was removed or replaced; exiting",
                            api_socket.display()
                        );
                        return Ok(());
                    }
                }
                continue;
            }
        };
        #[cfg(not(unix))]
        let accept_res = tokio::select! {
            biased;
            Some(verified) = upgrade_rx.recv() => {
                match perform_bridge_self_upgrade(&verified, &api_socket, &legacy_socket) {
                    Ok(()) => return Ok(()),
                    Err(error) => {
                        eprintln!("harness API bridge: self-upgrade failed; keeping existing bridge: {error:#}");
                        continue;
                    }
                }
            }
            res = listener.accept() => res,
        };
        let (stream, _) = match accept_res {
            Ok(accepted) => accepted,
            Err(error) => {
                // Transient accept errors (EMFILE/ENFILE/ECONNABORTED/EINTR)
                // must not crash the bridge and disconnect every active client.
                eprintln!("harness API bridge: accept error: {error}");
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                continue;
            }
        };
        #[cfg(unix)]
        if let Err(error) = rayucode_transport::verify_peer_same_uid(&stream) {
            eprintln!("harness API bridge: rejecting peer connection: {error}");
            continue;
        }
        let legacy = legacy_socket.clone();
        let config_bus = config_tx.clone();
        let upgrade_ctl = std::sync::Arc::clone(&upgrade_controller);
        tokio::spawn(async move {
            if let Err(error) =
                handle_api_client(stream, legacy, config_bus, Some(upgrade_ctl)).await
            {
                eprintln!("harness API bridge: client ended: {error:#}");
            }
            // A closed client drops its translation state and buffers.
            allocator::trim();
        });
    }
}

async fn handle_api_client(
    stream: Stream,
    legacy_socket: PathBuf,
    config_tx: tokio::sync::broadcast::Sender<ServerFrame>,
    upgrade_controller: Option<std::sync::Arc<BridgeUpgradeController>>,
) -> Result<()> {
    let (read_half, write_half) = stream.into_split();
    run_bridge_stream_inner(
        read_half,
        write_half,
        legacy_socket,
        config_tx,
        upgrade_controller,
        DEFAULT_HELLO_HANDSHAKE_TIMEOUT,
    )
    .await
}

/// Serve the process's stdin/stdout as one API connection.
///
/// Read stdin on a plain thread, not Tokio's blocking pool: Tokio stdin cannot
/// be cancelled and otherwise prevents process exit when the daemon disconnects
/// while SSH still holds stdin open. This entrypoint is for a CLI process only.
#[cfg(unix)]
pub async fn run_bridge_stdio(legacy_socket: PathBuf) -> Result<()> {
    let (input, mut writer) = std::os::unix::net::UnixStream::pair()?;
    input.set_nonblocking(true)?;
    let input = tokio::net::UnixStream::from_std(input)?;
    std::thread::Builder::new()
        .name("api-stdin".into())
        .spawn(move || {
            let _ = std::io::copy(&mut std::io::stdin().lock(), &mut writer);
            let _ = writer.shutdown(std::net::Shutdown::Write);
        })?;
    run_bridge_stream(input, tokio::io::stdout(), legacy_socket).await
}

/// Serve one stable API connection over a duplex byte stream, including SSH
/// stdio. No API listener or filesystem socket is created for this connection.
pub async fn run_bridge_stream<R, W>(
    read_half: R,
    write_half: W,
    legacy_socket: PathBuf,
) -> Result<()>
where
    R: tokio::io::AsyncRead + Unpin,
    W: tokio::io::AsyncWrite + Unpin,
{
    let (config_tx, _) = tokio::sync::broadcast::channel::<ServerFrame>(64);
    run_bridge_stream_with_config_bus(read_half, write_half, legacy_socket, config_tx).await
}

/// Serve one stable API connection sharing a `ConfigChanged` broadcast bus with peer clients.
/// Local runtime upgrade is disabled on raw/stdio streams (`SEC-1`).
pub async fn run_bridge_stream_with_config_bus<R, W>(
    read_half: R,
    write_half: W,
    legacy_socket: PathBuf,
    config_tx: tokio::sync::broadcast::Sender<ServerFrame>,
) -> Result<()>
where
    R: tokio::io::AsyncRead + Unpin,
    W: tokio::io::AsyncWrite + Unpin,
{
    run_bridge_stream_inner(
        read_half,
        write_half,
        legacy_socket,
        config_tx,
        None,
        DEFAULT_HELLO_HANDSHAKE_TIMEOUT,
    )
    .await
}

async fn run_bridge_stream_inner<R, W>(
    read_half: R,
    write_half: W,
    legacy_socket: PathBuf,
    config_tx: tokio::sync::broadcast::Sender<ServerFrame>,
    upgrade_controller: Option<std::sync::Arc<BridgeUpgradeController>>,
    hello_timeout: std::time::Duration,
) -> Result<()>
where
    R: tokio::io::AsyncRead + Unpin,
    W: tokio::io::AsyncWrite + Unpin,
{
    let mut config_rx = config_tx.subscribe();
    let mut reader = BufReader::new(read_half);
    let mut write_half = BufWriter::new(write_half);
    let mut line = String::new();
    let mut pending = timing::Pending::default();

    // 1. Handshake: first frame must be hello with a compatible version within
    //    the bounded handshake timeout (`SEC-7`).
    match tokio::time::timeout(hello_timeout, read_frame(&mut reader, &mut line)).await {
        Ok(Ok(0)) => return Ok(()),
        Ok(Ok(_)) => {}
        Ok(Err(error)) => return Err(error.into()),
        Err(_) => {
            let frame = ServerFrame::event(ApiEvent::Error {
                code: ErrorCode::InvalidRequest,
                message: "hello handshake timed out".into(),
                detail_code: None,
                model_code: None,
                request_url: None,
                retry_after_secs: None,
                notice: None,
            });
            let _ = tokio::time::timeout(
                std::time::Duration::from_millis(200),
                write_json_line(&mut write_half, &frame),
            )
            .await;
            return Ok(());
        }
    }
    // A malformed first frame used to abort the task, closing the connection
    // with no reply at all: the client saw only an EOF and could not tell a
    // protocol mistake from a crashed bridge. Say what was wrong, then close.
    let hello: Value = match serde_json::from_str(line.trim()) {
        Ok(value) => value,
        Err(error) => {
            let frame = ServerFrame::event(ApiEvent::Error {
                code: ErrorCode::InvalidRequest,
                message: format!("first frame must be a JSON `hello`: {error}"),
                detail_code: None,
                model_code: None,
                request_url: None,
                retry_after_secs: None,
                notice: None,
            });
            write_json_line(&mut write_half, &frame).await?;
            return Ok(());
        }
    };
    let reply_to = hello["id"].as_u64().unwrap_or(0);
    let client_name = hello["client"].as_str().unwrap_or_default();
    let compatible = hello["req"] == "hello"
        && hello["min_version"].as_u64().unwrap_or(0) <= u64::from(API_VERSION_MAJOR)
        && hello["max_version"].as_u64().unwrap_or(0) >= u64::from(API_VERSION_MAJOR);
    if !compatible {
        let frame = ServerFrame::reply(
            reply_to,
            ApiEvent::Error {
                code: ErrorCode::UnsupportedVersion,
                message: format!(
                    "bridge speaks API v{API_VERSION_MAJOR}; this client asked for v{}..=v{}",
                    hello["min_version"].as_u64().unwrap_or(0),
                    hello["max_version"].as_u64().unwrap_or(0),
                ),
                detail_code: None,
                model_code: None,
                request_url: None,
                retry_after_secs: None,
                notice: None,
            },
        );
        write_json_line(&mut write_half, &frame).await?;
        return Ok(());
    }
    // Strict `Hello.product` validation (`SEC-8`): reject any malformed
    // non-empty product identifier instead of silently accepting or forwarding.
    let requested_product = match hello.get("product") {
        None | Some(Value::Null) => None,
        Some(Value::String(raw)) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                None
            } else if let Some(parsed) = rayucode_base::product::Product::parse(trimmed) {
                Some(parsed)
            } else {
                let frame = ServerFrame::reply(
                    reply_to,
                    ApiEvent::Error {
                        code: ErrorCode::InvalidRequest,
                        message: format!(
                            "invalid hello product `{trimmed}`; expected one of cli, desktop, vscode"
                        ),
                        detail_code: None,
                        model_code: None,
                        request_url: None,
                        retry_after_secs: None,
                        notice: None,
                    },
                );
                write_json_line(&mut write_half, &frame).await?;
                return Ok(());
            }
        }
        Some(_) => {
            let frame = ServerFrame::reply(
                reply_to,
                ApiEvent::Error {
                    code: ErrorCode::InvalidRequest,
                    message: "hello `product` must be a string".into(),
                    detail_code: None,
                    model_code: None,
                    request_url: None,
                    retry_after_secs: None,
                    notice: None,
                },
            );
            write_json_line(&mut write_half, &frame).await?;
            return Ok(());
        }
    };
    let hello_at = std::time::Instant::now();
    // Do not claim a usable connection before the native daemon is reachable.
    let legacy = Stream::connect(&legacy_socket)
        .await
        .with_context(|| format!("connect legacy socket {}", legacy_socket.display()))?;
    let daemon_connected = hello_at.elapsed();
    let daemon_caps = daemon_capabilities_for_hello(&legacy_socket).await;
    let process_product = rayucode_base::product::Product::current();
    if daemon_caps.is_none()
        && upgrade_controller.is_some()
        && requested_product.is_some_and(|product| product != process_product)
    {
        // A failed probe is inconclusive. Advertising the process product here
        // would send a reconnecting GUI to its legacy isolated daemon.
        let frame = ServerFrame::reply(
            reply_to,
            ApiEvent::Error {
                code: ErrorCode::Busy,
                message:
                    "The Rayu daemon did not answer its capability probe. Retry the connection."
                        .into(),
                detail_code: None,
                model_code: None,
                request_url: None,
                retry_after_secs: None,
                notice: None,
            },
        );
        write_json_line(&mut write_half, &frame).await?;
        return Ok(());
    }
    let daemon_caps = daemon_caps.unwrap_or_default();
    timing::log(&format!(
        "hello client={client_name} first_frame={:.1}ms daemon_connect={:.1}ms daemon_caps={:.1}ms",
        timing::ms(pending.connection_age() - hello_at.elapsed()),
        timing::ms(daemon_connected),
        timing::ms(hello_at.elapsed() - daemon_connected),
    ));
    let user_connections_supported = daemon_caps.iter().any(|cap| cap == "session_connections");
    let runtime_commands_supported = daemon_caps.iter().any(|cap| cap == "runtime_commands");
    let global_runtime_commands_supported = daemon_caps
        .iter()
        .any(|cap| cap == "global_runtime_commands");
    let exact_session_fork_supported = daemon_caps.iter().any(|cap| cap == "exact_session_fork");
    let session_tools_supported = daemon_caps.iter().any(|cap| cap == "session_tools");
    let user_questions_supported = daemon_caps
        .iter()
        .any(|cap| cap == rayucode_harness_api::QUESTION_CAPABILITY);
    let soft_interrupt_ids_supported = daemon_caps.iter().any(|cap| cap == "soft_interrupt_ids");
    let telegram_remote_supported = daemon_caps.iter().any(|cap| cap == "telegram_remote");
    let persistent_control_stream_supported = daemon_caps
        .iter()
        .any(|cap| cap == rayucode_harness_api::PERSISTENT_CONTROL_STREAM_CAPABILITY);
    let history_pagination_supported = daemon_caps
        .iter()
        .any(|cap| cap == rayucode_harness_api::HISTORY_PAGINATION_CAPABILITY);
    let shared_daemon_supported = daemon_caps
        .iter()
        .any(|cap| cap == rayucode_harness_api::SHARED_DAEMON_CAPABILITY);
    let multi_product_supported = daemon_caps
        .iter()
        .any(|cap| cap == rayucode_harness_api::MULTI_PRODUCT_SESSIONS_CAPABILITY);
    let subagent_default_supported = daemon_caps
        .iter()
        .any(|cap| cap == rayucode_harness_api::SUBAGENT_DEFAULT_CAPABILITY);
    let project_init_supported = daemon_caps
        .iter()
        .any(|cap| cap == rayucode_harness_api::PROJECT_INIT_CAPABILITY);
    let effective_product = if shared_daemon_supported {
        requested_product.unwrap_or(process_product)
    } else {
        process_product
    };
    let upgrade_runtime_supported = upgrade_controller.is_some() && shared_daemon_supported;
    let model_route_presentation = rayucode_harness_api::MODEL_ROUTE_PRESENTATION_CAPABILITY;
    let hello_ok = ServerFrame::reply(
        reply_to,
        ApiEvent::HelloOk {
            version: API_VERSION_MAJOR,
            server: format!("rayu-harness-api-bridge/{}", rayucode_build_meta::semver()),
            capabilities: [
                "sessions",
                "streaming",
                "text_framing",
                "turn_stop_reasons",
                "side_panel",
                "persisted_session_discovery",
                "runtime_info",
                "api_key_provisioning",
                "auth_changed_notification",
                "usage_invalidation",
                "session_archive",
                "session_retention",
                "session_files",
                "file_changes",
                "session_fork",
                "todo_state",
                "permissions",
                "permission_modes",
                "external_sessions",
                "external_sessions_antigravity",
                rayucode_harness_api::CAPABILITIES_CAPABILITY,
                rayucode_harness_api::CONFIG_CAPABILITY,
                rayucode_harness_api::FRAME_FIDELITY_CAPABILITY,
                rayucode_harness_api::PRODUCT_ISOLATION_CAPABILITY,
                rayucode_harness_api::MODEL_ACCESS_GOVERNANCE_CAPABILITY,
            ]
            .into_iter()
            .map(str::to_string)
            .chain(std::iter::once(rayucode_harness_api::product_capability(
                effective_product.as_str(),
            )))
            .chain(user_connections_supported.then(|| "session_connections".to_string()))
            .chain(global_runtime_commands_supported.then(|| "global_runtime_commands".to_string()))
            .chain(exact_session_fork_supported.then(|| "exact_session_fork".to_string()))
            .chain(
                daemon_caps
                    .iter()
                    .any(|cap| cap == model_route_presentation)
                    .then(|| model_route_presentation.to_string()),
            )
            .chain(
                [
                    "runtime_commands",
                    "background_tasks",
                    "swarm_control",
                    "swarm_mutations_v1",
                    "swarm_live_events",
                    "overnight_v1",
                    "schedules_cron_v1",
                    "skills_install_v1",
                    "mcp_control",
                    "telegram_control",
                    "config_features",
                    "doctor",
                ]
                .into_iter()
                .filter(|_| runtime_commands_supported)
                .map(str::to_string),
            )
            .chain(telegram_remote_supported.then(|| "telegram_remote".to_string()))
            .chain(session_tools_supported.then(|| "session_tools".to_string()))
            .chain(
                user_questions_supported
                    .then(|| rayucode_harness_api::QUESTION_CAPABILITY.to_string()),
            )
            .chain(
                ["soft_interrupt_ids", "background_tool_result"]
                    .into_iter()
                    .filter(|_| soft_interrupt_ids_supported)
                    .map(str::to_string),
            )
            .chain(
                persistent_control_stream_supported.then(|| {
                    rayucode_harness_api::PERSISTENT_CONTROL_STREAM_CAPABILITY.to_string()
                }),
            )
            .chain(
                history_pagination_supported
                    .then(|| rayucode_harness_api::HISTORY_PAGINATION_CAPABILITY.to_string()),
            )
            .chain(
                shared_daemon_supported
                    .then(|| rayucode_harness_api::SHARED_DAEMON_CAPABILITY.to_string()),
            )
            .chain(
                multi_product_supported
                    .then(|| rayucode_harness_api::MULTI_PRODUCT_SESSIONS_CAPABILITY.to_string()),
            )
            .chain(
                upgrade_runtime_supported
                    .then(|| rayucode_harness_api::UPGRADE_RUNTIME_CAPABILITY.to_string()),
            )
            .chain(
                subagent_default_supported
                    .then(|| rayucode_harness_api::SUBAGENT_DEFAULT_CAPABILITY.to_string()),
            )
            .chain(
                project_init_supported
                    .then(|| rayucode_harness_api::PROJECT_INIT_CAPABILITY.to_string()),
            )
            .collect(),
        },
    );
    write_json_line(&mut write_half, &hello_ok).await?;

    // 2. Dial the legacy daemon for this client and decouple both socket write
    //    halves onto dedicated bounded queues so bidirectional traffic can
    //    never deadlock on full Unix socket buffers.
    const BRIDGE_OUTBOUND_QUEUE_CAPACITY: usize = 256;
    const BRIDGE_SOCKET_WRITE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);

    let (legacy_read, mut legacy_write) = legacy.into_split();
    let mut legacy_reader = BufReader::new(legacy_read);
    let (legacy_tx, mut legacy_rx) =
        tokio::sync::mpsc::channel::<Vec<u8>>(BRIDGE_OUTBOUND_QUEUE_CAPACITY);
    let (client_tx, mut client_rx) =
        tokio::sync::mpsc::channel::<Vec<u8>>(BRIDGE_OUTBOUND_QUEUE_CAPACITY);

    let legacy_writer_handle = tokio::spawn(async move {
        let mut legacy_writer = BufWriter::new(&mut legacy_write);
        while let Some(chunk) = legacy_rx.recv().await {
            let mut batch = chunk;
            while let Ok(more) = legacy_rx.try_recv() {
                batch.extend_from_slice(&more);
                if batch.len() >= 256 * 1024 {
                    break;
                }
            }
            let write_res = tokio::time::timeout(BRIDGE_SOCKET_WRITE_TIMEOUT, async {
                legacy_writer.write_all(&batch).await?;
                legacy_writer.flush().await
            })
            .await;
            match write_res {
                Ok(Ok(())) => {}
                Ok(Err(err)) => return Err(anyhow::Error::from(err)),
                Err(_) => {
                    return Err(anyhow::anyhow!(
                        "legacy daemon socket write timed out after {}s",
                        BRIDGE_SOCKET_WRITE_TIMEOUT.as_secs()
                    ));
                }
            }
        }
        Ok::<(), anyhow::Error>(())
    });

    let mut state = translate::BridgeState::with_crash_on_disconnect(
        client_name.starts_with("rayucode-desktop-"),
    );
    state.client_product = shared_daemon_supported.then_some(effective_product);
    state.session_tools_supported = session_tools_supported;
    state.supports_user_response = hello["supports_user_response"].as_bool().unwrap_or(false);
    state.supports_user_questions =
        user_questions_supported && hello["supports_user_questions"] == true;
    state.supports_permissions = hello["supports_permissions"].as_bool().unwrap_or(false);
    state.client_name = Some(client_name.to_string()).filter(|n| !n.is_empty());
    state.runtime_commands_supported = runtime_commands_supported;
    state.global_runtime_commands_supported = global_runtime_commands_supported;
    state.exact_session_fork_supported = exact_session_fork_supported;
    state.soft_interrupt_ids_supported = soft_interrupt_ids_supported;
    state.history_pagination_supported = history_pagination_supported;

    let client_writer = async move {
        while let Some(chunk) = client_rx.recv().await {
            let mut batch = chunk;
            while let Ok(more) = client_rx.try_recv() {
                batch.extend_from_slice(&more);
                if batch.len() >= 256 * 1024 {
                    break;
                }
            }
            let write_res = tokio::time::timeout(BRIDGE_SOCKET_WRITE_TIMEOUT, async {
                write_half.write_all(&batch).await?;
                write_half.flush().await
            })
            .await;
            match write_res {
                Ok(Ok(())) => {}
                Ok(Err(err)) => return Err(anyhow::Error::from(err)),
                Err(_) => {
                    timing::log(&format!(
                        "disconnecting stalled api-bridge client after {}s write timeout",
                        BRIDGE_SOCKET_WRITE_TIMEOUT.as_secs()
                    ));
                    return Err(anyhow::anyhow!(
                        "api-bridge client socket write timed out after {}s",
                        BRIDGE_SOCKET_WRITE_TIMEOUT.as_secs()
                    ));
                }
            }
        }
        Ok::<(), anyhow::Error>(())
    };

    // 3. Pump both directions fairly while writer tasks drain sockets
    //    concurrently so neither direction can starve or deadlock the other.
    let pump = async move {
        let mut api_frame = Vec::new();
        let mut legacy_frame = Vec::new();
        let enqueue_client =
            |tx: &tokio::sync::mpsc::Sender<Vec<u8>>, bytes: Vec<u8>| -> Result<bool> {
                if bytes.is_empty() {
                    return Ok(true);
                }
                match tx.try_send(bytes) {
                    Ok(()) => Ok(true),
                    // Client writer exited (peer closed or write timed out): treat as clean disconnect.
                    Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => Ok(false),
                    Err(tokio::sync::mpsc::error::TrySendError::Full(_)) => {
                        Err(anyhow::anyhow!("api-bridge client outbound queue full"))
                    }
                }
            };
        let enqueue_legacy =
            |tx: &tokio::sync::mpsc::Sender<Vec<u8>>, bytes: Vec<u8>| -> Result<()> {
                if bytes.is_empty() {
                    return Ok(());
                }
                match tx.try_send(bytes) {
                    Ok(()) => Ok(()),
                    Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => {
                        Err(anyhow::anyhow!("legacy daemon writer closed"))
                    }
                    Err(tokio::sync::mpsc::error::TrySendError::Full(_)) => {
                        Err(anyhow::anyhow!("legacy daemon outbound queue full"))
                    }
                }
            };
        loop {
            let can_read_legacy = client_tx.capacity() > 0;
            let can_read_api = can_read_legacy && legacy_tx.capacity() > 0;
            tokio::select! {
                _ = client_tx.closed() => {
                    return Ok::<(), anyhow::Error>(());
                }
                _ = legacy_tx.closed() => {
                    let frame = ServerFrame::event(ApiEvent::Error {
                        code: ErrorCode::Internal,
                        message: "daemon connection closed".into(),
                        detail_code: None,
                        model_code: None,
                        request_url: None,
                        retry_after_secs: None,
                        notice: None,
                    });
                    if let Ok(bytes) = encode_json_line(&frame) {
                        let _ = tokio::time::timeout(
                            std::time::Duration::from_secs(2),
                            client_tx.send(bytes),
                        )
                        .await;
                    }
                    return Ok(());
                }
                res = tokio::time::timeout(BRIDGE_SOCKET_WRITE_TIMEOUT, client_tx.reserve()), if !can_read_legacy => {
                    match res {
                        Ok(Ok(_permit)) => continue,
                        Ok(Err(_)) => return Ok(()),
                        Err(_) => {
                            timing::log(&format!(
                                "disconnecting stalled api-bridge client: outbound queue stayed full for {}s",
                                BRIDGE_SOCKET_WRITE_TIMEOUT.as_secs()
                            ));
                            return Ok(());
                        }
                    }
                }
                res = legacy_tx.reserve(), if !can_read_api && can_read_legacy => {
                    if res.is_err() {
                        return Ok(());
                    }
                    continue;
                }
                n = read_frame_bytes(&mut reader, &mut api_frame), if can_read_api => {
                    let n = match n {
                        Ok(n) => n,
                        // An oversized frame is unrecoverable: the stream is now
                        // mid-frame with no way to resynchronise. Report and close.
                        Err(error) => {
                            let frame = ServerFrame::event(ApiEvent::Error {
                                code: ErrorCode::InvalidRequest,
                                message: error.to_string(),
                                detail_code: None,
                                model_code: None,
                                request_url: None,
                                retry_after_secs: None,
                                notice: None,
                            });
                            let bytes = encode_json_line(&frame)?;
                            let _ = tokio::time::timeout(
                                std::time::Duration::from_secs(2),
                                client_tx.send(bytes),
                            )
                            .await;
                            return Ok(());
                        }
                    };
                    if n == 0 {
                        return Ok(());
                    }
                    if api_frame.iter().all(u8::is_ascii_whitespace) {
                        api_frame.clear();
                        continue;
                    }
                    let parsed = serde_json::from_slice(&api_frame);
                    api_frame.clear();
                    release_large_frame(&mut api_frame);
                    let received = std::time::Instant::now();
                    let request: Value = match parsed {
                        Ok(value) => value,
                        Err(error) => {
                            // No `reply_to`: the id lived in the frame that failed
                            // to parse, so there is nothing to correlate against.
                            let frame = ServerFrame::event(ApiEvent::Error {
                                code: ErrorCode::InvalidRequest,
                                message: error.to_string(),
                                detail_code: None,
                                model_code: None,
                                request_url: None,
                                retry_after_secs: None,
                                notice: None,
                            });
                            if !enqueue_client(&client_tx, encode_json_line(&frame)?)? {
                                return Ok(());
                            }
                            continue;
                        }
                    };
                    // The initial bounded probe may have timed out while the daemon
                    // was busy. A missing advertised capability is only a snapshot,
                    // not a permanent rejection. Recheck on a disposable connection
                    // before dispatch, without reattaching or replaying anything on
                    // the live session stream.
                    if (request["req"] == "runtime_command" && !state.runtime_commands_supported)
                        || (request["req"] == "global_runtime_command"
                            && !state.global_runtime_commands_supported)
                    {
                        match daemon_capabilities(&legacy_socket).await {
                            Some(capabilities) => {
                                state.runtime_commands_supported =
                                    capabilities.iter().any(|cap| cap == "runtime_commands");
                                state.global_runtime_commands_supported = capabilities
                                    .iter()
                                    .any(|cap| cap == "global_runtime_commands");
                            }
                            None => {
                                let frame = ServerFrame::reply(
                                    request["id"].as_u64().unwrap_or(0),
                                    ApiEvent::Error {
                                        code: ErrorCode::Internal,
                                        message: "Could not verify runtime command support because the daemon capability probe failed. Retry the command once the runtime is responsive. The command was not executed.".into(),
                                        detail_code: None,
                                        model_code: None,
                                        request_url: None,
                                        retry_after_secs: None,
                                        notice: None,
                                    },
                                );
                                if !enqueue_client(&client_tx, encode_json_line(&frame)?)? {
                                    return Ok(());
                                }
                                continue;
                            }
                        }
                    }
                    if matches!(
                        request["req"].as_str(),
                        Some("list_external_projects" | "import_external_sessions")
                    ) {
                        let api_id = request["id"].as_u64().unwrap_or(0);
                        let req_name = request["req"].as_str().unwrap_or("?").to_string();
                        let req_clone = request.clone();
                        let translate_started = std::time::Instant::now();
                        let reply_frame = tokio::task::spawn_blocking(move || {
                            if req_clone["req"] == "list_external_projects" {
                                translate::list_external_projects_reply(api_id, &req_clone)
                            } else {
                                let reply =
                                    translate::import_external_sessions_reply(api_id, &req_clone);
                                invalidate_external_sessions_cache();
                                reply
                            }
                        })
                        .await
                        .unwrap_or_else(|err| {
                            ServerFrame::reply(
                                api_id,
                                ApiEvent::Error {
                                    code: ErrorCode::Internal,
                                    message: format!("external session task failed: {err}"),
                                    detail_code: None,
                                    model_code: None,
                                    request_url: None,
                                    retry_after_secs: None,
                                    notice: None,
                                },
                            )
                        });
                        if let Some(id) = request["id"].as_u64() {
                            pending.begin(id, &req_name, received, translate_started.elapsed());
                        }
                        drop(request);
                        let bytes = encode_frames_timed(&[reply_frame], &mut pending, "bridge")?;
                        if !enqueue_client(&client_tx, bytes)? {
                            return Ok(());
                        }
                        allocator::trim();
                        continue;
                    }
                    if request["req"] == "upgrade_runtime" {
                        let api_id = request["id"].as_u64().unwrap_or(0);
                        let (reply_frame, trigger_self_upgrade) = handle_upgrade_runtime_request(
                            api_id,
                            &request,
                            &legacy_socket,
                            upgrade_controller.as_ref(),
                            shared_daemon_supported,
                        )
                        .await;
                        let bytes = encode_frames_timed(&[reply_frame], &mut pending, "bridge")?;
                        if !enqueue_client(&client_tx, bytes)? {
                            return Ok(());
                        }
                        if let (Some(verified), Some(controller)) =
                            (trigger_self_upgrade, upgrade_controller.as_ref())
                        {
                            let _ = controller.upgrade_tx.try_send(verified);
                        }
                        continue;
                    }
                    if request["req"] == "list_sessions" {
                        let force_refresh = request["force_refresh"].as_bool().unwrap_or(false);
                        let presence = if user_connections_supported {
                            daemon_user_connections_cached(&legacy_socket, force_refresh).await
                        } else {
                            DaemonPresenceSnapshot::default()
                        };
                        state.user_connected_sessions = presence.ids;
                        state.session_active_products = presence.active_products;
                        if request["include_external"].as_bool().unwrap_or(false) {
                            let scan_limit = request["limit"]
                                .as_u64()
                                .map(|limit| limit as usize)
                                .unwrap_or(rayucode_base::import::discovery::DEFAULT_EXTERNAL_SCAN_LIMIT);
                            let sources: Option<Vec<String>> = request
                                .get("sources")
                                .and_then(|v| serde_json::from_value(v.clone()).ok());
                            let sources = rayucode_base::import::discovery::api_default_source_filter(
                                sources.as_deref(),
                            );
                            let scanned =
                                list_external_sessions_cached(scan_limit, sources, force_refresh).await;
                            state.prefetched_external_sessions = Some(scanned);
                        } else {
                            state.prefetched_external_sessions = None;
                        }
                    }
                    let unattached_lightweight_control = !state.is_attached()
                        && !persistent_control_stream_supported
                        && matches!(
                            request["req"].as_str(),
                            Some(
                                "global_runtime_command"
                                    | "notify_auth_changed"
                                    | "invalidate_usage"
                                    | "set_api_key"
                                    | "clear_api_key"
                                    | "applet_action"
                                    | "close_applet"
                            )
                        );
                    // Translation may inspect persisted session/archive files. Tell
                    // Tokio before entering that synchronous region so it can keep
                    // the accept loop and fresh-client handshakes scheduled.
                    let translate_started = std::time::Instant::now();
                    let outbound = tokio::task::block_in_place(|| {
                        state.api_request_to_legacy(&request)
                    });
                    let api_req_id = request["id"].as_u64();
                    if let Some(id) = api_req_id {
                        pending.begin(
                            id,
                            request["req"].as_str().unwrap_or("?"),
                            received,
                            translate_started.elapsed(),
                        );
                    }
                    let heavy = allocator::request_is_heavy(&request);
                    drop(request);
                    let mut legacy_batch = Vec::new();
                    let mut client_batch = Vec::new();
                    for out in outbound {
                        match out {
                            translate::Outbound::Legacy(value) if unattached_lightweight_control => {
                                // Unattached legacy sockets execute one-shot lightweight control
                                // requests and immediately close (EOF). Send them on a disposable
                                // socket so the persistent control connection never drops with
                                // "daemon connection closed".
                                let frames = send_unattached_lightweight_control(
                                    &legacy_socket,
                                    &value,
                                    &mut state,
                                    api_req_id,
                                )
                                .await;
                                client_batch.extend_from_slice(&encode_frames_timed(
                                    &frames,
                                    &mut pending,
                                    "bridge",
                                )?);
                            }
                            translate::Outbound::Legacy(value) => {
                                legacy_batch.extend_from_slice(&encode_json_line(&value)?);
                            }
                            translate::Outbound::Reply(frame) => {
                                client_batch.extend_from_slice(&encode_frames_timed(
                                    &[frame],
                                    &mut pending,
                                    "bridge",
                                )?);
                            }
                            translate::Outbound::Broadcast(frame) => {
                                let _ = config_tx.send(frame);
                            }
                        }
                    }
                    enqueue_legacy(&legacy_tx, legacy_batch)?;
                    if !enqueue_client(&client_tx, client_batch)? {
                        return Ok(());
                    }
                    if heavy {
                        allocator::trim();
                    }
                }
                broadcast = config_rx.recv(), if can_read_legacy => {
                    if let Ok(frame) = broadcast {
                        let bytes = encode_frames_timed(&[frame], &mut pending, "bridge")?;
                        if !enqueue_client(&client_tx, bytes)? {
                            return Ok(());
                        }
                    }
                }
                n = read_frame_bytes(&mut legacy_reader, &mut legacy_frame), if can_read_legacy => {
                    let n = match n {
                        Ok(n) => n,
                        Err(error) => {
                            let frame = ServerFrame::event(ApiEvent::Error {
                                code: ErrorCode::Internal,
                                message: format!("daemon stream read error: {error}"),
                                detail_code: None,
                                model_code: None,
                                request_url: None,
                                retry_after_secs: None,
                                notice: None,
                            });
                            if let Ok(bytes) = encode_json_line(&frame) {
                                let _ = tokio::time::timeout(
                                    std::time::Duration::from_secs(2),
                                    client_tx.send(bytes),
                                )
                                .await;
                            }
                            return Err(error.into());
                        }
                    };
                    if n == 0 {
                        let frame = ServerFrame::event(ApiEvent::Error {
                            code: ErrorCode::Internal,
                            message: "daemon connection closed".into(),
                            detail_code: None,
                            model_code: None,
                            request_url: None,
                            retry_after_secs: None,
                            notice: None,
                        });
                        let bytes = encode_json_line(&frame)?;
                        let _ = tokio::time::timeout(
                            std::time::Duration::from_secs(2),
                            client_tx.send(bytes),
                        )
                        .await;
                        return Ok(());
                    }
                    if legacy_frame.iter().all(u8::is_ascii_whitespace) {
                        legacy_frame.clear();
                        continue;
                    }
                    let parsed = serde_json::from_slice(&legacy_frame);
                    let large = legacy_frame.capacity() > LARGE_FRAME_BYTES;
                    legacy_frame.clear();
                    let mut event: Value = match parsed {
                        Ok(value) => value,
                        Err(_) => {
                            release_large_frame(&mut legacy_frame);
                            continue;
                        }
                    };
                    // Only a few replies read persisted session files. Streaming
                    // deltas are pure translation, and routing each one through
                    // block_in_place handed the worker core to a fresh blocking
                    // thread per event: a busy session grew the bridge to 69 idle
                    // threads, each pinning its own allocator arena.
                    let translate_started = std::time::Instant::now();
                    let frames = if translate::legacy_event_may_block(&event) {
                        tokio::task::block_in_place(|| state.legacy_event_to_api_mut(&mut event))
                    } else {
                        state.legacy_event_to_api_mut(&mut event)
                    };
                    let translated = translate_started.elapsed();
                    if translated > timing::SLOW_TRANSLATE {
                        timing::log(&format!(
                            "slow_event {} translate={:.1}ms",
                            event["type"].as_str().unwrap_or("?"),
                            timing::ms(translated),
                        ));
                    }
                    drop(event);
                    let bytes = encode_frames_timed(&frames, &mut pending, "daemon")?;
                    if !enqueue_client(&client_tx, bytes)? {
                        return Ok(());
                    }
                    if large {
                        release_large_frame(&mut legacy_frame);
                    }
                }
            }
        }
    };

    let (pump_res, client_write_res) = tokio::join!(pump, client_writer);
    legacy_writer_handle.abort();
    pump_res?;
    if let Err(err) = client_write_res {
        // Ignore routine broken-pipe disconnects once the reader closed cleanly;
        // surface write failures only when the error is unexpected.
        let io_closed = err.downcast_ref::<std::io::Error>().is_some_and(|e| {
            matches!(
                e.kind(),
                std::io::ErrorKind::BrokenPipe
                    | std::io::ErrorKind::ConnectionReset
                    | std::io::ErrorKind::UnexpectedEof
            )
        });
        if !io_closed {
            timing::log(&format!("client writer exited: {err:#}"));
        }
    }
    Ok(())
}

async fn send_unattached_lightweight_control(
    legacy_socket: &std::path::Path,
    legacy_request: &Value,
    state: &mut translate::BridgeState,
    api_req_id: Option<u64>,
) -> Vec<ServerFrame> {
    let connect_result = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        Stream::connect(legacy_socket),
    )
    .await;
    let stream = match connect_result {
        Ok(Ok(stream)) => stream,
        Ok(Err(err)) => {
            return vec![ServerFrame::reply(
                api_req_id.unwrap_or(0),
                ApiEvent::Error {
                    code: ErrorCode::Internal,
                    message: format!("failed to connect legacy socket for control request: {err}"),
                    detail_code: None,
                    model_code: None,
                    request_url: None,
                    retry_after_secs: None,
                    notice: None,
                },
            )];
        }
        Err(_) => {
            return vec![ServerFrame::reply(
                api_req_id.unwrap_or(0),
                ApiEvent::Error {
                    code: ErrorCode::Internal,
                    message: "timed out connecting legacy socket for control request".into(),
                    detail_code: None,
                    model_code: None,
                    request_url: None,
                    retry_after_secs: None,
                    notice: None,
                },
            )];
        }
    };

    let (read_half, mut write_half) = stream.into_split();
    if let Err(err) = write_json_line(&mut write_half, legacy_request).await {
        return vec![ServerFrame::reply(
            api_req_id.unwrap_or(0),
            ApiEvent::Error {
                code: ErrorCode::Internal,
                message: format!("failed to write control request: {err}"),
                detail_code: None,
                model_code: None,
                request_url: None,
                retry_after_secs: None,
                notice: None,
            },
        )];
    }

    let mut reader = BufReader::new(read_half);
    let mut line = String::new();
    let timeout_secs = if legacy_request["type"] == "global_runtime_command" {
        30
    } else {
        5
    };
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(timeout_secs);
    loop {
        line.clear();
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            break;
        }
        match tokio::time::timeout(remaining, read_frame(&mut reader, &mut line)).await {
            Ok(Ok(0)) => break,
            Ok(Ok(_)) => {
                if line.trim().is_empty() {
                    continue;
                }
                if let Ok(mut event) = serde_json::from_str::<Value>(line.trim()) {
                    let frames = state.legacy_event_to_api_mut(&mut event);
                    if !frames.is_empty() {
                        return frames;
                    }
                }
            }
            Ok(Err(_)) | Err(_) => break,
        }
    }

    vec![ServerFrame::reply(
        api_req_id.unwrap_or(0),
        ApiEvent::Error {
            code: ErrorCode::Internal,
            message: "daemon closed control socket before replying".into(),
            detail_code: None,
            model_code: None,
            request_url: None,
            retry_after_secs: None,
            notice: None,
        },
    )]
}

/// Serialize a JSON value as a single newline-delimited frame buffer.
fn encode_json_line<T: ?Sized + serde::Serialize>(value: &T) -> Result<Vec<u8>> {
    let mut line = serde_json::to_vec(value)?;
    line.push(b'\n');
    Ok(line)
}

/// Serialize a batch of frames into one byte buffer while recording request timings.
fn encode_frames_timed(
    frames: &[ServerFrame],
    pending: &mut timing::Pending,
    source: &str,
) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    for frame in frames {
        let mut line = serde_json::to_string(frame)?;
        line.push('\n');
        if let Some(reply_to) = frame.reply_to {
            let event = line
                .split_once("\"ev\":\"")
                .and_then(|(_, rest)| rest.split('"').next())
                .unwrap_or("");
            pending.finish(reply_to, event, line.len(), source);
        }
        out.extend_from_slice(line.as_bytes());
    }
    Ok(out)
}

async fn write_json_line<W, T>(writer: &mut W, value: &T) -> Result<()>
where
    W: AsyncWriteExt + Unpin,
    T: ?Sized + serde::Serialize,
{
    let mut line = serde_json::to_string(value)?;
    line.push('\n');
    writer.write_all(line.as_bytes()).await?;
    writer.flush().await?;
    Ok(())
}

#[cfg(all(test, unix))]
mod runtime_command_compat_tests;

#[cfg(all(test, unix))]
mod public_acceptance_tests;

#[cfg(test)]
#[path = "framing_tests.rs"]
mod framing_tests;

#[cfg(all(test, unix))]
mod single_instance_tests {
    /// Two bridges must never both own the API socket.
    ///
    /// They used to: `run_bridge` unlinked whatever socket file was there and
    /// bound its own, so every on-demand spawn silently evicted the live
    /// bridge and its clients reported "harness API stream closed".
    #[test]
    fn a_second_bridge_cannot_take_the_socket() {
        let dir = std::env::temp_dir().join(format!("rayu-bridge-lock-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let socket = dir.join("rayu-api.sock");

        let first = super::single_instance_lock(&socket).unwrap();
        assert!(first.is_some(), "the first bridge must take the lock");
        assert_eq!(
            super::read_lock_pid(&socket),
            Some(std::process::id()),
            "lock file must record owner PID for orphan-lock diagnostics/recovery"
        );
        assert!(
            super::single_instance_lock(&socket).unwrap().is_none(),
            "a second bridge must be refused while the first is alive"
        );

        // Once the owner is gone the lock is available again, so a crashed
        // bridge never wedges its replacement out.
        drop(first);
        assert!(super::single_instance_lock(&socket).unwrap().is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn bridge_exits_and_releases_lock_when_its_socket_is_unlinked() {
        let dir = std::env::temp_dir().join(format!(
            "rayu-bridge-watchdog-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let api_socket = dir.join("rayu-api.sock");
        let legacy_socket = dir.join("rayu.sock");

        let bridge = tokio::spawn(super::run_bridge_with_watchdog(
            api_socket.clone(),
            legacy_socket.clone(),
            std::time::Duration::from_millis(50),
        ));

        for _ in 0..100 {
            if api_socket.exists() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(api_socket.exists(), "bridge should bind api_socket");

        // While the live bridge owns api_socket, a competing bridge exits Ok(()) cleanly.
        let competing = super::run_bridge_with_watchdog(
            api_socket.clone(),
            legacy_socket.clone(),
            std::time::Duration::from_millis(50),
        )
        .await;
        assert!(
            competing.is_ok(),
            "competing bridge should exit cleanly when live socket is reachable"
        );

        // Unlinking the bound socket triggers the watchdog so the orphaned bridge exits
        // and drops its flock instead of wedging future launches forever.
        std::fs::remove_file(&api_socket).unwrap();
        let res = tokio::time::timeout(std::time::Duration::from_secs(2), bridge)
            .await
            .expect("watchdog should exit promptly when socket is unlinked")
            .expect("bridge task should not panic");
        assert!(res.is_ok());

        // Lock must now be free.
        assert!(super::single_instance_lock(&api_socket).unwrap().is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn second_bridge_reports_error_when_lock_held_with_missing_socket() {
        let dir = std::env::temp_dir().join(format!(
            "rayu-bridge-stale-lock-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let api_socket = dir.join("rayu-api.sock");
        let legacy_socket = dir.join("rayu.sock");

        // Hold lock without creating api_socket (simulates orphaned dead-socket bridge).
        let _held = super::single_instance_lock(&api_socket)
            .unwrap()
            .expect("should acquire lock");
        let err = super::run_bridge_with_watchdog(
            api_socket.clone(),
            legacy_socket,
            std::time::Duration::from_millis(50),
        )
        .await
        .expect_err("must report explicit error when lock is held with missing socket");
        let msg = format!("{err:#}");
        assert!(msg.contains("unreachable"), "unexpected error: {msg}");
        assert!(
            msg.contains(&format!("pid {}", std::process::id())),
            "error should identify lock holder pid: {msg}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(all(test, unix))]
mod socket_permission_tests {
    /// The API socket must never be more permissive than the daemon socket it
    /// fronts.
    ///
    /// This regressed once: `UnixListener::bind` applies the process umask, so
    /// the socket landed at 0755 while the daemon socket it bridges to is
    /// 0600. Every guarantee behind the daemon socket was then reachable by
    /// any local user, including reading transcripts and spending the owner's
    /// provider tokens.
    #[tokio::test]
    async fn the_api_socket_is_owner_only() {
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir().join(format!("rayu-api-perm-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let api_socket = dir.join("api.sock");
        let legacy_socket = dir.join("daemon.sock");

        let bridge_socket = api_socket.clone();
        let handle = tokio::spawn(async move {
            let _ = super::run_bridge(bridge_socket, legacy_socket).await;
        });

        // Wait for the bind, which happens before the accept loop.
        let mut mode = None;
        for _ in 0..100 {
            if let Ok(meta) = std::fs::metadata(&api_socket) {
                mode = Some(meta.permissions().mode() & 0o777);
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        handle.abort();
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(
            mode,
            Some(0o600),
            "API socket must be owner-only (0600); a wider mode exposes every \
             session behind the bridge to other local users"
        );
    }
}

#[cfg(all(test, unix))]
mod fragmented_reply_tests {
    use super::*;
    use serde_json::json;
    use tokio::net::UnixListener;

    #[tokio::test(flavor = "multi_thread")]
    async fn concurrent_history_replies_survive_api_requests_between_fragments() {
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            let path = std::env::temp_dir().join(format!("rayu-fragments-{}-{}.sock", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
            let listener = UnixListener::bind(&path).unwrap();
            let (client, bridge) = tokio::io::duplex(4 * 1024 * 1024);
            let (bridge_read, bridge_write) = tokio::io::split(bridge);
            let task = tokio::spawn(run_bridge_stream(bridge_read, bridge_write, path.clone()));
            let (client_read, mut client_write) = tokio::io::split(client);
            let mut replies = BufReader::new(client_read).lines();
            write_json_line(&mut client_write, &json!({"v":1,"id":1,"req":"hello","min_version":1,"max_version":1})).await.unwrap();
            let (daemon, _) = listener.accept().await.unwrap();
            let (daemon_read, mut daemon_write) = daemon.into_split();
            let mut requests = BufReader::new(daemon_read).lines();
            assert_eq!(serde_json::from_str::<Value>(&replies.next_line().await.unwrap().unwrap()).unwrap()["ev"], "hello_ok");
            write_json_line(&mut client_write, &json!({"v":1,"id":2,"req":"attach_session","session_id":"fragment-session"})).await.unwrap();
            for _ in 0..3 {
                let request: Value = serde_json::from_str(&requests.next_line().await.unwrap().unwrap()).unwrap();
                if request["type"] == "state" {
                    write_json_line(&mut daemon_write, &json!({"type":"state","id":request["id"],"session_id":"fragment-session"})).await.unwrap();
                }
            }
            loop {
                let frame: Value = serde_json::from_str(&replies.next_line().await.unwrap().unwrap()).unwrap();
                if frame["ev"] == "attached" { break; }
            }
            for id in 3..6 {
                write_json_line(&mut client_write, &json!({"v":1,"id":id,"req":"get_history","session_id":"fragment-session"})).await.unwrap();
            }
            let mut history_ids = Vec::new();
            for _ in 0..3 {
                let request: Value = serde_json::from_str(&requests.next_line().await.unwrap().unwrap()).unwrap();
                assert_eq!(request["type"], "get_history");
                history_ids.push(request["id"].clone());
            }
            for (index, id) in history_ids.into_iter().enumerate() {
                // Larger than the socket send buffer, forcing the bridge to
                // consume an unterminated prefix before API activity cancels it.
                let text = "x".repeat(1024 * 1024);
                let prefix = format!("{{\"type\":\"history\",\"id\":{id},\"session_id\":\"fragment-session\",\"messages\":[{{\"role\":\"assistant\",\"content\":\"{text}");
                daemon_write.write_all(prefix.as_bytes()).await.unwrap();
                let ping_id = 20 + index;
                write_json_line(&mut client_write, &json!({"v":1,"id":ping_id,"req":"ping"})).await.unwrap();
                let ping: Value = serde_json::from_str(&requests.next_line().await.unwrap().unwrap()).unwrap();
                assert_eq!(ping["type"], "ping");
                daemon_write.write_all(b"\"}]}\n").await.unwrap();
                write_json_line(&mut daemon_write, &json!({"type":"pong","id":ping["id"]})).await.unwrap();
                let mut history_seen = false;
                let mut pong_seen = false;
                while !history_seen || !pong_seen {
                    let reply: Value = serde_json::from_str(&replies.next_line().await.unwrap().unwrap()).unwrap();
                    if reply["reply_to"] == index + 3 {
                        assert_eq!(reply["ev"], "history");
                        assert_eq!(reply["messages"][0]["content"], text);
                        history_seen = true;
                    }
                    if reply["reply_to"] == ping_id {
                        assert_eq!(reply["ev"], "pong");
                        pong_seen = true;
                    }
                }
            }
            drop(client_write);
            drop(replies);
            task.await.unwrap().unwrap();
            drop(listener);
            std::fs::remove_file(path).unwrap();
        }).await.expect("fragmented history requests must all receive correlated replies");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn unattached_lightweight_control_uses_disposable_socket_and_keeps_bridge_open() {
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            let path = std::env::temp_dir().join(format!(
                "rayu-unattached-ctrl-{}-{}.sock",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            let listener = UnixListener::bind(&path).unwrap();
            let (client, bridge) = tokio::io::duplex(64 * 1024);
            let (bridge_read, bridge_write) = tokio::io::split(bridge);
            let task = tokio::spawn(run_bridge_stream(bridge_read, bridge_write, path.clone()));
            let (client_read, mut client_write) = tokio::io::split(client);
            let mut replies = BufReader::new(client_read).lines();

            // 1. Handshake on primary unattached control connection
            write_json_line(
                &mut client_write,
                &json!({"v":1,"id":1,"req":"hello","min_version":1,"max_version":1}),
            )
            .await
            .unwrap();
            let (primary_daemon, _) = listener.accept().await.unwrap();
            let (primary_read, mut primary_write) = primary_daemon.into_split();
            let mut primary_reqs = BufReader::new(primary_read).lines();
            // Answer the disposable daemon_capabilities probe dialed during hello.
            let (probe_daemon, _) = listener.accept().await.unwrap();
            let (probe_read, mut probe_write) = probe_daemon.into_split();
            let mut probe_reqs = BufReader::new(probe_read).lines();
            let probe_req: Value =
                serde_json::from_str(&probe_reqs.next_line().await.unwrap().unwrap()).unwrap();
            assert_eq!(probe_req["type"], "ping");
            write_json_line(
                &mut probe_write,
                &json!({"type":"pong","id":probe_req["id"],"capabilities":["runtime_commands"]}),
            )
            .await
            .unwrap();
            drop(probe_write);
            drop(probe_reqs);
            assert_eq!(
                serde_json::from_str::<Value>(&replies.next_line().await.unwrap().unwrap())
                    .unwrap()["ev"],
                "hello_ok"
            );

            // 2. Send notify_auth_changed while UNATTACHED. Bridge must route it
            // over a disposable one-shot socket that the daemon closes immediately.
            write_json_line(
                &mut client_write,
                &json!({"v":1,"id":2,"req":"notify_auth_changed","provider":"rayu"}),
            )
            .await
            .unwrap();
            let (oneshot_daemon, _) = listener.accept().await.unwrap();
            let (oneshot_read, mut oneshot_write) = oneshot_daemon.into_split();
            let mut oneshot_reqs = BufReader::new(oneshot_read).lines();
            let ctrl_req: Value =
                serde_json::from_str(&oneshot_reqs.next_line().await.unwrap().unwrap()).unwrap();
            assert_eq!(ctrl_req["type"], "notify_auth_changed");
            write_json_line(
                &mut oneshot_write,
                &json!({"type":"ack","id":ctrl_req["id"]}),
            )
            .await
            .unwrap();
            // Simulate daemon closing the one-shot lightweight control connection immediately
            drop(oneshot_write);
            drop(oneshot_reqs);

            let ctrl_reply: Value =
                serde_json::from_str(&replies.next_line().await.unwrap().unwrap()).unwrap();
            assert_eq!(ctrl_reply["reply_to"], 2);
            assert_eq!(ctrl_reply["ev"], "ok");

            // 3. Primary persistent bridge connection must still be alive: local ping works AND
            // attaching a session still routes over the original persistent primary daemon socket!
            write_json_line(&mut client_write, &json!({"v":1,"id":3,"req":"ping"}))
                .await
                .unwrap();
            let pong_reply: Value =
                serde_json::from_str(&replies.next_line().await.unwrap().unwrap()).unwrap();
            assert_eq!(pong_reply["reply_to"], 3);
            assert_eq!(pong_reply["ev"], "pong");

            write_json_line(
                &mut client_write,
                &json!({"v":1,"id":4,"req":"attach_session","session_id":"s_after_ctrl"}),
            )
            .await
            .unwrap();
            let mut saw_subscribe = false;
            for _ in 0..3 {
                let req: Value =
                    serde_json::from_str(&primary_reqs.next_line().await.unwrap().unwrap())
                        .unwrap();
                if req["type"] == "subscribe" {
                    saw_subscribe = true;
                }
                if req["type"] == "state" {
                    write_json_line(
                        &mut primary_write,
                        &json!({"type":"state","id":req["id"],"session_id":"s_after_ctrl"}),
                    )
                    .await
                    .unwrap();
                }
            }
            assert!(
                saw_subscribe,
                "primary persistent daemon socket should still receive attach_session after disposable control closed"
            );
            loop {
                let frame: Value =
                    serde_json::from_str(&replies.next_line().await.unwrap().unwrap()).unwrap();
                if frame["ev"] == "attached" {
                    assert_eq!(frame["reply_to"], 4);
                    break;
                }
            }

            client_write.shutdown().await.unwrap();
            while let Ok(Some(_)) = replies.next_line().await {}
            drop(client_write);
            drop(replies);
            task.await.unwrap().unwrap();
            drop(listener);
            std::fs::remove_file(path).unwrap();
        })
        .await
        .expect("unattached lightweight control must not close persistent bridge");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn hello_reuses_cached_daemon_capabilities_when_probe_times_out() {
        let path = std::env::temp_dir().join(format!(
            "rayu-caps-cache-{}-{}.sock",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let listener = UnixListener::bind(&path).unwrap();

        // First probe succeeds and populates the per-socket capability cache.
        let server_task = tokio::spawn({
            let listener = listener;
            async move {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut reader = BufReader::new(&mut sock);
                let mut line = String::new();
                reader.read_line(&mut line).await.unwrap();
                write_json_line(
                    reader.get_mut(),
                    &json!({
                        "type": "pong",
                        "id": 0,
                        "capabilities": ["runtime_commands", "global_runtime_commands", "session_tools"]
                    }),
                )
                .await
                .unwrap();
                // Keep the second probe connection silent so it times out.
                let (_stalled_sock, _) = listener.accept().await.unwrap();
                tokio::time::sleep(std::time::Duration::from_secs(3)).await;
            }
        });

        let first = daemon_capabilities(&path).await.expect("first probe");
        assert!(first.iter().any(|c| c == "runtime_commands"));
        assert!(first.iter().any(|c| c == "global_runtime_commands"));

        // Direct probe reports None on timeout while hello reuses the cached snapshot.
        let second = daemon_capabilities_for_hello(&path).await;
        assert_eq!(second, Some(first));

        server_task.abort();
        let _ = std::fs::remove_file(path);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn hello_serves_fresh_cached_capabilities_without_redialing_and_invalidates_on_socket_replace()
     {
        let path = std::env::temp_dir().join(format!(
            "rayu-caps-fast-{}-{}.sock",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let listener = UnixListener::bind(&path).unwrap();
        let accepts = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let accepts_clone = std::sync::Arc::clone(&accepts);
        let server_task = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                accepts_clone.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let mut reader = BufReader::new(&mut sock);
                let mut line = String::new();
                if reader.read_line(&mut line).await.is_err() {
                    continue;
                }
                let _ = write_json_line(
                    reader.get_mut(),
                    &json!({
                        "type": "pong",
                        "id": 0,
                        "capabilities": ["runtime_commands", "persistent_control_stream", "history_pagination"]
                    }),
                )
                .await;
            }
        });

        let first = daemon_capabilities_for_hello(&path).await;
        assert!(
            first
                .as_ref()
                .is_some_and(|caps| caps.iter().any(|c| c == "persistent_control_stream"))
        );
        assert_eq!(accepts.load(std::sync::atomic::Ordering::SeqCst), 1);

        // Fresh cache hit must NOT dial a second connection and must be sub-50ms.
        let t0 = std::time::Instant::now();
        let second = daemon_capabilities_for_hello(&path).await;
        assert_eq!(second, first);
        assert_eq!(
            accepts.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "fresh daemon_capabilities_for_hello must hit cache without redialing"
        );
        assert!(t0.elapsed() < std::time::Duration::from_millis(50));

        // Replacing the socket file simulates a daemon restart with a new inode and
        // must immediately invalidate the cached capabilities.
        server_task.abort();
        let _ = std::fs::remove_file(&path);
        let listener2 = UnixListener::bind(&path).unwrap();
        let server_task2 = tokio::spawn(async move {
            let (mut sock, _) = listener2.accept().await.unwrap();
            let mut reader = BufReader::new(&mut sock);
            let mut line = String::new();
            reader.read_line(&mut line).await.unwrap();
            write_json_line(
                reader.get_mut(),
                &json!({
                    "type": "pong",
                    "id": 0,
                    "capabilities": ["runtime_commands"]
                }),
            )
            .await
            .unwrap();
        });

        let third = daemon_capabilities_for_hello(&path).await;
        assert_eq!(third, Some(vec!["runtime_commands".to_string()]));
        server_task2.await.unwrap();
        let _ = std::fs::remove_file(path);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn unattached_lightweight_control_reuses_persistent_socket_and_pages_history() {
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            let path = std::env::temp_dir().join(format!(
                "rayu-persistent-ctrl-{}-{}.sock",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            let listener = UnixListener::bind(&path).unwrap();
            let (client, bridge) = tokio::io::duplex(64 * 1024);
            let (bridge_read, bridge_write) = tokio::io::split(bridge);
            let task = tokio::spawn(run_bridge_stream(bridge_read, bridge_write, path.clone()));
            let (client_read, mut client_write) = tokio::io::split(client);
            let mut replies = BufReader::new(client_read).lines();

            write_json_line(
                &mut client_write,
                &json!({"v":1,"id":1,"req":"hello","min_version":1,"max_version":1}),
            )
            .await
            .unwrap();
            let (primary_daemon, _) = listener.accept().await.unwrap();
            let (primary_read, mut primary_write) = primary_daemon.into_split();
            let mut primary_reqs = BufReader::new(primary_read).lines();

            // Answer initial capability probe with v1.20 capabilities.
            let (probe_daemon, _) = listener.accept().await.unwrap();
            let (probe_read, mut probe_write) = probe_daemon.into_split();
            let mut probe_reqs = BufReader::new(probe_read).lines();
            let probe_req: Value =
                serde_json::from_str(&probe_reqs.next_line().await.unwrap().unwrap()).unwrap();
            assert_eq!(probe_req["type"], "ping");
            write_json_line(
                &mut probe_write,
                &json!({
                    "type": "pong",
                    "id": probe_req["id"],
                    "capabilities": [
                        "runtime_commands",
                        "global_runtime_commands",
                        "persistent_control_stream",
                        "history_pagination"
                    ]
                }),
            )
            .await
            .unwrap();
            drop(probe_write);
            drop(probe_reqs);

            let hello_ok: Value =
                serde_json::from_str(&replies.next_line().await.unwrap().unwrap()).unwrap();
            assert_eq!(hello_ok["ev"], "hello_ok");
            let caps = hello_ok["capabilities"].as_array().unwrap();
            assert!(caps.iter().any(|c| c == "persistent_control_stream"));
            assert!(caps.iter().any(|c| c == "history_pagination"));

            // Send TWO unattached lightweight control requests: BOTH must flow over the
            // primary persistent socket (ZERO extra listener.accept() calls!).
            for req_id in [2u64, 3u64] {
                write_json_line(
                    &mut client_write,
                    &json!({"v":1,"id":req_id,"req":"global_runtime_command","command":"swarm","args":["status"]}),
                )
                .await
                .unwrap();
                let req: Value =
                    serde_json::from_str(&primary_reqs.next_line().await.unwrap().unwrap()).unwrap();
                assert_eq!(req["type"], "global_runtime_command");
                write_json_line(
                    &mut primary_write,
                    &json!({
                        "type": "runtime_command_result",
                        "id": req["id"],
                        "command": "swarm",
                        "data": {"ok": true},
                        "message": "ok"
                    }),
                )
                .await
                .unwrap();
                let reply: Value =
                    serde_json::from_str(&replies.next_line().await.unwrap().unwrap()).unwrap();
                assert_eq!(reply["reply_to"], req_id);
                assert_eq!(reply["ev"], "runtime_command_result");
            }

            // Attach and issue a paged get_history request -> must translate to get_history_page.
            write_json_line(
                &mut client_write,
                &json!({"v":1,"id":4,"req":"attach_session","session_id":"s_page"}),
            )
            .await
            .unwrap();
            for _ in 0..3 {
                let req: Value =
                    serde_json::from_str(&primary_reqs.next_line().await.unwrap().unwrap()).unwrap();
                if req["type"] == "state" {
                    write_json_line(
                        &mut primary_write,
                        &json!({"type":"state","id":req["id"],"session_id":"s_page"}),
                    )
                    .await
                    .unwrap();
                }
            }
            loop {
                let frame: Value =
                    serde_json::from_str(&replies.next_line().await.unwrap().unwrap()).unwrap();
                if frame["ev"] == "attached" {
                    break;
                }
            }

            write_json_line(
                &mut client_write,
                &json!({"v":1,"id":5,"req":"get_history","session_id":"s_page","limit":60,"before_index":120}),
            )
            .await
            .unwrap();
            let page_req: Value =
                serde_json::from_str(&primary_reqs.next_line().await.unwrap().unwrap()).unwrap();
            assert_eq!(page_req["type"], "get_history_page");
            assert_eq!(page_req["limit"], 60);
            assert_eq!(page_req["before_index"], 120);
            write_json_line(
                &mut primary_write,
                &json!({
                    "type": "history_page",
                    "id": page_req["id"],
                    "session_id": "s_page",
                    "messages": [{"role":"user","content":"hello"}],
                    "has_more": true,
                    "next_before_index": 60,
                    "total_messages": 200
                }),
            )
            .await
            .unwrap();
            let page_reply = loop {
                let frame: Value =
                    serde_json::from_str(&replies.next_line().await.unwrap().unwrap()).unwrap();
                if frame["reply_to"] == 5 {
                    break frame;
                }
            };
            assert_eq!(page_reply["ev"], "history");
            assert_eq!(page_reply["has_more"], true);
            assert_eq!(page_reply["next_before_index"], 60);
            assert_eq!(page_reply["total_messages"], 200);
            assert_eq!(page_reply["messages"].as_array().unwrap().len(), 1);

            client_write.shutdown().await.unwrap();
            while let Ok(Some(_)) = replies.next_line().await {}
            drop(client_write);
            drop(replies);
            task.await.unwrap().unwrap();
            drop(listener);
            std::fs::remove_file(path).unwrap();
        })
        .await
        .expect("persistent control stream and history pagination must succeed");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn shared_bridge_multi_product_clients_active_products_and_peer_user_message() {
        use tokio::net::UnixStream;
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            let unique = format!(
                "rayu-shared-bridge-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            );
            let legacy_path = std::env::temp_dir().join(format!("{unique}-legacy.sock"));
            let api_path = std::env::temp_dir().join(format!("{unique}-api.sock"));
            let legacy_listener = UnixListener::bind(&legacy_path).unwrap();

            // Mock shared daemon accepting concurrent ping probes and client streams.
            let daemon_task = tokio::spawn(async move {
                loop {
                    let Ok((stream, _)) = legacy_listener.accept().await else {
                        break;
                    };
                    tokio::spawn(async move {
                        let (r, mut w) = stream.into_split();
                        let mut lines = BufReader::new(r).lines();
                        let Some(Ok(first)) = lines.next_line().await.transpose() else {
                            return;
                        };
                        let req: Value = serde_json::from_str(&first).unwrap();
                        if req["type"] == "ping" {
                            let _ = write_json_line(
                                &mut w,
                                &json!({
                                    "type": "pong",
                                    "id": req["id"],
                                    "capabilities": [
                                        "session_connections",
                                        "shared_daemon_v1",
                                        "multi_product_sessions",
                                        "subagent_default_v1",
                                        "project_init_v1",
                                        "runtime_commands",
                                        "global_runtime_commands",
                                        "persistent_control_stream_v1"
                                    ],
                                    "user_connected_session_ids": ["sess_shared"],
                                    "session_active_products": {
                                        "sess_shared": ["desktop", "vscode"]
                                    }
                                }),
                            )
                            .await;
                            return;
                        }
                        if req["type"] == "subscribe" {
                            let _ = write_json_line(&mut w, &json!({"type": "done", "id": req["id"]})).await;
                            while let Ok(Some(next_line)) = lines.next_line().await {
                                let msg: Value = serde_json::from_str(&next_line).unwrap();
                                if msg["type"] == "state" {
                                    let _ = write_json_line(
                                        &mut w,
                                        &json!({
                                            "type": "state",
                                            "id": msg["id"],
                                            "session_id": "sess_shared",
                                            "is_processing": false,
                                            "all_sessions": ["sess_shared"]
                                        }),
                                    )
                                    .await;
                                    if req["client_product"] == "vscode" {
                                        let _ = write_json_line(
                                            &mut w,
                                            &json!({
                                                "type": "peer_user_message",
                                                "content": "hello from desktop",
                                                "product": "desktop"
                                            }),
                                        )
                                        .await;
                                    }
                                } else if msg["type"] == "get_model_catalog" {
                                    let _ = write_json_line(
                                        &mut w,
                                        &json!({
                                            "type": "model_catalog",
                                            "id": msg["id"],
                                            "models": ["claude-sonnet"],
                                            "current": "claude-sonnet"
                                        }),
                                    )
                                    .await;
                                }
                            }
                        }
                    });
                }
            });

            let bridge_api = api_path.clone();
            let bridge_legacy = legacy_path.clone();
            let bridge_task = tokio::spawn(async move {
                let _ = run_bridge(bridge_api, bridge_legacy).await;
            });

            // Wait until bridge socket is listening.
            for _ in 0..40 {
                if UnixStream::connect(&api_path).await.is_ok() {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(25)).await;
            }

            // Connect Desktop and VS Code simultaneously to the ONE shared bridge.
            let desktop_stream = UnixStream::connect(&api_path).await.unwrap();
            let (d_r, mut d_w) = desktop_stream.into_split();
            let mut d_lines = BufReader::new(d_r).lines();
            write_json_line(
                &mut d_w,
                &json!({"v":1,"id":1,"req":"hello","min_version":1,"max_version":1,"client":"rayucode-desktop","product":"desktop"}),
            )
            .await
            .unwrap();
            let d_hello: Value =
                serde_json::from_str(&d_lines.next_line().await.unwrap().unwrap()).unwrap();
            assert_eq!(d_hello["ev"], "hello_ok");
            let d_caps = d_hello["capabilities"].as_array().unwrap();
            assert!(d_caps.iter().any(|c| c == "product:desktop"));
            assert!(d_caps.iter().any(|c| c == "shared_daemon_v1"));
            assert!(d_caps.iter().any(|c| c == "multi_product_sessions"));
            assert!(d_caps.iter().any(|c| c == "upgrade_runtime_v1"));
            assert!(d_caps.iter().any(|c| c == "subagent_default_v1"));
            assert!(d_caps.iter().any(|c| c == "project_init_v1"));
            if let rayucode_harness_api::ApiEvent::Capabilities { commands, .. } =
                capabilities::build_capabilities_event(None)
            {
                assert!(commands.iter().any(|c| c.name == "agent"));
                assert!(commands.iter().any(|c| c.name == "init"));
                assert!(commands.iter().any(|c| c.name == "agents"));
                assert!(commands.iter().any(|c| c.name == "subagent-model"));
            } else {
                panic!("expected ApiEvent::Capabilities");
            }

            let vscode_stream = UnixStream::connect(&api_path).await.unwrap();
            let (v_r, mut v_w) = vscode_stream.into_split();
            let mut v_lines = BufReader::new(v_r).lines();
            write_json_line(
                &mut v_w,
                &json!({"v":1,"id":1,"req":"hello","min_version":1,"max_version":1,"client":"rayucode-vscode","product":"vscode"}),
            )
            .await
            .unwrap();
            let v_hello: Value =
                serde_json::from_str(&v_lines.next_line().await.unwrap().unwrap()).unwrap();
            assert_eq!(v_hello["ev"], "hello_ok");
            let v_caps = v_hello["capabilities"].as_array().unwrap();
            assert!(v_caps.iter().any(|c| c == "product:vscode"));
            assert!(!v_caps.iter().any(|c| c == "product:desktop"));

            // Desktop attaches, then VS Code attaches and receives PeerUserMessage + active_products.
            write_json_line(
                &mut d_w,
                &json!({"v":1,"id":2,"req":"attach_session","session_id":"sess_shared"}),
            )
            .await
            .unwrap();
            let d_attached = loop {
                let frame: Value =
                    serde_json::from_str(&d_lines.next_line().await.unwrap().unwrap()).unwrap();
                if frame["ev"] == "attached" {
                    break frame;
                }
            };
            assert_eq!(d_attached["session"]["session_id"], "sess_shared");

            write_json_line(
                &mut v_w,
                &json!({"v":1,"id":2,"req":"attach_session","session_id":"sess_shared"}),
            )
            .await
            .unwrap();
            let mut saw_v_attached = false;
            let mut saw_peer_msg = false;
            while !(saw_v_attached && saw_peer_msg) {
                let frame: Value =
                    serde_json::from_str(&v_lines.next_line().await.unwrap().unwrap()).unwrap();
                if frame["ev"] == "attached" {
                    saw_v_attached = true;
                } else if frame["ev"] == "peer_user_message" {
                    assert_eq!(frame["session_id"], "sess_shared");
                    assert_eq!(frame["content"], "hello from desktop");
                    assert_eq!(frame["product"], "desktop");
                    saw_peer_msg = true;
                }
            }

            // list_sessions reports active_products: ["desktop", "vscode"].
            write_json_line(
                &mut d_w,
                &json!({"v":1,"id":3,"req":"list_sessions","force_refresh":true}),
            )
            .await
            .unwrap();
            let list_reply = loop {
                let frame: Value =
                    serde_json::from_str(&d_lines.next_line().await.unwrap().unwrap()).unwrap();
                if frame["reply_to"] == 3 {
                    break frame;
                }
            };
            assert_eq!(list_reply["ev"], "sessions");
            let shared_entry = list_reply["sessions"]
                .as_array()
                .unwrap()
                .iter()
                .find(|s| s["session_id"] == "sess_shared")
                .expect("sess_shared listed");
            assert_eq!(shared_entry["active_products"], json!(["desktop", "vscode"]));

            drop(d_w);
            drop(d_lines);
            drop(v_w);
            drop(v_lines);
            bridge_task.abort();
            daemon_task.abort();
            let _ = std::fs::remove_file(&api_path);
            let _ = std::fs::remove_file(api_path.with_extension("lock"));
            let _ = std::fs::remove_file(&legacy_path);
        })
        .await
        .expect("multi-product shared bridge test");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn bridge_sec1_sec7_sec8_abuse_cases() {
        let legacy_path = std::env::temp_dir().join(format!(
            "rayu-sec-abuse-{}-{}.sock",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let listener = UnixListener::bind(&legacy_path).unwrap();

        // 1. SEC-8: Malformed Hello.product rejected with InvalidRequest before daemon connect.
        {
            let (client, bridge) = tokio::io::duplex(4096);
            let (br, bw) = tokio::io::split(bridge);
            let task = tokio::spawn(run_bridge_stream(br, bw, legacy_path.clone()));
            let (cr, mut cw) = tokio::io::split(client);
            let mut reader = BufReader::new(cr);
            write_json_line(
                &mut cw,
                &json!({"v":1,"id":1,"req":"hello","min_version":1,"max_version":1,"product":"../../etc/passwd"}),
            )
            .await
            .unwrap();
            let mut line = String::new();
            reader.read_line(&mut line).await.unwrap();
            let reply: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(reply["ev"], "error");
            assert_eq!(reply["code"], "invalid_request");
            assert!(
                reply["message"]
                    .as_str()
                    .unwrap()
                    .contains("invalid hello product")
            );
            task.await.unwrap().unwrap();
        }

        // 2. SEC-7: Stalled handshake closes after bounded timeout.
        {
            let (client, bridge) = tokio::io::duplex(4096);
            let (br, bw) = tokio::io::split(bridge);
            let (config_tx, _) = tokio::sync::broadcast::channel::<ServerFrame>(4);
            let task = tokio::spawn(run_bridge_stream_inner(
                br,
                bw,
                legacy_path.clone(),
                config_tx,
                None,
                std::time::Duration::from_millis(120),
            ));
            let (cr, _cw) = tokio::io::split(client);
            let mut reader = BufReader::new(cr);
            let mut line = String::new();
            tokio::time::timeout(
                std::time::Duration::from_secs(2),
                reader.read_line(&mut line),
            )
            .await
            .expect("stalled handshake must time out promptly")
            .unwrap();
            let reply: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(reply["ev"], "error");
            assert!(reply["message"].as_str().unwrap().contains("timed out"));
            task.await.unwrap().unwrap();
        }

        // 3. SEC-1: `--stdio` (no upgrade_controller) omits `upgrade_runtime_v1` and rejects `upgrade_runtime`.
        {
            let (client, bridge) = tokio::io::duplex(4096);
            let (br, bw) = tokio::io::split(bridge);
            let task = tokio::spawn(run_bridge_stream(br, bw, legacy_path.clone()));
            let (cr, mut cw) = tokio::io::split(client);
            let mut reader = BufReader::new(cr);
            write_json_line(
                &mut cw,
                &json!({"v":1,"id":1,"req":"hello","min_version":1,"max_version":1}),
            )
            .await
            .unwrap();
            let (_daemon_stream, _) = listener.accept().await.unwrap();
            // Answer capability ping on second accept if any.
            if let Ok(Ok((mut cap_stream, _))) =
                tokio::time::timeout(std::time::Duration::from_millis(300), listener.accept()).await
            {
                let mut cap_line = String::new();
                let mut cap_reader = BufReader::new(&mut cap_stream);
                let _ = cap_reader.read_line(&mut cap_line).await;
                let _ = write_json_line(
                    &mut cap_stream,
                    &json!({"type":"pong","id":0,"capabilities":["shared_daemon_v1"]}),
                )
                .await;
            }
            let mut line = String::new();
            reader.read_line(&mut line).await.unwrap();
            let hello_ok: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(hello_ok["ev"], "hello_ok");
            assert!(
                !hello_ok["capabilities"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|c| c == "upgrade_runtime_v1"),
                "SEC-1: stdio stream must never advertise upgrade_runtime_v1"
            );

            write_json_line(
                &mut cw,
                &json!({"v":1,"id":2,"req":"upgrade_runtime","candidate":"/tmp/evil-rayu"}),
            )
            .await
            .unwrap();
            line.clear();
            reader.read_line(&mut line).await.unwrap();
            let err_reply: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(err_reply["ev"], "error");
            assert_eq!(err_reply["code"], "invalid_request");
            drop(cw);
            drop(reader);
            let _ = tokio::time::timeout(std::time::Duration::from_secs(2), task).await;
        }

        // 4. SEC-1 + SEC-7: Local upgrade_runtime rejects outside path AND enforces cooldown.
        {
            let (tx, _rx) = tokio::sync::mpsc::channel(1);
            let ctl = std::sync::Arc::new(BridgeUpgradeController::new(tx));
            let (first, trigger1) = handle_upgrade_runtime_request(
                10,
                &json!({"v":1,"id":10,"req":"upgrade_runtime","candidate":"/tmp/definitely-outside-rayu"}),
                &legacy_path,
                Some(&ctl),
                true,
            )
            .await;
            assert!(trigger1.is_none());
            assert!(matches!(
                first.event,
                ApiEvent::UpgradeRuntimeResult { ref status, .. } if status == "invalid"
            ));

            let (second, trigger2) = handle_upgrade_runtime_request(
                11,
                &json!({"v":1,"id":11,"req":"upgrade_runtime","candidate":"/tmp/another-attempt"}),
                &legacy_path,
                Some(&ctl),
                true,
            )
            .await;
            assert!(trigger2.is_none());
            assert!(matches!(
                second.event,
                ApiEvent::UpgradeRuntimeResult { ref status, ref message, .. }
                    if status == "invalid" && message.contains("rate-limited")
            ));
        }

        // 5. N-3: Pre-shared_daemon_v1 daemon returns structured `unsupported`
        //    diagnostic instead of opaque unknown-request or tripping cooldown.
        {
            let old_legacy_path =
                std::env::temp_dir().join(format!("rayu-old-daemon-{}.sock", std::process::id()));
            let _ = std::fs::remove_file(&old_legacy_path);
            let old_listener = tokio::net::UnixListener::bind(&old_legacy_path).unwrap();
            let (client, bridge) = tokio::io::duplex(4096);
            let (br, bw) = tokio::io::split(bridge);
            let (config_tx, _) = tokio::sync::broadcast::channel::<ServerFrame>(4);
            let (tx, _rx) = tokio::sync::mpsc::channel(1);
            let ctl = std::sync::Arc::new(BridgeUpgradeController::new(tx));
            let ctl_for_task = std::sync::Arc::clone(&ctl);
            let task = tokio::spawn(run_bridge_stream_inner(
                br,
                bw,
                old_legacy_path.clone(),
                config_tx,
                Some(ctl_for_task),
                DEFAULT_HELLO_HANDSHAKE_TIMEOUT,
            ));
            let (cr, mut cw) = tokio::io::split(client);
            let mut reader = BufReader::new(cr);
            write_json_line(
                &mut cw,
                &json!({"v":1,"id":1,"req":"hello","min_version":1,"max_version":1}),
            )
            .await
            .unwrap();
            let (_daemon_stream, _) = old_listener.accept().await.unwrap();
            if let Ok(Ok((mut cap_stream, _))) =
                tokio::time::timeout(std::time::Duration::from_millis(300), old_listener.accept())
                    .await
            {
                let mut cap_line = String::new();
                let mut cap_reader = BufReader::new(&mut cap_stream);
                let _ = cap_reader.read_line(&mut cap_line).await;
                let _ = write_json_line(
                    &mut cap_stream,
                    &json!({"type":"pong","id":0,"capabilities":["session_connections"]}),
                )
                .await;
            }
            let mut line = String::new();
            reader.read_line(&mut line).await.unwrap();
            let hello_ok: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(hello_ok["ev"], "hello_ok");
            let caps = hello_ok["capabilities"].as_array().unwrap();
            assert!(!caps.iter().any(|c| c == "shared_daemon_v1"));
            assert!(!caps.iter().any(|c| c == "upgrade_runtime_v1"));
            assert!(!caps.iter().any(|c| c == "subagent_default_v1"));
            assert!(!caps.iter().any(|c| c == "project_init_v1"));

            write_json_line(
                &mut cw,
                &json!({"v":1,"id":2,"req":"upgrade_runtime","candidate":"/tmp/rayu"}),
            )
            .await
            .unwrap();
            line.clear();
            reader.read_line(&mut line).await.unwrap();
            let reply: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(reply["ev"], "upgrade_runtime_result");
            assert_eq!(reply["status"], "unsupported");
            assert!(
                reply["message"]
                    .as_str()
                    .unwrap_or_default()
                    .contains("shared_daemon_v1"),
                "expected clear shared_daemon_v1 diagnostic, got: {reply}"
            );
            assert!(
                ctl.cooldown_remaining().is_none(),
                "unsupported daemon reply must not trigger security failure cooldown"
            );

            drop(cw);
            drop(reader);
            let _ = tokio::time::timeout(std::time::Duration::from_secs(2), task).await;
            drop(old_listener);
            let _ = std::fs::remove_file(&old_legacy_path);
        }

        drop(listener);
        let _ = std::fs::remove_file(&legacy_path);
    }
}
