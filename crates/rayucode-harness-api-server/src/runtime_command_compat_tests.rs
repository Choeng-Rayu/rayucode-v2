//! Runtime capability renegotiation through the real bridge stream and socket.
use super::*;
use serde_json::json;
use tokio::io::AsyncBufRead;
use tokio::net::UnixListener;

async fn next_json(reader: &mut (impl AsyncBufRead + Unpin)) -> Value {
    let mut line = String::new();
    tokio::time::timeout(
        std::time::Duration::from_secs(3),
        read_frame(reader, &mut line),
    )
    .await
    .expect("bridge fixture timed out")
    .unwrap();
    serde_json::from_str(&line).unwrap()
}

async fn reply_to(reader: &mut (impl AsyncBufRead + Unpin), id: u64) -> Value {
    loop {
        let frame = next_json(reader).await;
        if frame["reply_to"] == id {
            return frame;
        }
    }
}

async fn runtime_capability_case(initial_timeout: bool, refreshed_support: Option<bool>) {
    let root = std::env::temp_dir().join(format!(
        "rayu-runtime-capability-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&root).unwrap();
    let socket = root.join("daemon.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let (client, bridge) = tokio::io::duplex(8192);
    let (bridge_read, bridge_write) = tokio::io::split(bridge);
    let bridge_task = tokio::spawn(run_bridge_stream(bridge_read, bridge_write, socket));
    let (read, mut write) = tokio::io::split(client);
    let mut replies = BufReader::new(read);
    write_json_line(&mut write, &json!({"v":1,"id":1,"req":"hello","min_version":1,"max_version":1,"client":"rayucode-desktop-runtime-compat"})).await.unwrap();
    let (daemon, _) = listener.accept().await.unwrap();
    let (initial_probe, _) = listener.accept().await.unwrap();
    let mut initial_probe = BufReader::new(initial_probe);
    assert_eq!(
        next_json(&mut initial_probe).await,
        json!({"type":"ping","id":0})
    );
    if !initial_timeout {
        write_json_line(initial_probe.get_mut(), &json!({"type":"pong","id":0}))
            .await
            .unwrap();
    }
    // Keep the unanswered probe alive until the actual 500ms deadline expires.
    let hello = reply_to(&mut replies, 1).await;
    assert_eq!(hello["ev"], "hello_ok");
    assert!(
        !hello["capabilities"]
            .as_array()
            .unwrap()
            .contains(&json!("runtime_commands"))
    );
    drop(initial_probe);

    let (daemon_read, mut daemon_write) = daemon.into_split();
    let mut daemon_read = BufReader::new(daemon_read);
    write_json_line(
        &mut write,
        &json!({"v":1,"id":2,"req":"attach_session","session_id":"compat-session"}),
    )
    .await
    .unwrap();
    let mut state_id = Value::Null;
    for expected in ["subscribe", "state", "get_model_catalog"] {
        let request = next_json(&mut daemon_read).await;
        assert_eq!(request["type"], expected);
        if expected == "state" {
            state_id = request["id"].clone();
        }
    }
    write_json_line(
        &mut daemon_write,
        &json!({"type":"state","id":state_id,"session_id":"compat-session"}),
    )
    .await
    .unwrap();
    assert_eq!(reply_to(&mut replies, 2).await["ev"], "attached");

    // This can mutate runtime state. It must be forwarded at most once, never
    // converted to a model prompt, and never replace the session attachment.
    write_json_line(&mut write, &json!({"v":1,"id":3,"req":"runtime_command","session_id":"compat-session","command":"memory","args":["off"]})).await.unwrap();
    let (refresh_probe, _) = listener.accept().await.unwrap();
    let mut refresh_probe = BufReader::new(refresh_probe);
    assert_eq!(
        next_json(&mut refresh_probe).await,
        json!({"type":"ping","id":0})
    );
    if let Some(supported) = refreshed_support {
        let capabilities = if supported {
            vec!["runtime_commands"]
        } else {
            vec![]
        };
        write_json_line(
            refresh_probe.get_mut(),
            &json!({"type":"pong","id":0,"capabilities":capabilities}),
        )
        .await
        .unwrap();
    }
    if refreshed_support == Some(true) {
        let command = next_json(&mut daemon_read).await;
        assert_eq!(command["type"], "runtime_command");
        assert_eq!(command["command"], "memory");
        assert_eq!(command["args"], json!(["off"]));
        assert!(command.get("content").is_none());
        write_json_line(&mut daemon_write, &json!({"type":"runtime_command_result","id":command["id"],"command":"memory","data":{"enabled":false},"message":"Memory off"})).await.unwrap();
    }
    let output = reply_to(&mut replies, 3).await;
    assert_eq!(output["reply_to"], 3);
    match refreshed_support {
        Some(true) => {
            assert_eq!(output["ev"], "runtime_command_result");
            assert_eq!(output["session_id"], "compat-session");
            assert_eq!(output["data"], json!({"enabled":false}));
        }
        Some(false) => {
            assert_eq!(output["code"], "unknown_request");
            assert!(
                output["message"]
                    .as_str()
                    .unwrap()
                    .contains("rayu server reload")
            );
            assert!(output["message"].as_str().unwrap().contains("runtime host"));
            assert!(
                output["message"]
                    .as_str()
                    .unwrap()
                    .contains("When active work has finished")
            );
        }
        None => {
            assert_eq!(output["code"], "internal");
            assert!(
                output["message"]
                    .as_str()
                    .unwrap()
                    .contains("capability probe failed")
            );
            assert!(output["message"].as_str().unwrap().contains("not executed"));
        }
    }
    drop(refresh_probe);

    // The same attached native stream is still live, with no duplicate
    // mutation, subscribe, detach, or model-message request ahead of the ping.
    write_json_line(&mut write, &json!({"v":1,"id":4,"req":"ping"}))
        .await
        .unwrap();
    let ping = next_json(&mut daemon_read).await;
    assert_eq!(ping["type"], "ping");
    write_json_line(&mut daemon_write, &json!({"type":"pong","id":ping["id"]}))
        .await
        .unwrap();
    assert_eq!(reply_to(&mut replies, 4).await["ev"], "pong");
    write_json_line(
        &mut daemon_write,
        &json!({"type":"text_delta","text":"active turn survived"}),
    )
    .await
    .unwrap();
    let delta = next_json(&mut replies).await;
    assert_eq!(delta["ev"], "text_delta");
    assert_eq!(delta["session_id"], "compat-session");
    assert_eq!(delta["text"], "active turn survived");

    write.shutdown().await.unwrap();
    bridge_task.await.unwrap().unwrap();
    drop(listener);
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn runtime_commands_recover_from_a_timed_out_hello_probe_without_reattaching() {
    runtime_capability_case(true, Some(true)).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn runtime_commands_refresh_an_old_capability_snapshot_without_replaying_mutations() {
    runtime_capability_case(false, Some(true)).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn runtime_commands_keep_older_daemons_connected_and_explain_safe_upgrade() {
    runtime_capability_case(false, Some(false)).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn runtime_commands_distinguish_probe_failure_from_unsupported_runtime() {
    runtime_capability_case(false, None).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn bidirectional_burst_between_client_and_daemon_never_deadlocks_bridge() {
    let root = std::env::temp_dir().join(format!(
        "rayu-bridge-deadlock-repro-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&root).unwrap();
    let socket = root.join("daemon.sock");
    let listener = UnixListener::bind(&socket).unwrap();

    let (client, bridge) = tokio::io::duplex(64 * 1024);
    let (bridge_read, bridge_write) = tokio::io::split(bridge);
    let bridge_task = tokio::spawn(run_bridge_stream(bridge_read, bridge_write, socket));
    let (client_read, mut client_write) = tokio::io::split(client);
    let mut client_replies = BufReader::new(client_read);

    write_json_line(
        &mut client_write,
        &json!({"v":1,"id":1,"req":"hello","min_version":1,"max_version":1,"client":"rayucode-vscode-burst"}),
    )
    .await
    .unwrap();
    let (daemon, _) = listener.accept().await.unwrap();
    let (initial_probe, _) = listener.accept().await.unwrap();
    let mut initial_probe = BufReader::new(initial_probe);
    let _ = next_json(&mut initial_probe).await;
    write_json_line(
        initial_probe.get_mut(),
        &json!({"type":"pong","id":0,"capabilities":["persistent_control_stream","shared_daemon"]}),
    )
    .await
    .unwrap();
    drop(initial_probe);
    assert_eq!(reply_to(&mut client_replies, 1).await["ev"], "hello_ok");

    // Attach a session so subsequent client requests forward over the persistent
    // legacy Unix socket to the daemon rather than being answered locally.
    let (daemon_read, mut daemon_write) = daemon.into_split();
    let mut daemon_reader = BufReader::new(daemon_read);
    write_json_line(
        &mut client_write,
        &json!({"v":1,"id":2,"req":"attach_session","session_id":"burst-session"}),
    )
    .await
    .unwrap();
    let mut state_id = Value::Null;
    for expected in ["subscribe", "state", "get_model_catalog"] {
        let request = next_json(&mut daemon_reader).await;
        assert_eq!(request["type"], expected);
        if expected == "state" {
            state_id = request["id"].clone();
        }
    }
    write_json_line(
        &mut daemon_write,
        &json!({"type":"state","id":state_id,"session_id":"burst-session"}),
    )
    .await
    .unwrap();
    assert_eq!(reply_to(&mut client_replies, 2).await["ev"], "attached");

    // Simulate a single-loop daemon that synchronously writes a large event
    // reply per request on the Unix socket before reading the next request.
    // Sending 300 x 2 KiB requests (~600 KiB > 213 KiB Unix SendQ) while the
    // daemon replies with 300 x 4 KiB events (~1.2 MiB > 213 KiB Unix SendQ)
    // saturates BOTH socket buffers simultaneously.
    let burst_count: u64 = 300;
    let pad = "x".repeat(4096);
    let daemon_task = tokio::spawn(async move {
        let mut handled = 0u64;
        while handled < burst_count {
            let mut line = String::new();
            let n = read_frame(&mut daemon_reader, &mut line).await.unwrap();
            if n == 0 {
                break;
            }
            let req: Value = serde_json::from_str(&line).unwrap();
            let req_id = req["id"].as_u64().unwrap_or(0);
            write_json_line(
                &mut daemon_write,
                &json!({"type":"text_delta","text":pad}),
            )
            .await
            .unwrap();
            write_json_line(&mut daemon_write, &json!({"type":"ack","id":req_id}))
                .await
                .unwrap();
            handled += 1;
        }
        // Keep `daemon_write` alive until caller finishes reading replies.
        (handled, daemon_write)
    });

    let sender = tokio::spawn(async move {
        let req_pad = "r".repeat(2048);
        for i in 0..burst_count {
            write_json_line(
                &mut client_write,
                &json!({"v":1,"id":100 + i,"req":"send_message","session_id":"burst-session","content":req_pad}),
            )
            .await
            .unwrap();
        }
        client_write
    });

    let receiver = tokio::spawn(async move {
        let mut received_deltas = 0u64;
        while received_deltas < burst_count {
            let frame = next_json(&mut client_replies).await;
            if frame["ev"] == "text_delta" {
                received_deltas += 1;
            }
        }
        received_deltas
    });

    let (client_write, received_deltas, (handled, daemon_write)) =
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            let w = sender.await.unwrap();
            let r = receiver.await.unwrap();
            let h = daemon_task.await.unwrap();
            (w, r, h)
        })
        .await
        .expect("bidirectional burst deadlocked the api-bridge socket!");

    assert_eq!(received_deltas, burst_count);
    assert_eq!(handled, burst_count);
    drop(client_write);
    drop(daemon_write);
    let _ = bridge_task.await;
    let _ = std::fs::remove_dir_all(root);
}
