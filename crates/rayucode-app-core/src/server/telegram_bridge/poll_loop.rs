use super::*;

pub(in crate::server) async fn run(
    socket: PathBuf,
    sessions: SessionAgents,
    client_connections: Arc<RwLock<HashMap<String, ClientConnectionInfo>>>,
    swarm_members: Arc<RwLock<HashMap<String, SwarmMember>>>,
    server_name: String,
) {
    let _guard = BridgeTaskGuard;
    mark_bridge_spawned();
    crate::logging::info("Telegram remote bridge started");
    let mut last_skip_reason: Option<&'static str> = None;
    loop {
        let outcome = async {
            let Some(link) = telegram_remote::load()? else {
                BRIDGE_POLLING_ACTIVE.store(false, Ordering::Relaxed);
                set_last_error(None);
                last_skip_reason = None;
                return Ok(());
            };
            if link.expired() {
                BRIDGE_POLLING_ACTIVE.store(false, Ordering::Relaxed);
                if last_skip_reason != Some("expired") {
                    crate::logging::info(
                        "Telegram remote bridge idle: pending pairing expired",
                    );
                    last_skip_reason = Some("expired");
                }
                return Ok(());
            }
            if !link.active_account() {
                // Never hold `telegram-remote.poll.lock` when this daemon
                // cannot authenticate for the active link, so a signed-in
                // product daemon can take leadership promptly.
                BRIDGE_POLLING_ACTIVE.store(false, Ordering::Relaxed);
                if last_skip_reason != Some("inactive_account") {
                    crate::logging::info(
                        "Telegram remote bridge idle: linked Rayu account is not signed in",
                    );
                    last_skip_reason = Some("inactive_account");
                }
                return Ok(());
            }
            let Some(_leader) = telegram_remote::claim_polling()? else {
                BRIDGE_POLLING_ACTIVE.store(false, Ordering::Relaxed);
                if last_skip_reason != Some("lock_held") {
                    crate::logging::info(
                        "Telegram remote bridge standby: another daemon holds telegram-remote.poll.lock",
                    );
                    last_skip_reason = Some("lock_held");
                }
                return Ok(());
            };
            last_skip_reason = None;
            BRIDGE_POLLING_ACTIVE.store(true, Ordering::Relaxed);
            let res = Bridge::run(
                socket.clone(),
                sessions.clone(),
                client_connections.clone(),
                swarm_members.clone(),
                link,
                server_name.clone(),
            )
            .await;
            BRIDGE_POLLING_ACTIVE.store(false, Ordering::Relaxed);
            res
        }
        .await;
        if let Err(error) = outcome {
            let msg = format!("{error}");
            set_last_error(Some(msg.clone()));
            crate::logging::warn(&format!("Telegram remote: {msg}"));
        }
        tokio::select! {
            _ = tokio::time::sleep(INBOUND_WAIT) => {}
            _ = BRIDGE_WAKE.notified() => {}
        }
    }
}

/// True when the Telegram polling bridge is spawned on this daemon process,
/// actively polling in this process, or actively polling in another daemon
/// sharing the same `RAYU_HOME` (advisory `telegram-remote.poll.lock` held).
pub(in crate::server) fn is_polling_active_or_spawned() -> bool {
    if BRIDGE_TASK_SPAWNED.load(Ordering::Relaxed) || BRIDGE_POLLING_ACTIVE.load(Ordering::Relaxed)
    {
        return true;
    }
    matches!(telegram_remote::claim_polling(), Ok(None))
}

pub(super) async fn poll(
    transport: Transport,
    mut cursor: Cursor,
    send: mpsc::Sender<Batch>,
) -> Result<()> {
    let mut backoff = 1;
    loop {
        cursor = cursor.for_poll(&transport.mode, chrono::Utc::now().timestamp());
        match transport.updates(cursor.after, 18).await {
            Ok((linked, mut updates)) => {
                set_last_error(None);
                updates.sort_by_key(|update| update.id);
                let (ack, received) = tokio::sync::oneshot::channel();
                if send
                    .send(Batch {
                        linked,
                        updates,
                        cursor,
                        ack,
                    })
                    .await
                    .is_err()
                {
                    return Ok(());
                }
                let Ok(next) = received.await else {
                    return Ok(());
                };
                cursor = next;
                backoff = 1;
            }
            Err(error) => {
                let response = error.downcast_ref::<PollFailure>();
                let wait = response
                    .and_then(|response| response.retry_after)
                    .unwrap_or_else(|| {
                        if response.is_some_and(|error| error.status == 409) {
                            60
                        } else {
                            backoff
                        }
                    });
                let msg = format!("Telegram polling paused: {error}");
                set_last_error(Some(msg.clone()));
                crate::logging::warn(&msg);
                tokio::select! {
                    _ = tokio::time::sleep(Duration::from_secs(wait.clamp(1, 300))) => {}
                    _ = BRIDGE_WAKE.notified() => {}
                }
                backoff = (backoff * 2).min(30);
            }
        }
    }
}

pub(in crate::server) fn keeps_daemon_alive() -> bool {
    telegram_remote::load()
        .is_ok_and(|link| link.is_some_and(|link| !link.expired() && link.active_account()))
}

pub(in crate::server) fn enabled(socket: &Path) -> bool {
    crate::server::socket::is_shared_socket(socket)
        && crate::server::lifecycle::temporary_server_policy_from_env().is_none()
}

/// Resolve a human-readable host name for Mini App device registration across
/// Linux (systemd often unsets `HOSTNAME`), macOS, and Windows (`COMPUTERNAME`).
pub(super) fn resolve_device_hostname() -> String {
    #[cfg(unix)]
    {
        let mut buf = [0u8; 256];
        // SAFETY: `buf` is valid writable storage of `buf.len()` bytes.
        let rc = unsafe { libc::gethostname(buf.as_mut_ptr().cast(), buf.len()) };
        if rc == 0 {
            let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
            if let Ok(name) = std::str::from_utf8(&buf[..end]) {
                let trimmed = name.trim();
                if !trimmed.is_empty() {
                    return trimmed.to_owned();
                }
            }
        }
    }
    for key in ["HOSTNAME", "COMPUTERNAME"] {
        if let Ok(val) = std::env::var(key) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return trimmed.to_owned();
            }
        }
    }
    #[cfg(unix)]
    if let Ok(content) = std::fs::read_to_string("/etc/hostname") {
        let trimmed = content.trim();
        if !trimmed.is_empty() {
            return trimmed.to_owned();
        }
    }
    "RayuCode".into()
}
