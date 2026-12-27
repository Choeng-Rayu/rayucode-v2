use super::*;

#[cfg(unix)]
#[tokio::test]
async fn session_cancel_immediately_unblocks_pending_permission_with_deny() {
    use tokio::io::duplex;

    let (client_in, runtime_out) = duplex(64 * 1024);
    let (runtime_in, mut client_out) = duplex(64 * 1024);
    let (daemon_client_side, daemon_server_side) = tokio::net::UnixStream::pair().unwrap();
    let (daemon_r, daemon_w) = daemon_client_side.into_split();

    let runtime = AcpRuntime::with_writer(
        runtime_out,
        AcpProfile::Standard,
        ProviderChoice::Claude,
        None,
        None,
    );
    let session = DaemonSession::new("ses_cancel".into(), daemon_r, daemon_w, 10)
        .with_working_dir(PathBuf::from("/workspace"));
    runtime
        .sessions
        .lock()
        .await
        .insert("ses_cancel".into(), Arc::new(session));

    let runtime_task = tokio::spawn(async move {
        runtime.run_on_io(BufReader::new(runtime_in)).await.unwrap();
    });

    let daemon_task = tokio::spawn(async move {
        let (sr, mut sw) = daemon_server_side.into_split();
        let mut sr = BufReader::new(sr);
        let mut line = String::new();

        // Receive Message, emit Ack + PermissionRequest.
        sr.read_line(&mut line).await.unwrap();
        let Request::Message { id: prompt_id, .. } = serde_json::from_str(&line).unwrap() else {
            panic!("expected Message");
        };
        for ev in [
            ServerEvent::Ack { id: prompt_id },
            ServerEvent::PermissionRequest {
                session_id: "ses_cancel".into(),
                request_id: "perm_cancel".into(),
                tool_name: "bash".into(),
                description: "Run dangerous cmd".into(),
                input: json!({ "command": "rm -rf /tmp/x" }),
                risk_tier: Some("confirm".into()),
                origin_session_id: None,
            },
        ] {
            sw.write_all(format!("{}\n", serde_json::to_string(&ev).unwrap()).as_bytes())
                .await
                .unwrap();
        }

        // Expect BOTH Cancel and PermissionResponse(Deny) (in either order).
        let mut saw_deny = false;
        let mut saw_cancel = false;
        while !(saw_deny && saw_cancel) {
            line.clear();
            sr.read_line(&mut line).await.unwrap();
            match serde_json::from_str::<Request>(&line).unwrap() {
                Request::PermissionResponse {
                    id,
                    decision: PermissionDecision::Deny,
                    ..
                } => {
                    saw_deny = true;
                    let ack = ServerEvent::Ack { id };
                    sw.write_all(format!("{}\n", serde_json::to_string(&ack).unwrap()).as_bytes())
                        .await
                        .unwrap();
                }
                Request::Cancel { .. } => {
                    saw_cancel = true;
                }
                other => panic!(
                    "unexpected daemon request: {}",
                    serde_json::to_string(&other).unwrap()
                ),
            }
        }
        for ev in [
            ServerEvent::Interrupted,
            ServerEvent::Done { id: prompt_id },
        ] {
            sw.write_all(format!("{}\n", serde_json::to_string(&ev).unwrap()).as_bytes())
                .await
                .unwrap();
        }
    });

    let mut client_reader = BufReader::new(client_in);
    let read_msg = async |reader: &mut BufReader<tokio::io::DuplexStream>| -> Value {
        let mut line = String::new();
        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            reader.read_line(&mut line),
        )
        .await
        .expect("client read timeout")
        .unwrap();
        serde_json::from_str(&line).unwrap()
    };

    // Start prompt; when permission prompt arrives, send session/cancel notification instead of replying!
    let prompt_req = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "session/prompt",
        "params": {
            "sessionId": "ses_cancel",
            "prompt": [{ "type": "text", "text": "do risky thing" }]
        }
    });
    client_out
        .write_all(format!("{prompt_req}\n").as_bytes())
        .await
        .unwrap();

    let perm_req = read_msg(&mut client_reader).await;
    assert_eq!(perm_req["method"], "session/request_permission");

    let cancel_notif = json!({
        "jsonrpc": "2.0",
        "method": "session/cancel",
        "params": { "sessionId": "ses_cancel" }
    });
    client_out
        .write_all(format!("{cancel_notif}\n").as_bytes())
        .await
        .unwrap();

    let prompt_resp = read_msg(&mut client_reader).await;
    assert_eq!(prompt_resp["id"], 1);
    assert_eq!(prompt_resp["result"]["stopReason"], "cancelled");

    drop(client_out);
    daemon_task.await.unwrap();
    runtime_task.await.unwrap();
}
