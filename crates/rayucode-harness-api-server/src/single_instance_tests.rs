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
