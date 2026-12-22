//! Reload handoff, self-upgrade execution, and post-reload catch-up helpers
//! for the local Harness API bridge (`rayu api-bridge`).
//!
//! Keeps CLI, Desktop, and VS Code coordinated across daemon reloads on
//! Linux, macOS, and Windows:
//! - During an in-flight `rayu.reload` (`phase == "starting"`), incoming `hello`
//!   connections wait boundedly for the replacement `rayu serve` socket to bind
//!   instead of immediately failing handshakes and triggering spawn storms.
//! - Self-upgrade commands always set `RAYU_DEFERRED_AUTH_BOOTSTRAP=1` (and on
//!   Linux, `LD_LIBRARY_PATH` when companion `.so` libs live beside `.bin`) so
//!   a reloaded bridge never aborts on the CLI-only auth gate when Desktop or
//!   VS Code remain signed in via their isolated auth files.
//! - When `rayu serve` reloads independently (e.g. CLI `rayu update` /
//!   `rayu server reload`), the bridge detects daemon EOF, waits for the
//!   reloaded daemon, and atomically self-upgrades if the daemon is already on
//!   a strictly newer verified version and idle.

use anyhow::{Context, Result};
use rayucode_build_support::VerifiedUpgradeCandidate;
use rayucode_harness_api::{ApiEvent, ErrorCode, ServerFrame};
use rayucode_transport::Stream;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::BufReader;

use crate::{
    UPGRADE_FAILURE_COOLDOWN, daemon_capabilities, daemon_capabilities_for_hello,
    invalidate_daemon_caches, read_frame, write_json_line,
};

pub(crate) struct BridgeUpgradeController {
    pub(crate) single_flight: Arc<tokio::sync::Mutex<()>>,
    last_failed_at: std::sync::Mutex<Option<Instant>>,
    cooldown: Duration,
    pub(crate) upgrade_tx: tokio::sync::mpsc::Sender<VerifiedUpgradeCandidate>,
}

impl BridgeUpgradeController {
    pub(crate) fn new(upgrade_tx: tokio::sync::mpsc::Sender<VerifiedUpgradeCandidate>) -> Self {
        Self {
            single_flight: Arc::new(tokio::sync::Mutex::new(())),
            last_failed_at: std::sync::Mutex::new(None),
            cooldown: UPGRADE_FAILURE_COOLDOWN,
            upgrade_tx,
        }
    }

    pub(crate) fn cooldown_remaining(&self) -> Option<Duration> {
        let guard = self
            .last_failed_at
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let last = (*guard)?;
        let elapsed = last.elapsed();
        (elapsed < self.cooldown).then(|| self.cooldown - elapsed)
    }

    pub(crate) fn record_failure(&self) {
        *self
            .last_failed_at
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
    }
}

pub(crate) type PendingBridgeUpgrade = (VerifiedUpgradeCandidate, tokio::sync::OwnedMutexGuard<()>);

pub(crate) async fn forward_daemon_upgrade_runtime(
    legacy_socket: &Path,
    candidate_path: &Path,
) -> Result<(String, String)> {
    let mut stream = tokio::time::timeout(Duration::from_secs(5), Stream::connect(legacy_socket))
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
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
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

pub(crate) async fn handle_upgrade_runtime_request(
    api_id: u64,
    request: &Value,
    legacy_socket: &Path,
    upgrade_controller: Option<&Arc<BridgeUpgradeController>>,
    shared_daemon_supported: bool,
) -> (ServerFrame, Option<PendingBridgeUpgrade>) {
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
    let Ok(flight_guard) = Arc::clone(&controller.single_flight).try_lock_owned() else {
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
        "upgrading" => {
            invalidate_daemon_caches(legacy_socket);
            (
                ServerFrame::reply(
                    api_id,
                    ApiEvent::UpgradeRuntimeResult {
                        status: "upgrading".into(),
                        message,
                        version: Some(verified.version.clone()),
                    },
                ),
                Some((verified, flight_guard)),
            )
        }
        "unchanged" => {
            let bridge_older = match (
                rayucode_build_support::parse_strict_semver(&verified.version),
                rayucode_build_support::parse_strict_semver(rayucode_build_meta::update_semver()),
            ) {
                (Ok(cand), Ok(cur)) => cand > cur,
                _ => false,
            };
            if bridge_older {
                invalidate_daemon_caches(legacy_socket);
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
                    Some((verified, flight_guard)),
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

/// Maximum age for a `rayu.reload` marker to be considered active (matches
/// `crates/rayucode-app-core/src/server/reload_state.rs`).
pub(crate) const RELOAD_MARKER_MAX_AGE: Duration = Duration::from_secs(30);

/// Bounded wait during `hello` when `rayu serve` is mid-reload.
const RELOAD_CONNECT_WAIT_TIMEOUT: Duration = Duration::from_secs(12);
const RELOAD_CONNECT_POLL_INTERVAL: Duration = Duration::from_millis(80);
const RELOAD_CAP_RETRY_ATTEMPTS: usize = 3;
const RELOAD_CAP_RETRY_DELAY: Duration = Duration::from_millis(250);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ReloadMarkerStatus {
    Starting,
    Failed,
    Inactive,
}

#[derive(serde::Deserialize)]
struct ReloadMarkerJson {
    phase: String,
    #[serde(default)]
    pid: u32,
}

pub(crate) fn reload_marker_path_for(legacy_socket: &Path) -> Option<PathBuf> {
    legacy_socket.parent().map(|dir| dir.join("rayu.reload"))
}

#[cfg(unix)]
fn pid_is_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    let rc = unsafe { libc::kill(pid as libc::pid_t, 0) };
    if rc == 0 {
        return true;
    }
    matches!(
        std::io::Error::last_os_error().raw_os_error(),
        Some(libc::EPERM)
    )
}

#[cfg(not(unix))]
fn pid_is_alive(pid: u32) -> bool {
    pid > 0
}

pub(crate) fn inspect_reload_marker(legacy_socket: &Path, max_age: Duration) -> ReloadMarkerStatus {
    let Some(marker_path) = reload_marker_path_for(legacy_socket) else {
        return ReloadMarkerStatus::Inactive;
    };
    let Ok(meta) = std::fs::metadata(&marker_path) else {
        return ReloadMarkerStatus::Inactive;
    };
    if let Ok(modified) = meta.modified()
        && let Ok(elapsed) = modified.elapsed()
        && elapsed > max_age
    {
        return ReloadMarkerStatus::Inactive;
    }
    let Ok(raw) = std::fs::read_to_string(&marker_path) else {
        return ReloadMarkerStatus::Inactive;
    };
    let Ok(parsed) = serde_json::from_str::<ReloadMarkerJson>(&raw) else {
        return ReloadMarkerStatus::Inactive;
    };
    match parsed.phase.as_str() {
        "failed" => ReloadMarkerStatus::Failed,
        "starting" => {
            #[cfg(windows)]
            {
                // Windows spawns a fresh PID rather than exec()'ing in place,
                // so the predecessor PID exiting is expected while the
                // successor is still booting.
                let _predecessor_pid = parsed.pid;
                ReloadMarkerStatus::Starting
            }
            #[cfg(not(windows))]
            {
                if pid_is_alive(parsed.pid) {
                    ReloadMarkerStatus::Starting
                } else {
                    ReloadMarkerStatus::Failed
                }
            }
        }
        _ => ReloadMarkerStatus::Inactive,
    }
}

/// Connect to the native daemon socket, waiting boundedly if `rayu.reload`
/// indicates an in-flight daemon reload. Returns `(stream, waited_for_reload)`.
pub(crate) async fn connect_legacy_with_reload_wait(
    legacy_socket: &Path,
) -> Result<(Stream, bool)> {
    connect_legacy_with_reload_wait_timeout(legacy_socket, RELOAD_CONNECT_WAIT_TIMEOUT).await
}

pub(crate) async fn connect_legacy_with_reload_wait_timeout(
    legacy_socket: &Path,
    timeout: Duration,
) -> Result<(Stream, bool)> {
    let first_err = match Stream::connect(legacy_socket).await {
        Ok(stream) => return Ok((stream, false)),
        Err(err) => err,
    };

    if inspect_reload_marker(legacy_socket, RELOAD_MARKER_MAX_AGE) != ReloadMarkerStatus::Starting {
        return Err(first_err)
            .with_context(|| format!("connect legacy socket {}", legacy_socket.display()));
    }

    crate::invalidate_daemon_caches(legacy_socket);
    let deadline = Instant::now() + timeout;
    let mut last_err = first_err;

    while Instant::now() < deadline {
        tokio::time::sleep(RELOAD_CONNECT_POLL_INTERVAL).await;
        match Stream::connect(legacy_socket).await {
            Ok(stream) => return Ok((stream, true)),
            Err(err) => last_err = err,
        }
        match inspect_reload_marker(legacy_socket, RELOAD_MARKER_MAX_AGE) {
            ReloadMarkerStatus::Starting => continue,
            ReloadMarkerStatus::Failed => break,
            ReloadMarkerStatus::Inactive => {
                // The replacement daemon may have just transitioned the marker
                // to `socket_ready` or cleared it right as it bound the socket.
                if let Ok(stream) = Stream::connect(legacy_socket).await {
                    return Ok((stream, true));
                }
                break;
            }
        }
    }

    Err(last_err).with_context(|| {
        format!(
            "connect legacy socket {} after reload handoff wait",
            legacy_socket.display()
        )
    })
}

/// Resolve daemon capabilities for `hello`, briefly retrying if we just waited
/// through a daemon reload so a freshly-bound server finishing startup does
/// not bounce reconnecting Desktop/VS Code clients with `Busy`.
pub(crate) async fn daemon_capabilities_for_hello_with_reload_retry(
    legacy_socket: &Path,
    waited_for_reload: bool,
) -> Option<Vec<String>> {
    if let Some(caps) = daemon_capabilities_for_hello(legacy_socket).await {
        return Some(caps);
    }
    let reload_active = waited_for_reload
        || inspect_reload_marker(legacy_socket, RELOAD_MARKER_MAX_AGE)
            == ReloadMarkerStatus::Starting;
    if !reload_active {
        return None;
    }
    for _ in 0..RELOAD_CAP_RETRY_ATTEMPTS {
        tokio::time::sleep(RELOAD_CAP_RETRY_DELAY).await;
        if let Some(caps) = daemon_capabilities(legacy_socket).await {
            return Some(caps);
        }
    }
    None
}

/// Construct the replacement `rayu api-bridge` command for an atomic local
/// self-upgrade (`SEC-1`). Shared between Unix `exec()` and Windows detached
/// `--wait-for-pid` handoff so environment and flags stay consistent.
pub(crate) fn build_bridge_self_upgrade_command(
    verified: &VerifiedUpgradeCandidate,
    api_socket: &Path,
    legacy_socket: &Path,
) -> std::process::Command {
    let mut command = std::process::Command::new(&verified.path);
    command
        .args(["--no-update", "api-bridge", "--api-socket"])
        .arg(api_socket)
        .env("RAYU_SOCKET", legacy_socket)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    rayucode_build_support::apply_verified_candidate_runtime_env(&mut command, verified);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        // Do NOT combine `DETACHED_PROCESS` with `CREATE_NO_WINDOW`:
        // Windows ignores `CREATE_NO_WINDOW` when `DETACHED_PROCESS` is set.
        command
            .args(["--wait-for-pid", &std::process::id().to_string()])
            .creation_flags(CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW);
    }
    command
}

/// Perform self-upgrade of the local harness API bridge process once the daemon
/// has accepted the idle upgrade (`SEC-1`).
pub(crate) fn perform_bridge_self_upgrade(
    verified: &VerifiedUpgradeCandidate,
    api_socket: &Path,
    legacy_socket: &Path,
) -> Result<()> {
    rayucode_build_support::reverify_managed_upgrade_candidate(verified)
        .context("bridge upgrade candidate changed before exec")?;
    let mut command = build_bridge_self_upgrade_command(verified, api_socket, legacy_socket);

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
        let _child = command
            .spawn()
            .context("spawn replacement Windows api-bridge failed")?;
        return Ok(());
    }

    #[cfg(not(any(unix, windows)))]
    {
        drop(command);
        anyhow::bail!("bridge self-upgrade is unsupported on this platform");
    }
}

fn daemon_hash_matches_current_bridge(legacy_socket: &Path) -> bool {
    let mut hash_os = legacy_socket.as_os_str().to_os_string();
    hash_os.push(".hash");
    let Ok(raw) = std::fs::read_to_string(PathBuf::from(hash_os)) else {
        return false;
    };
    let daemon_hash = raw.trim();
    !daemon_hash.is_empty() && daemon_hash == rayucode_build_meta::git_hash()
}

/// After an unexpected daemon EOF (such as CLI `rayu update` / `rayu server
/// reload` replacing `rayu serve` without touching `api-bridge`), check whether
/// the reloaded daemon is now running a strictly newer verified version and
/// idle. If so, schedule an atomic bridge self-upgrade so the bridge never
/// stays stranded on an older version behind a newer daemon.
pub(crate) fn spawn_catchup_bridge_upgrade_if_needed(
    legacy_socket: PathBuf,
    controller: Arc<BridgeUpgradeController>,
) {
    tokio::spawn(async move {
        let Ok(_flight_guard) = Arc::clone(&controller.single_flight).try_lock_owned() else {
            return;
        };
        let reload_active = inspect_reload_marker(&legacy_socket, RELOAD_MARKER_MAX_AGE)
            == ReloadMarkerStatus::Starting;
        // Catch-up exists to follow a daemon that was just reloaded onto a
        // newer build (`rayu update` / `rayu server reload`). Any other EOF
        // (idle restart, broken pipe) is not evidence of that, and the probe
        // below asks the daemon to upgrade itself: an older idle daemon would
        // accept and move to whatever newer build is staged, unrequested.
        if !reload_active && !reload_marker_recent(&legacy_socket) {
            return;
        }
        let current_semver = rayucode_build_meta::update_semver().to_string();
        let initial_candidate = match tokio::task::spawn_blocking({
            let current = current_semver.clone();
            move || rayucode_build_support::discover_newer_managed_upgrade_candidate(&current)
        })
        .await
        {
            Ok(candidate) => candidate,
            Err(err) => {
                crate::timing::log(&format!(
                    "catch-up bridge candidate discovery failed: {err}"
                ));
                None
            }
        };
        if !reload_active && initial_candidate.is_none() {
            return;
        }
        // If a daemon reload is in flight, wait until `rayu.reload` leaves
        // `starting` so we never connect to or read the hash of the dying
        // predecessor daemon before it unlinks its socket.
        if reload_active {
            let marker_deadline = Instant::now() + RELOAD_CONNECT_WAIT_TIMEOUT;
            while Instant::now() < marker_deadline {
                if inspect_reload_marker(&legacy_socket, RELOAD_MARKER_MAX_AGE)
                    != ReloadMarkerStatus::Starting
                {
                    break;
                }
                tokio::time::sleep(RELOAD_CONNECT_POLL_INTERVAL).await;
            }
            if inspect_reload_marker(&legacy_socket, RELOAD_MARKER_MAX_AGE)
                == ReloadMarkerStatus::Failed
            {
                return;
            }
        }
        // Wait for the reloaded daemon socket to accept connections.
        if connect_legacy_with_reload_wait(&legacy_socket)
            .await
            .is_err()
        {
            return;
        }
        // Give the successor daemon a brief moment to publish `<socket>.hash`
        // (done asynchronously right after Listener::bind), then skip catch-up
        // if the reloaded daemon is running the exact same build as this bridge
        // (e.g. normal restart or pinned self-dev daemon).
        tokio::time::sleep(Duration::from_millis(120)).await;
        if daemon_hash_matches_current_bridge(&legacy_socket) {
            return;
        }
        let verified = match initial_candidate {
            Some(candidate) => candidate,
            None => {
                let Ok(Some(candidate)) = tokio::task::spawn_blocking(move || {
                    rayucode_build_support::discover_newer_managed_upgrade_candidate(
                        &current_semver,
                    )
                })
                .await
                else {
                    return;
                };
                candidate
            }
        };
        if run_catchup_bridge_upgrade_with_candidate(&legacy_socket, verified, &controller).await {
            crate::timing::log("scheduled catch-up api-bridge self-upgrade after daemon reload");
        }
    });
}

/// Probe the reloaded daemon with `verified` and trigger bridge self-upgrade
/// only when the daemon reports `"unchanged"` (already on `>= verified.version`
/// and idle). Never interrupts active
/// turns (`"busy"`) and never trips external failure cooldowns.
pub(crate) async fn run_catchup_bridge_upgrade_with_candidate(
    legacy_socket: &Path,
    verified: VerifiedUpgradeCandidate,
    controller: &BridgeUpgradeController,
) -> bool {
    let Ok((step, _message)) = forward_daemon_upgrade_runtime(legacy_socket, &verified.path).await
    else {
        return false;
    };
    // Only "unchanged" means the daemon already runs >= the candidate, which is
    // the situation catch-up is for. "upgrading" means this automatic probe
    // just started an upgrade of the daemon itself; do not treat that as a
    // reason to move the bridge as well.
    if step.as_str() == "unchanged" {
        return controller.upgrade_tx.try_send(verified).is_ok();
    }
    false
}

/// A reload marker (any phase but failed) written within the marker window:
/// the daemon really was reloaded just now.
fn reload_marker_recent(legacy_socket: &Path) -> bool {
    if inspect_reload_marker(legacy_socket, RELOAD_MARKER_MAX_AGE) == ReloadMarkerStatus::Failed {
        return false;
    }
    reload_marker_path_for(legacy_socket)
        .and_then(|path| std::fs::metadata(path).ok())
        .and_then(|meta| meta.modified().ok())
        .and_then(|modified| modified.elapsed().ok())
        .is_some_and(|age| age <= RELOAD_MARKER_MAX_AGE)
}
