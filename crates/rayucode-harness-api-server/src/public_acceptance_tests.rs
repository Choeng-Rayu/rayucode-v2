use super::*;
use serde_json::json;
use std::ffi::OsString;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::net::{UnixListener, UnixStream};

#[tokio::test]
async fn local_product_handshake_distinguishes_unready_daemon_from_legacy_daemon() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("daemon.sock");
    let listener = UnixListener::bind(&path).unwrap();
    let (upgrade_tx, _upgrade_rx) = tokio::sync::mpsc::channel(1);
    let controller = std::sync::Arc::new(BridgeUpgradeController::new(upgrade_tx));
    let (config_tx, _) = tokio::sync::broadcast::channel(4);
    let product = if rayucode_base::product::Product::current().as_str() == "desktop" {
        "vscode"
    } else {
        "desktop"
    };

    for legacy in [false, true] {
        let (client, bridge) = tokio::io::duplex(4096);
        let (br, bw) = tokio::io::split(bridge);
        let task = tokio::spawn(run_bridge_stream_inner(
            br,
            bw,
            path.clone(),
            config_tx.clone(),
            Some(controller.clone()),
            DEFAULT_HELLO_HANDSHAKE_TIMEOUT,
        ));
        let (cr, mut cw) = tokio::io::split(client);
        write_json_line(
            &mut cw,
            &json!({"v":1,"id":1,"req":"hello","min_version":1,"max_version":1,"product":product}),
        )
        .await
        .unwrap();
        let (_native, _) = listener.accept().await.unwrap();
        let (probe, _) = listener.accept().await.unwrap();
        let mut probe = BufReader::new(probe);
        let mut ping = String::new();
        probe.read_line(&mut ping).await.unwrap();
        if legacy {
            write_json_line(probe.get_mut(), &json!({"type":"pong","id":0}))
                .await
                .unwrap();
        }
        drop(probe);

        let mut reader = BufReader::new(cr).lines();
        let line = reader.next_line().await.unwrap().unwrap();
        let reply: Value = serde_json::from_str(&line).unwrap();
        if legacy {
            assert_eq!(reply["ev"], "hello_ok");
        } else {
            assert_eq!(reply["ev"], "error");
            assert_eq!(reply["code"], "busy");
        }
        task.abort();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn stdio_stream_handshake_ping_and_eof() {
    let path = std::env::temp_dir().join(format!(
        "rayu-stdio-{}-{}.sock",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let listener = UnixListener::bind(&path).unwrap();
    let (client, bridge) = tokio::io::duplex(4096);
    let (read, write) = tokio::io::split(bridge);
    let task = tokio::spawn(run_bridge_stream(read, write, path.clone()));
    let (client_read, mut client_write) = tokio::io::split(client);
    let mut reader = BufReader::new(client_read);
    write_json_line(
        &mut client_write,
        &json!({"v":1,"id":1,"req":"hello","min_version":1,"max_version":1,"client":"stdio-test"}),
    )
    .await
    .unwrap();
    let (_daemon, _) = listener.accept().await.unwrap();
    let mut line = String::new();
    reader.read_line(&mut line).await.unwrap();
    let hello_reply: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(hello_reply["ev"], "hello_ok");
    assert!(
        hello_reply["capabilities"]
            .as_array()
            .is_some_and(|caps| caps.iter().any(|cap| cap == "file_changes"))
    );
    write_json_line(&mut client_write, &json!({"v":1,"id":2,"req":"ping"}))
        .await
        .unwrap();
    line.clear();
    reader.read_line(&mut line).await.unwrap();
    let pong: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(pong["ev"], "pong");
    assert_eq!(pong["reply_to"], 2);
    drop(client_write);
    drop(reader);
    tokio::time::timeout(std::time::Duration::from_secs(2), task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    drop(listener);
    let _ = std::fs::remove_file(path);
}

#[tokio::test]
async fn stdio_does_not_confirm_handshake_when_native_daemon_is_missing() {
    let (mut client, bridge) = tokio::io::duplex(4096);
    let (read, write) = tokio::io::split(bridge);
    let task = tokio::spawn(run_bridge_stream(
        read,
        write,
        PathBuf::from("/nonexistent-rayu-stdio-test/daemon.sock"),
    ));
    write_json_line(
        &mut client,
        &json!({"v":1,"id":1,"req":"hello","min_version":1,"max_version":1}),
    )
    .await
    .unwrap();
    let error = task.await.unwrap().unwrap_err();
    assert!(error.to_string().contains("connect legacy socket"));
}

struct RayuHomeGuard(Option<OsString>);

impl Drop for RayuHomeGuard {
    fn drop(&mut self) {
        match self.0.take() {
            Some(value) => unsafe { std::env::set_var("RAYU_HOME", value) },
            None => unsafe { std::env::remove_var("RAYU_HOME") },
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn public_socket_keeps_its_attachment_after_another_sessions_state() {
    let _home_lock = translate::rayu_home_test_lock();
    let root = std::env::temp_dir().join(format!(
        "rayu-api-attachment-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&root).unwrap();
    let previous_home = std::env::var_os("RAYU_HOME");
    unsafe { std::env::set_var("RAYU_HOME", &root) };
    let _home_guard = RayuHomeGuard(previous_home);
    let sessions = root.join("sessions");
    std::fs::create_dir_all(&sessions).unwrap();
    std::fs::write(
        sessions.join("session_alpha.json"),
        json!({"working_dir": "/workspace/alpha", "messages": []}).to_string(),
    )
    .unwrap();
    let api_path = root.join("api.sock");
    let legacy_path = root.join("legacy.sock");
    let legacy_listener = UnixListener::bind(&legacy_path).unwrap();

    let fake_daemon = tokio::spawn(async move {
        let (stream, _) = legacy_listener.accept().await.unwrap();
        let (read, mut write) = stream.into_split();
        let mut lines = BufReader::new(read).lines();
        let mut attached_state_id = None;
        while let Some(line) = lines.next_line().await.unwrap() {
            let request: Value = serde_json::from_str(&line).unwrap();
            match request["type"].as_str() {
                Some("state") if attached_state_id.is_none() => {
                    let id = request["id"].as_u64().unwrap();
                    attached_state_id = Some(id);
                    write_json_line(
                        &mut write,
                        &json!({"type":"state", "id":id, "session_id":"session_alpha"}),
                    )
                    .await
                    .unwrap();
                }
                Some("message") => {
                    assert_eq!(request["content"], "public boundary prompt");
                    return;
                }
                _ => {}
            }
            if attached_state_id.is_some() {
                write_json_line(
                    &mut write,
                    &json!({"type":"state", "id":999_999, "session_id":"session_beta"}),
                )
                .await
                .unwrap();
                attached_state_id = None;
            }
        }
        panic!("API connection closed before the message reached the attached session");
    });

    let bridge = tokio::spawn(run_bridge(api_path.clone(), legacy_path));
    let stream = loop {
        match UnixStream::connect(&api_path).await {
            Ok(stream) => break stream,
            Err(_) => tokio::task::yield_now().await,
        }
    };
    let (read, mut write) = stream.into_split();
    let mut replies = BufReader::new(read).lines();
    for request in [
        json!({"id":1, "req":"hello", "min_version":1, "max_version":1, "client":"acceptance-test"}),
        json!({"id":2, "req":"attach_session", "session_id":"session_alpha"}),
    ] {
        write_json_line(&mut write, &request).await.unwrap();
        replies
            .next_line()
            .await
            .unwrap()
            .expect("public API reply");
    }
    write_json_line(
        &mut write,
        &json!({"id":3, "req":"send_message", "session_id":"session_alpha", "content":"public boundary prompt"}),
    )
    .await
    .unwrap();

    tokio::time::timeout(std::time::Duration::from_secs(2), fake_daemon)
        .await
        .expect("message should cross the API/legacy boundary")
        .unwrap();
    bridge.abort();
    let _ = std::fs::remove_dir_all(root);
}
