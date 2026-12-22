use super::reload_handoff::{
    ReloadMarkerStatus, build_bridge_self_upgrade_command, connect_legacy_with_reload_wait_timeout,
    inspect_reload_marker, run_catchup_bridge_upgrade_with_candidate,
};
use super::{
    BridgeUpgradeController, DEFAULT_HELLO_HANDSHAKE_TIMEOUT, cache_daemon_capabilities,
    cached_daemon_capabilities_entry, invalidate_daemon_caches, run_bridge_stream_inner,
    write_json_line,
};
use rayucode_harness_api::ServerFrame;
use serde_json::{Value, json};
use std::os::unix::fs::PermissionsExt;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::net::UnixListener;

fn write_reload_marker(dir: &std::path::Path, phase: &str, pid: u32) {
    let marker = dir.join("rayu.reload");
    let body = json!({
        "request_id": "test_reload",
        "hash": "abc123",
        "phase": phase,
        "pid": pid,
        "timestamp": "2026-12-21T00:00:00Z",
    });
    std::fs::write(marker, body.to_string()).unwrap();
}

fn make_verified_candidate(
    builds_root: &std::path::Path,
    version: &str,
) -> rayucode_build_support::VerifiedUpgradeCandidate {
    let ver_dir = builds_root.join("versions").join(version);
    std::fs::create_dir_all(&ver_dir).unwrap();
    std::fs::set_permissions(builds_root, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::set_permissions(
        builds_root.join("versions"),
        std::fs::Permissions::from_mode(0o700),
    )
    .unwrap();
    std::fs::set_permissions(&ver_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    let bin = ver_dir.join(rayucode_build_support::binary_name());
    std::fs::write(&bin, b"\x7fELFfixture-upgrade-bin").unwrap();
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o700)).unwrap();
    rayucode_build_support::write_version_sha256_manifest(&ver_dir, &bin).unwrap();
    rayucode_build_support::verify_managed_upgrade_candidate_in(builds_root, &bin).unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn hello_waits_for_active_reload_marker_until_daemon_rebinds() {
    let dir = tempfile::tempdir().unwrap();
    let legacy_path = dir.path().join("rayu.sock");
    write_reload_marker(dir.path(), "starting", std::process::id());

    let bind_path = legacy_path.clone();
    let daemon_task = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(180)).await;
        let listener = UnixListener::bind(&bind_path).unwrap();
        write_reload_marker(
            bind_path.parent().unwrap(),
            "socket_ready",
            std::process::id(),
        );
        // Accept primary client stream and capability probe.
        for _ in 0..2 {
            let Ok((mut stream, _)) =
                tokio::time::timeout(Duration::from_secs(3), listener.accept())
                    .await
                    .unwrap()
            else {
                break;
            };
            tokio::spawn(async move {
                let mut reader = BufReader::new(&mut stream);
                let mut line = String::new();
                if reader.read_line(&mut line).await.unwrap_or(0) > 0
                    && let Ok(req) = serde_json::from_str::<Value>(&line)
                    && req["type"] == "ping"
                {
                    let _ = write_json_line(
                        reader.get_mut(),
                        &json!({
                            "type": "pong",
                            "id": req["id"],
                            "capabilities": ["shared_daemon_v1", "multi_product_sessions"]
                        }),
                    )
                    .await;
                }
            });
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    });

    let (client, bridge) = tokio::io::duplex(64 * 1024);
    let (br, bw) = tokio::io::split(bridge);
    let (config_tx, _) = tokio::sync::broadcast::channel::<ServerFrame>(8);
    let (upgrade_tx, _upgrade_rx) = tokio::sync::mpsc::channel(1);
    let controller = std::sync::Arc::new(BridgeUpgradeController::new(upgrade_tx));
    let bridge_task = tokio::spawn(run_bridge_stream_inner(
        br,
        bw,
        legacy_path.clone(),
        config_tx,
        Some(controller),
        DEFAULT_HELLO_HANDSHAKE_TIMEOUT,
    ));

    let (cr, mut cw) = tokio::io::split(client);
    let mut reader = BufReader::new(cr);
    write_json_line(
        &mut cw,
        &json!({"v":1,"id":1,"req":"hello","min_version":1,"max_version":1,"client":"rayucode-vscode","product":"vscode"}),
    )
    .await
    .unwrap();

    let mut line = String::new();
    tokio::time::timeout(Duration::from_secs(5), reader.read_line(&mut line))
        .await
        .expect("hello must succeed once reloading daemon binds")
        .unwrap();
    let reply: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(reply["ev"], "hello_ok");
    let caps = reply["capabilities"].as_array().unwrap();
    assert!(caps.iter().any(|c| c == "shared_daemon_v1"));
    assert!(caps.iter().any(|c| c == "product:vscode"));

    drop(cw);
    drop(reader);
    let _ = tokio::time::timeout(Duration::from_secs(2), bridge_task).await;
    daemon_task.await.unwrap();
}

#[tokio::test]
async fn connect_legacy_fails_promptly_when_reload_marker_is_absent_or_failed() {
    let dir = tempfile::tempdir().unwrap();
    let legacy_path = dir.path().join("rayu.sock");

    let start = std::time::Instant::now();
    assert!(
        connect_legacy_with_reload_wait_timeout(&legacy_path, Duration::from_secs(5))
            .await
            .is_err()
    );
    assert!(
        start.elapsed() < Duration::from_millis(500),
        "absent reload marker should fail immediately"
    );

    write_reload_marker(dir.path(), "failed", std::process::id());
    assert_eq!(
        inspect_reload_marker(&legacy_path, Duration::from_secs(30)),
        ReloadMarkerStatus::Failed
    );
    let start = std::time::Instant::now();
    assert!(
        connect_legacy_with_reload_wait_timeout(&legacy_path, Duration::from_secs(5))
            .await
            .is_err()
    );
    assert!(
        start.elapsed() < Duration::from_millis(500),
        "failed reload marker should fail immediately"
    );
}

struct RayuHomeGuard(Option<std::ffi::OsString>);

impl Drop for RayuHomeGuard {
    fn drop(&mut self) {
        match self.0.take() {
            Some(val) => unsafe { std::env::set_var("RAYU_HOME", val) },
            None => unsafe { std::env::remove_var("RAYU_HOME") },
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn upgrade_runtime_flushes_reply_before_signaling_bridge_self_upgrade() {
    let _env_lock = crate::translate::rayu_home_test_lock();
    let temp = tempfile::tempdir().unwrap();
    let _home_guard = RayuHomeGuard(std::env::var_os("RAYU_HOME"));
    // SAFETY: serialized by `translate::rayu_home_test_lock`.
    unsafe {
        std::env::set_var("RAYU_HOME", temp.path());
    }
    let builds_root = temp.path().join("builds");
    let verified = make_verified_candidate(&builds_root, "99.0.0");

    let legacy_path = temp.path().join("rayu.sock");
    let listener = UnixListener::bind(&legacy_path).unwrap();
    let daemon_task = tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                let (r, mut w) = stream.into_split();
                let mut lines = BufReader::new(r).lines();
                let Some(Ok(first)) = lines.next_line().await.transpose() else {
                    return;
                };
                let req: Value = serde_json::from_str(&first).unwrap();
                match req["type"].as_str() {
                    Some("ping") => {
                        let _ = write_json_line(
                            &mut w,
                            &json!({
                                "type": "pong",
                                "id": req["id"],
                                "capabilities": ["shared_daemon_v1", "multi_product_sessions"]
                            }),
                        )
                        .await;
                    }
                    Some("upgrade_runtime") => {
                        let _ = write_json_line(
                            &mut w,
                            &json!({
                                "type": "reload_progress",
                                "step": "upgrading",
                                "message": "Applying newer runtime",
                                "success": true
                            }),
                        )
                        .await;
                    }
                    _ => {}
                }
            });
        }
    });

    let (client, bridge) = tokio::io::duplex(64 * 1024);
    let (br, bw) = tokio::io::split(bridge);
    let (config_tx, _) = tokio::sync::broadcast::channel::<ServerFrame>(8);
    let (upgrade_tx, mut upgrade_rx) = tokio::sync::mpsc::channel(1);
    let controller = std::sync::Arc::new(BridgeUpgradeController::new(upgrade_tx));
    let bridge_task = tokio::spawn(run_bridge_stream_inner(
        br,
        bw,
        legacy_path.clone(),
        config_tx,
        Some(controller),
        DEFAULT_HELLO_HANDSHAKE_TIMEOUT,
    ));

    let (cr, mut cw) = tokio::io::split(client);
    let mut reader = BufReader::new(cr);
    write_json_line(
        &mut cw,
        &json!({"v":1,"id":1,"req":"hello","min_version":1,"max_version":1,"client":"rayucode-vscode","product":"vscode"}),
    )
    .await
    .unwrap();
    let mut line = String::new();
    reader.read_line(&mut line).await.unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&line).unwrap()["ev"],
        "hello_ok"
    );

    // Issue upgrade_runtime. Verify the reply is delivered AND `upgrade_rx` has
    // NOT fired prematurely while the client still holds the socket open before
    // the grace window elapses (the pre-fix race signaled `upgrade_tx` before
    // `client_writer` flushed the reply).
    write_json_line(
        &mut cw,
        &json!({"v":1,"id":2,"req":"upgrade_runtime","candidate":verified.path.display().to_string()}),
    )
    .await
    .unwrap();

    line.clear();
    tokio::time::timeout(Duration::from_secs(3), reader.read_line(&mut line))
        .await
        .expect("client must receive UpgradeRuntimeResult before self-upgrade")
        .unwrap();
    let reply: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(reply["reply_to"], 2);
    assert_eq!(reply["ev"], "upgrade_runtime_result");
    assert_eq!(reply["status"], "upgrading");
    assert_eq!(reply["version"], "99.0.0");
    assert!(
        upgrade_rx.try_recv().is_err(),
        "bridge must not trigger exec() while client still holds socket open right after reading reply"
    );

    // Once client closes (just like VS Code does after reading `upgrading`),
    // `upgrade_rx` must fire immediately with the verified candidate.
    drop(cw);
    drop(reader);
    let signaled = tokio::time::timeout(Duration::from_secs(2), upgrade_rx.recv())
        .await
        .expect("bridge self-upgrade signal must arrive after reply flush")
        .expect("verified candidate");
    assert_eq!(signaled.version, "99.0.0");

    let _ = tokio::time::timeout(Duration::from_secs(2), bridge_task).await;
    daemon_task.abort();
}

#[test]
fn bridge_self_upgrade_command_sets_deferred_auth_and_clears_runtime_identity() {
    let dir = tempfile::tempdir().unwrap();
    let builds_root = dir.path().join("builds");
    let verified = make_verified_candidate(&builds_root, "3.0.120");
    let api_sock = dir.path().join("rayu-api.sock");
    let legacy_sock = dir.path().join("rayu.sock");

    let cmd = build_bridge_self_upgrade_command(&verified, &api_sock, &legacy_sock);
    let args: Vec<_> = cmd
        .get_args()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        args,
        vec![
            "--no-update",
            "api-bridge",
            "--api-socket",
            api_sock.to_string_lossy().as_ref()
        ]
    );
    let envs: std::collections::HashMap<_, _> = cmd
        .get_envs()
        .map(|(k, v)| (k.to_os_string(), v.map(|val| val.to_os_string())))
        .collect();
    assert_eq!(
        envs.get(std::ffi::OsStr::new("RAYU_DEFERRED_AUTH_BOOTSTRAP")),
        Some(&Some(std::ffi::OsString::from("1")))
    );
    assert_eq!(
        envs.get(std::ffi::OsStr::new("RAYU_SOCKET")),
        Some(&Some(legacy_sock.as_os_str().to_os_string()))
    );
    assert_eq!(
        envs.get(std::ffi::OsStr::new("RAYU_RUNTIME_RELEASE_SEMVER")),
        Some(&None)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn catchup_bridge_upgrade_signals_only_when_reloaded_daemon_is_unchanged_and_idle() {
    let dir = tempfile::tempdir().unwrap();
    let builds_root = dir.path().join("builds");
    let verified = make_verified_candidate(&builds_root, "99.0.1");

    // Case 1: Daemon reports "unchanged" (already upgraded and idle) -> triggers self-upgrade.
    {
        let legacy_path = dir.path().join("rayu-unchanged.sock");
        let listener = UnixListener::bind(&legacy_path).unwrap();
        let daemon = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut reader = BufReader::new(&mut stream);
            let mut line = String::new();
            reader.read_line(&mut line).await.unwrap();
            let req: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(req["type"], "upgrade_runtime");
            write_json_line(
                reader.get_mut(),
                &json!({"type":"reload_progress","step":"unchanged","message":"already newer"}),
            )
            .await
            .unwrap();
        });
        let (tx, mut rx) = tokio::sync::mpsc::channel(1);
        let ctl = BridgeUpgradeController::new(tx);
        assert!(
            run_catchup_bridge_upgrade_with_candidate(&legacy_path, verified.clone(), &ctl).await
        );
        let candidate = rx
            .try_recv()
            .expect("must schedule bridge catch-up upgrade");
        assert_eq!(candidate.version, "99.0.1");
        daemon.await.unwrap();
    }

    // Case 2: Daemon reports "busy" -> must NOT trigger bridge upgrade or trip cooldown.
    {
        let legacy_path = dir.path().join("rayu-busy.sock");
        let listener = UnixListener::bind(&legacy_path).unwrap();
        let daemon = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut reader = BufReader::new(&mut stream);
            let mut line = String::new();
            reader.read_line(&mut line).await.unwrap();
            write_json_line(
                reader.get_mut(),
                &json!({"type":"reload_progress","step":"busy","message":"turn running"}),
            )
            .await
            .unwrap();
        });
        let (tx, mut rx) = tokio::sync::mpsc::channel(1);
        let ctl = BridgeUpgradeController::new(tx);
        assert!(!run_catchup_bridge_upgrade_with_candidate(&legacy_path, verified, &ctl).await);
        assert!(rx.try_recv().is_err());
        assert!(ctl.cooldown_remaining().is_none());
        daemon.await.unwrap();
    }
}

#[test]
fn invalidate_daemon_caches_clears_cached_capabilities_immediately() {
    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("rayu-cache-test.sock");
    std::fs::write(&sock, b"").unwrap();
    cache_daemon_capabilities(&sock, &["shared_daemon_v1".to_string()]);
    assert!(cached_daemon_capabilities_entry(&sock).is_some());
    invalidate_daemon_caches(&sock);
    assert!(cached_daemon_capabilities_entry(&sock).is_none());
}

/// An automatic catch-up probe that makes an older idle daemon start upgrading
/// itself must not also move the bridge: only "unchanged" (daemon already
/// newer) schedules a bridge upgrade.
#[tokio::test(flavor = "multi_thread")]
async fn catchup_bridge_upgrade_ignores_upgrading_reply() {
    let dir = tempfile::tempdir().unwrap();
    let builds_root = dir.path().join("builds");
    let verified = make_verified_candidate(&builds_root, "99.0.2");
    let legacy_path = dir.path().join("rayu-upgrading.sock");
    let listener = UnixListener::bind(&legacy_path).unwrap();
    let daemon = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut reader = BufReader::new(&mut stream);
        let mut line = String::new();
        reader.read_line(&mut line).await.unwrap();
        write_json_line(
            reader.get_mut(),
            &json!({"type":"reload_progress","step":"upgrading","message":"upgrading"}),
        )
        .await
        .unwrap();
    });
    let (tx, mut rx) = tokio::sync::mpsc::channel(1);
    let ctl = BridgeUpgradeController::new(tx);
    assert!(!run_catchup_bridge_upgrade_with_candidate(&legacy_path, verified, &ctl).await);
    assert!(rx.try_recv().is_err());
    daemon.await.unwrap();
}
