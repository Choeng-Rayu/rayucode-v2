//! Packaged local upgrades deliberately do not use the interrupting reload path.
use super::upgrade_handover::Handover;
use crate::protocol::ServerEvent;
use crate::runtime_activity::ActivityGate;
use anyhow::{Context, Result, bail, ensure};
use rayucode_build_support::{
    VerifiedUpgradeCandidate, apply_verified_candidate_runtime_env, configure_no_window,
    parse_strict_semver, reverify_managed_upgrade_candidate, strip_runtime_identity_env,
    verify_managed_upgrade_candidate,
};
use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tokio::sync::{Mutex, OwnedRwLockWriteGuard};

/// The system checks a program file when it runs for the first time, which every
/// new version does here. That takes over a second on a fast computer. The
/// bridge gives up on the answer after 10 seconds.
const PROBE_TIMEOUT: Duration = Duration::from_secs(8);
const MAX_REPORT_BYTES: u64 = 64 * 1024;

fn validate_path(candidate: &Path) -> Result<VerifiedUpgradeCandidate> {
    verify_managed_upgrade_candidate(candidate)
}

fn strict_version(value: &str) -> Result<(u64, u64, u64)> {
    parse_strict_semver(value)
}

async fn probe_version(path: &Path) -> Result<String> {
    let mut command = std::process::Command::new(path);
    strip_runtime_identity_env(&mut command);
    configure_no_window(&mut command);
    command
        .args(["--no-update", "version", "--json"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut command = tokio::process::Command::from(command);
    command.kill_on_drop(true);
    let mut child = command.spawn().context("could not probe candidate")?;
    let mut stdout = child
        .stdout
        .take()
        .context("candidate stdout unavailable")?
        .take(MAX_REPORT_BYTES + 1);
    let result = tokio::time::timeout(PROBE_TIMEOUT, async {
        let mut bytes = Vec::new();
        stdout.read_to_end(&mut bytes).await?;
        ensure!(
            bytes.len() as u64 <= MAX_REPORT_BYTES,
            "candidate version report too large"
        );
        ensure!(
            child.wait().await?.success(),
            "candidate version probe failed"
        );
        let report: serde_json::Value =
            serde_json::from_slice(&bytes).context("not a rayu version report")?;
        ensure!(
            report.get("git_hash").and_then(|v| v.as_str()).is_some(),
            "not a rayu version report"
        );
        Ok::<_, anyhow::Error>(
            report
                .get("update_semver")
                .and_then(|v| v.as_str())
                .context("candidate has no update version")?
                .to_string(),
        )
    })
    .await;
    match result {
        Ok(Ok(version)) => Ok(version),
        other => {
            let _ = child.kill().await;
            match other {
                Ok(Err(error)) => Err(error),
                _ => bail!("candidate version probe timed out"),
            }
        }
    }
}

struct PreparedUpgrade {
    verified: VerifiedUpgradeCandidate,
    _idle: OwnedRwLockWriteGuard<()>,
}

impl PreparedUpgrade {
    #[cfg_attr(not(test), allow(dead_code))]
    fn path(&self) -> &Path {
        &self.verified.path
    }
}

enum UpgradeDecision {
    Ready(PreparedUpgrade),
    Unchanged,
    Busy,
}

fn reserve_upgrade(
    verified: VerifiedUpgradeCandidate,
    version: &str,
    current: &str,
    gate: &ActivityGate,
) -> Result<UpgradeDecision> {
    let newer = strict_version(version)? > strict_version(current)?;
    let Some(idle) = gate.try_idle() else {
        return Ok(UpgradeDecision::Busy);
    };
    // An unchanged daemon can still trigger a replacement of an older API bridge.
    if !newer {
        return Ok(UpgradeDecision::Unchanged);
    }
    reverify_managed_upgrade_candidate(&verified).context("candidate changed during validation")?;
    Ok(UpgradeDecision::Ready(PreparedUpgrade {
        verified,
        _idle: idle,
    }))
}

async fn prepare_upgrade(candidate: &Path) -> Result<UpgradeDecision> {
    // SEC-1: strictly verify allowlisted store location, owner/mode, non-symlink
    // ancestry, executable magic, and SHA-256 digest BEFORE spawning any probe.
    let verified = validate_path(candidate)?;
    let version = probe_version(&verified.path).await?;
    ensure!(
        strict_version(&version)? == strict_version(&verified.version)?,
        "candidate reported version {version} does not match directory version {}",
        verified.version
    );
    reserve_upgrade(
        verified,
        &version,
        rayucode_build_meta::update_semver(),
        crate::runtime_activity::global(),
    )
}

fn status(_id: u64, step: &str, message: impl Into<String>) -> ServerEvent {
    ServerEvent::ReloadProgress {
        step: step.into(),
        message: message.into(),
        success: Some(step != "invalid" && step != "failed"),
        output: None,
    }
}

/// Called before session initialization. No agent or provider is constructed for
/// the probe, including old clients that merely want to upgrade a local daemon.
pub(super) async fn handle(
    id: u64,
    candidate: &str,
    writer: &Arc<Mutex<crate::transport::WriteHalf>>,
    sessions: &super::SessionAgents,
) -> Result<()> {
    use super::client_writer::write_direct_event;
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (candidate, sessions);
        return write_direct_event(
            writer,
            &status(
                id,
                "unsupported",
                "Safe packaged runtime upgrades are not available on this platform.",
            ),
        )
        .await;
    }
    #[cfg(any(unix, windows))]
    {
        let prepared = match prepare_upgrade(Path::new(candidate)).await {
            Ok(UpgradeDecision::Ready(prepared)) => prepared,
            Ok(UpgradeDecision::Unchanged) => return write_direct_event(writer, &status(id, "unchanged", "Runtime is already as new as the bundled executable. No downgrade or reload performed.")).await,
            Ok(UpgradeDecision::Busy) => return write_direct_event(writer, &status(id, "busy", "Runtime upgrade deferred: active turns or background tools are still running. Existing work was not interrupted.")).await,
            Err(error) => return write_direct_event(writer, &status(id, "invalid", format!("Runtime upgrade deferred: {error:#}"))).await,
        };
        // Freeze the session index and reserve every idle agent until exec/handoff.
        // This also catches autonomous/session-control work outside a model
        // turn. Never wait for an agent lock or checkpoint an active agent.
        let delivery_checkpoint = match crate::bus::Bus::global().runtime_delivery_checkpoint() {
            Some(checkpoint) => checkpoint,
            None => {
                drop(prepared);
                return write_direct_event(writer, &status(id, "busy", "Runtime upgrade deferred: completion delivery is pending. Existing work was not interrupted.")).await;
            }
        };
        let request_id = crate::id::new_id("packaged_upgrade");
        let checkpoint = checkpoint_sessions(sessions).and_then(|(index, agents)| {
            let handover = Handover::write(&request_id, |id| index.contains_key(id))?;
            Ok((index, agents, handover))
        });
        // The handover deletes its file when dropped, so only a new version that
        // really started finds it.
        let (_session_index, _idle_agents, handover) = match checkpoint {
            Ok(checkpoint) => checkpoint,
            Err(error) => {
                drop(prepared);
                return write_direct_event(
                    writer,
                    &status(
                        id,
                        "busy",
                        format!("Runtime upgrade deferred without interrupting work: {error:#}"),
                    ),
                )
                .await;
            }
        };
        reverify_managed_upgrade_candidate(&prepared.verified)
            .context("candidate changed before exec")?;
        // Bound the exclusive interval even if the requesting client stops reading.
        tokio::time::timeout(
            Duration::from_millis(500),
            write_direct_event(
                writer,
                &status(
                    id,
                    "upgrading",
                    "Applying newer bundled runtime while idle. Reconnecting...",
                ),
            ),
        )
        .await??;
        super::write_reload_state(&request_id, "packaged", super::ReloadPhase::Starting, None);
        let mut command =
            build_upgrade_serve_command(&prepared.verified, &super::socket_path(), &request_id);
        handover.announce_to(&mut command);
        // Do not unlink sockets first. On Unix CLOEXEC closes their listeners on
        // success and the new server removes stale paths. On Windows the detached
        // replacement waits for this PID to exit so the named pipe releases cleanly.
        #[cfg(unix)]
        let replacement =
            replace_after_delivery_checkpoint(&mut command, delivery_checkpoint, &prepared);
        #[cfg(windows)]
        let replacement =
            spawn_windows_after_delivery_checkpoint(&mut command, delivery_checkpoint, &prepared);
        // No deferred or failed response may retain the exclusive activity,
        // session-index, or agent reservations while waiting for a client.
        drop(_idle_agents);
        drop(_session_index);
        drop(prepared);
        #[cfg(windows)]
        if let Ok(None) = replacement {
            std::process::exit(0);
        }
        let error = match replacement {
            #[cfg(unix)]
            Ok(error) => error,
            #[cfg(windows)]
            Ok(Some(error)) => error,
            #[cfg(windows)]
            Ok(None) => unreachable!("handled above"),
            Err(error) => {
                super::write_reload_state(
                    &request_id,
                    "packaged",
                    super::ReloadPhase::Failed,
                    Some(error.to_string()),
                );
                return write_direct_event(writer, &status(id, "busy", format!("Runtime upgrade deferred without interrupting completion delivery: {error}"))).await;
            }
        };
        super::write_reload_state(
            &request_id,
            "packaged",
            super::ReloadPhase::Failed,
            Some(error.to_string()),
        );
        write_direct_event(
            writer,
            &status(
                id,
                "failed",
                format!("Runtime upgrade failed; existing runtime retained: {error}"),
            ),
        )
        .await
    }
}

#[cfg(any(unix, windows))]
fn build_upgrade_serve_command(
    verified: &VerifiedUpgradeCandidate,
    socket_path: &Path,
    #[cfg_attr(not(windows), allow(unused_variables))] request_id: &str,
) -> std::process::Command {
    let mut command = std::process::Command::new(&verified.path);
    command
        .args(["--no-update", "serve", "--socket"])
        .arg(socket_path);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        // Do NOT combine `DETACHED_PROCESS` with `CREATE_NO_WINDOW`:
        // Windows ignores `CREATE_NO_WINDOW` when `DETACHED_PROCESS` is set,
        // leaving the daemon with no console so console-subsystem grandchildren
        // allocate visible console windows.
        super::reload::configure_windows_reload_handoff(&mut command, request_id);
        command.creation_flags(CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW);
    }
    apply_verified_candidate_runtime_env(&mut command, verified);
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    command
}

/// This fence is deliberately synchronous: no lock is retained over a reply,
/// checkpoint, logging call, or other operation that could publish a bus event.
#[cfg(unix)]
fn replace_after_delivery_checkpoint(
    command: &mut std::process::Command,
    checkpoint: usize,
    prepared: &PreparedUpgrade,
) -> Result<std::io::Error> {
    reverify_managed_upgrade_candidate(&prepared.verified)
        .context("candidate changed while notifying the client")?;
    let _publication = crate::bus::Bus::global()
        .try_runtime_delivery_idle(checkpoint)
        .context("completion events are still queued or being delivered")?;
    // The shared replace_process helper logs on failure. Logging hooks may
    // publish bus events, so use raw exec while holding the publication fence.
    use std::os::unix::process::CommandExt;
    Ok(command.exec())
}

#[cfg(windows)]
fn spawn_windows_after_delivery_checkpoint(
    command: &mut std::process::Command,
    checkpoint: usize,
    prepared: &PreparedUpgrade,
) -> Result<Option<std::io::Error>> {
    reverify_managed_upgrade_candidate(&prepared.verified)
        .context("candidate changed while notifying the client")?;
    let _publication = crate::bus::Bus::global()
        .try_runtime_delivery_idle(checkpoint)
        .context("completion events are still queued or being delivered")?;
    match command.spawn() {
        Ok(_child) => Ok(None),
        Err(error) => Ok(Some(error)),
    }
}

type SessionIndex = std::collections::HashMap<String, Arc<Mutex<crate::agent::Agent>>>;

fn checkpoint_sessions(
    sessions: &super::SessionAgents,
) -> Result<(
    tokio::sync::RwLockReadGuard<'_, SessionIndex>,
    Vec<tokio::sync::OwnedMutexGuard<crate::agent::Agent>>,
)> {
    ensure!(
        !crate::tool::sdk::callback_in_progress(),
        "an app is still answering a tool call"
    );
    let index = sessions.try_read().context("session index is changing")?;
    let mut agents = Vec::with_capacity(index.len());
    for agent in index.values() {
        agents.push(
            agent
                .clone()
                .try_lock_owned()
                .map_err(|_| anyhow::anyhow!("a session is busy"))?,
        );
    }
    let started = std::time::Instant::now();
    for agent in &mut agents {
        agent.checkpoint_idle_runtime_upgrade()?;
        ensure!(
            started.elapsed() < Duration::from_secs(1),
            "session checkpoint budget exhausted; retry later"
        );
    }
    Ok((index, agents))
}

#[cfg(all(test, unix))]
#[path = "runtime_upgrade_tests.rs"]
mod tests;
