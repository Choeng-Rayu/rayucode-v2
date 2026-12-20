use super::*;
use crate::message::{ContentBlock, Message, StreamEvent, ToolDefinition};
use crate::provider::EventStream;
use async_trait::async_trait;
use futures::stream;
use std::sync::atomic::AtomicUsize;

#[derive(Clone, Default)]
struct MidTurnAndSubcallProvider {
    calls: Arc<AtomicUsize>,
}

#[async_trait]
impl Provider for MidTurnAndSubcallProvider {
    async fn complete(
        &self,
        messages: &[Message],
        tools: &[ToolDefinition],
        system: &str,
        _: Option<&str>,
    ) -> Result<EventStream> {
        let call = self.calls.fetch_add(1, Ordering::SeqCst);
        let events = match call {
            // Round 0: emit a `batch` tool call with a `bash` subcall while the turn holds
            // the Agent mutex. While waiting on the permission response, the test will poll
            // lock-free runtime commands AND switch PermissionMode to Plan mid-turn!
            0 => {
                assert!(system.contains("The engine reports Auto-edit for this request."));
                assert!(
                    tools.iter().any(|t| t.name == "bash"),
                    "Round 0 in AcceptEdits mode must expose bash"
                );
                vec![
                    StreamEvent::ToolUseStart {
                        id: "call:colon:parent".into(),
                        name: "batch".into(),
                    },
                    StreamEvent::ToolInputDelta(
                        r#"{"intent":"subcall check","tool_calls":[{"tool":"bash","intent":"inspect","parameters":{"command":"ls -la","intent":"inspect"}}]}"#
                            .into(),
                    ),
                    StreamEvent::ToolUseEnd,
                    StreamEvent::MessageEnd {
                        stop_reason: Some("tool_use".into()),
                    },
                ]
            }
            // Round 1: after mid-turn `SetPermissionMode(Plan)`, `locked_tools` must have been
            // invalidated so `bash`/`edit`/`write` are hidden on the very next model round!
            1 => {
                assert_eq!(system.matches("## Plan Mode is active").count(), 1);
                assert!(
                    !tools
                        .iter()
                        .any(|t| matches!(t.name.as_str(), "bash" | "edit" | "write")),
                    "Mid-turn SetPermissionMode(Plan) must invalidate locked_tools before next round"
                );
                assert!(
                    messages.iter().flat_map(|m| &m.content).any(|block| {
                        matches!(
                            block,
                            ContentBlock::ToolResult { tool_use_id, content, .. }
                                if tool_use_id == "call:colon:parent"
                                    && content.contains("Denied by user")
                        )
                    }),
                    "batch subcall denial must be returned in tool result"
                );
                vec![
                    StreamEvent::TextDelta("subcall gated and mode updated".into()),
                    StreamEvent::MessageEnd {
                        stop_reason: Some("end_turn".into()),
                    },
                ]
            }
            _ => vec![
                StreamEvent::TextDelta("done".into()),
                StreamEvent::MessageEnd {
                    stop_reason: Some("end_turn".into()),
                },
            ],
        };
        Ok(Box::pin(stream::iter(events.into_iter().map(Ok))))
    }

    fn name(&self) -> &str {
        "v1-14-socket-test"
    }

    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(self.clone())
    }
}

struct TempHomeGuard {
    _dir: tempfile::TempDir,
    prev_home: Option<std::ffi::OsString>,
}

impl TempHomeGuard {
    fn new() -> Self {
        let dir = tempfile::TempDir::new().unwrap();
        let prev_home = std::env::var_os("RAYU_HOME");
        crate::env::set_var("RAYU_HOME", dir.path());
        Self {
            _dir: dir,
            prev_home,
        }
    }
}

impl Drop for TempHomeGuard {
    fn drop(&mut self) {
        if let Some(val) = &self.prev_home {
            crate::env::set_var("RAYU_HOME", val);
        } else {
            crate::env::remove_var("RAYU_HOME");
        }
    }
}

#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn live_turn_enforces_batch_subcall_risk_tier_allows_lock_free_runtime_commands_and_invalidates_tools_mid_turn()
 {
    use serde_json::json;

    let _lock = crate::storage::lock_test_env();
    let home = TempHomeGuard::new();
    let provider_template: Arc<dyn Provider> = Arc::new(MidTurnAndSubcallProvider::default());
    let sessions: SessionAgents =
        Arc::new(crate::server::SessionManager::from_agents(HashMap::new()));
    let (server_stream, client_stream) = crate::transport::Stream::pair().expect("socket pair");
    let server_task = tokio::spawn(handle_client(
        server_stream,
        Arc::clone(&sessions),
        broadcast::channel(8).0,
        provider_template,
        Arc::new(RwLock::new(false)),
        Arc::new(RwLock::new(String::new())),
        Arc::new(RwLock::new(0usize)),
        Arc::new(RwLock::new(HashMap::new())),
        Arc::new(RwLock::new(HashMap::new())),
        Arc::new(RwLock::new(HashMap::new())),
        Arc::new(RwLock::new(HashMap::new())),
        Arc::new(RwLock::new(HashMap::new())),
        Arc::new(RwLock::new(HashMap::new())),
        FileTouchService::new(),
        Arc::new(RwLock::new(HashMap::new())),
        Arc::new(RwLock::new(HashMap::new())),
        Arc::new(RwLock::new(ClientDebugState::default())),
        broadcast::channel(8).0,
        Arc::new(RwLock::new(std::collections::VecDeque::new())),
        Arc::new(std::sync::atomic::AtomicU64::new(0)),
        broadcast::channel(8).0,
        "rayu-test".to_string(),
        "T".to_string(),
        Arc::new(crate::mcp::SharedMcpPool::from_default_config()),
        Arc::new(RwLock::new(HashMap::new())),
        Arc::new(RwLock::new(HashMap::new())),
        AwaitMembersRuntime::default(),
        SwarmMutationRuntime::default(),
    ));

    let (client_reader, mut client_writer) = client_stream.into_split();
    let mut client_reader = BufReader::new(client_reader);

    async fn send(writer: &mut crate::transport::WriteHalf, value: serde_json::Value) {
        writer
            .write_all(format!("{value}\n").as_bytes())
            .await
            .unwrap();
    }
    async fn until(
        reader: &mut BufReader<crate::transport::ReadHalf>,
        predicate: impl Fn(&ServerEvent) -> bool,
    ) -> ServerEvent {
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let mut line = String::new();
                assert!(reader.read_line(&mut line).await.unwrap() > 0);
                let event: ServerEvent = serde_json::from_str(&line).unwrap();
                if predicate(&event) {
                    return event;
                }
            }
        })
        .await
        .expect("daemon event timeout")
    }

    // Subscribe with supports_permissions=true and switch to AcceptEdits.
    send(
        &mut client_writer,
        json!({
            "type": "subscribe",
            "id": 1,
            "working_dir": home._dir.path(),
            "supports_permissions": true,
        }),
    )
    .await;
    until(&mut client_reader, |e| {
        matches!(e, ServerEvent::Done { id: 1 })
    })
    .await;

    send(
        &mut client_writer,
        json!({"type": "set_permission_mode", "id": 2, "mode": "accept_edits"}),
    )
    .await;
    until(&mut client_reader, |e| {
        matches!(e, ServerEvent::Ack { id: 2 })
    })
    .await;

    // Start a live turn that requests a shell inspection through `batch`.
    send(
        &mut client_writer,
        json!({"type": "message", "id": 3, "content": "run batch"}),
    )
    .await;

    // The wrapper is coordination. The nested command must still prompt
    // with its own risk tier after the batch crosses the task boundary.
    let ServerEvent::PermissionRequest {
        session_id: sub_sid,
        request_id: bash_req_id,
        tool_name: bash_tool_name,
        risk_tier,
        ..
    } = until(&mut client_reader, |e| {
        matches!(e, ServerEvent::PermissionRequest { .. })
    })
    .await
    else {
        unreachable!();
    };
    assert_eq!(bash_tool_name, "bash");
    assert_eq!(risk_tier.as_deref(), Some("safe"));

    // While the turn STILL holds the Agent mutex waiting for `bash_req_id`:
    // 1. Poll lock-free runtime commands — NONE may fail with "Session is busy"!
    for (req_id, cmd, args) in [
        (10u64, "background", json!(["list"])),
        (11, "swarm", json!(["status"])),
        (12, "swarm", json!(["list"])),
        (13, "swarm", json!(["board"])),
        (14, "features", json!(["status"])),
        (15, "telegram", json!(["status"])),
        (16, "ambient", json!(["status"])),
        (17, "schedules", json!(["list"])),
        (18, "mcp", json!(["list"])),
        (19, "doctor", json!(["auth"])),
        (20, "overnight", json!(["list"])),
        (21, "session_search", json!(["nonexistent_token_xyz"])),
    ] {
        send(
            &mut client_writer,
            json!({
                "type": "runtime_command",
                "id": req_id,
                "command": cmd,
                "args": args,
            }),
        )
        .await;
        let ev = until(&mut client_reader, |e| {
            matches!(
                e,
                ServerEvent::RuntimeCommandResult { id, .. }
                    | ServerEvent::Error { id, .. }
                    if *id == req_id
            )
        })
        .await;
        match ev {
            ServerEvent::RuntimeCommandResult { data, .. } => {
                assert!(data.is_object(), "{cmd} should return JSON object mid-turn");
                if cmd == "swarm" {
                    assert!(data.get("members").is_some(), "swarm must expose members");
                    assert!(data.get("swarms").is_some(), "swarm must expose swarms");
                    assert!(data.get("board").is_some(), "swarm must expose board");
                    assert!(data.get("plans").is_some(), "swarm must expose plans");
                }
                if cmd == "session_search" {
                    assert!(
                        data.get("matches").is_some(),
                        "session_search must expose matches"
                    );
                    assert!(
                        data.get("results").is_some(),
                        "session_search must expose results"
                    );
                }
            }
            ServerEvent::Error { message, .. } => {
                panic!("lock-free runtime_command `{cmd}` failed mid-turn: {message}");
            }
            _ => unreachable!(),
        }
    }

    // 2. Switch permission mode mid-turn to `plan` (while Agent mutex is held).
    //    Round 1 in `MidTurnAndSubcallProvider` asserts that `locked_tools` was invalidated!
    send(
        &mut client_writer,
        json!({"type": "set_permission_mode", "id": 30, "mode": "plan"}),
    )
    .await;
    until(&mut client_reader, |e| {
        matches!(e, ServerEvent::Ack { id: 30 })
    })
    .await;

    // 3. Deny the pending bash subcall and verify the turn finishes cleanly through Round 1.
    send(
        &mut client_writer,
        json!({
            "type": "permission_response",
            "id": 31,
            "session_id": sub_sid,
            "request_id": bash_req_id,
            "decision": "deny",
        }),
    )
    .await;
    until(&mut client_reader, |e| {
        matches!(e, ServerEvent::Ack { id: 31 })
    })
    .await;
    until(&mut client_reader, |e| {
        matches!(e, ServerEvent::Done { id: 3 })
    })
    .await;

    drop(client_writer);
    drop(client_reader);
    tokio::time::timeout(Duration::from_secs(5), server_task)
        .await
        .expect("server task shutdown")
        .unwrap()
        .unwrap();
}

#[derive(Clone, Default)]
struct FileEditTurnProvider {
    calls: Arc<AtomicUsize>,
}

#[async_trait]
impl Provider for FileEditTurnProvider {
    async fn complete(
        &self,
        _messages: &[Message],
        _tools: &[ToolDefinition],
        _: &str,
        _: Option<&str>,
    ) -> Result<EventStream> {
        let call = self.calls.fetch_add(1, Ordering::SeqCst);
        let events = match call {
            0 => vec![
                StreamEvent::ToolUseStart {
                    id: "call_write_1".into(),
                    name: "write".into(),
                },
                StreamEvent::ToolInputDelta(
                    r#"{"file_path":"demo.txt","content":"line 1\nline 2\n"}"#.into(),
                ),
                StreamEvent::ToolUseEnd,
                StreamEvent::MessageEnd {
                    stop_reason: Some("tool_use".into()),
                },
            ],
            _ => vec![
                StreamEvent::TextDelta("Wrote demo.txt".into()),
                StreamEvent::MessageEnd {
                    stop_reason: Some("end_turn".into()),
                },
            ],
        };
        Ok(Box::pin(stream::iter(events.into_iter().map(Ok))))
    }

    fn name(&self) -> &str {
        "file-edit-turn-test"
    }

    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(self.clone())
    }
}

#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn file_changes_end_to_end_turn_history_diff_action_and_clear() {
    use serde_json::json;

    let _lock = crate::storage::lock_test_env();
    let home = TempHomeGuard::new();
    let ws = tempfile::tempdir().unwrap();
    let provider_template: Arc<dyn Provider> = Arc::new(FileEditTurnProvider::default());
    let sessions: SessionAgents =
        Arc::new(crate::server::SessionManager::from_agents(HashMap::new()));
    let (server_stream, client_stream) = crate::transport::Stream::pair().expect("socket pair");
    let server_task = tokio::spawn(handle_client(
        server_stream,
        Arc::clone(&sessions),
        broadcast::channel(8).0,
        provider_template,
        Arc::new(RwLock::new(false)),
        Arc::new(RwLock::new(String::new())),
        Arc::new(RwLock::new(0usize)),
        Arc::new(RwLock::new(HashMap::new())),
        Arc::new(RwLock::new(HashMap::new())),
        Arc::new(RwLock::new(HashMap::new())),
        Arc::new(RwLock::new(HashMap::new())),
        Arc::new(RwLock::new(HashMap::new())),
        Arc::new(RwLock::new(HashMap::new())),
        FileTouchService::new(),
        Arc::new(RwLock::new(HashMap::new())),
        Arc::new(RwLock::new(HashMap::new())),
        Arc::new(RwLock::new(ClientDebugState::default())),
        broadcast::channel(8).0,
        Arc::new(RwLock::new(std::collections::VecDeque::new())),
        Arc::new(std::sync::atomic::AtomicU64::new(0)),
        broadcast::channel(8).0,
        "rayu-test".to_string(),
        "T".to_string(),
        Arc::new(crate::mcp::SharedMcpPool::from_default_config()),
        Arc::new(RwLock::new(HashMap::new())),
        Arc::new(RwLock::new(HashMap::new())),
        AwaitMembersRuntime::default(),
        SwarmMutationRuntime::default(),
    ));

    let (client_reader, mut client_writer) = client_stream.into_split();
    let mut client_reader = BufReader::new(client_reader);

    async fn send(writer: &mut crate::transport::WriteHalf, value: serde_json::Value) {
        writer
            .write_all(format!("{value}\n").as_bytes())
            .await
            .unwrap();
    }
    async fn until(
        reader: &mut BufReader<crate::transport::ReadHalf>,
        predicate: impl Fn(&ServerEvent) -> bool,
    ) -> ServerEvent {
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let mut line = String::new();
                assert!(reader.read_line(&mut line).await.unwrap() > 0);
                let event: ServerEvent = serde_json::from_str(&line).unwrap();
                if predicate(&event) {
                    return event;
                }
            }
        })
        .await
        .expect("daemon event timeout")
    }

    // Subscribe in the workspace.
    send(
        &mut client_writer,
        json!({
            "type": "subscribe",
            "id": 1,
            "working_dir": ws.path(),
        }),
    )
    .await;
    until(&mut client_reader, |e| {
        matches!(e, ServerEvent::Done { id: 1 })
    })
    .await;

    // Run a turn that writes demo.txt; expect FileChangesState before Done.
    send(
        &mut client_writer,
        json!({"type": "message", "id": 2, "content": "create demo"}),
    )
    .await;
    let mut saw_file_changes_state = None;
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let mut line = String::new();
            assert!(client_reader.read_line(&mut line).await.unwrap() > 0);
            let event: ServerEvent = serde_json::from_str(&line).unwrap();
            if let ServerEvent::FileChangesState { snapshot } = &event {
                saw_file_changes_state = Some(snapshot.clone());
            }
            if matches!(event, ServerEvent::Done { id: 2 }) {
                break;
            }
        }
    })
    .await
    .expect("turn completion timeout");
    let snap = saw_file_changes_state.expect("turn must emit FileChangesState");
    assert_eq!(snap.total_pending_files, 1);
    assert_eq!(snap.total_additions, 2);
    assert_eq!(snap.files[0].display_path, "demo.txt");
    assert!(ws.path().join("demo.txt").exists());

    // GetHistory must hydrate `file_changes`.
    send(&mut client_writer, json!({"type": "get_history", "id": 3})).await;
    let ServerEvent::History { file_changes, .. } = until(&mut client_reader, |e| {
        matches!(e, ServerEvent::History { id: 3, .. })
    })
    .await
    else {
        unreachable!();
    };
    let hydrated = file_changes.expect("History must hydrate non-empty file_changes");
    assert_eq!(hydrated.total_pending_files, 1);
    assert_eq!(hydrated.files[0].display_path, "demo.txt");

    // GetFileChangeDiff returns full content & hunks.
    send(
        &mut client_writer,
        json!({"type": "get_file_change_diff", "id": 4, "path": "demo.txt"}),
    )
    .await;
    let ServerEvent::FileChangeDiff { diff, .. } = until(&mut client_reader, |e| {
        matches!(e, ServerEvent::FileChangeDiff { id: 4, .. })
    })
    .await
    else {
        unreachable!();
    };
    assert_eq!(diff.modified_content, "line 1\nline 2\n");
    assert_eq!(diff.additions, 2);

    // FileChangeAction undo removes the created file and broadcasts updated FileChangesState.
    send(
        &mut client_writer,
        json!({"type": "file_change_action", "id": 5, "action": "undo", "path": "demo.txt"}),
    )
    .await;
    let ServerEvent::FileChangeActionResult { response, .. } = until(&mut client_reader, |e| {
        matches!(e, ServerEvent::FileChangeActionResult { id: 5, .. })
    })
    .await
    else {
        unreachable!();
    };
    assert!(response.ok);
    assert!(!ws.path().join("demo.txt").exists());
    assert_eq!(response.snapshot.total_pending_files, 0);

    // FileChangeAction redo restores the file and returns it to pending.
    send(
        &mut client_writer,
        json!({"type": "file_change_action", "id": 6, "action": "redo", "path": "demo.txt"}),
    )
    .await;
    let ServerEvent::FileChangeActionResult { response, .. } = until(&mut client_reader, |e| {
        matches!(e, ServerEvent::FileChangeActionResult { id: 6, .. })
    })
    .await
    else {
        unreachable!();
    };
    assert!(response.ok);
    assert_eq!(
        std::fs::read_to_string(ws.path().join("demo.txt")).unwrap(),
        "line 1\nline 2\n"
    );
    assert_eq!(response.snapshot.total_pending_files, 1);

    // GetFileChanges returns current snapshot.
    send(
        &mut client_writer,
        json!({"type": "get_file_changes", "id": 7}),
    )
    .await;
    let ServerEvent::FileChangesState { snapshot } = until(&mut client_reader, |e| {
        matches!(e, ServerEvent::FileChangesState { .. })
    })
    .await
    else {
        unreachable!();
    };
    assert_eq!(snapshot.total_pending_files, 1);

    // Clear session emits an empty FileChangesState for the fresh session before Done.
    send(&mut client_writer, json!({"type": "clear", "id": 8})).await;
    let mut cleared_snap = None;
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let mut line = String::new();
            assert!(client_reader.read_line(&mut line).await.unwrap() > 0);
            let event: ServerEvent = serde_json::from_str(&line).unwrap();
            if let ServerEvent::FileChangesState { snapshot } = &event
                && snapshot.is_empty()
            {
                cleared_snap = Some(snapshot.clone());
            }
            if matches!(event, ServerEvent::Done { id: 8 }) {
                break;
            }
        }
    })
    .await
    .expect("clear completion timeout");
    let cleared = cleared_snap.expect("clear must emit empty FileChangesState");
    assert!(cleared.is_empty());

    // Persist the cleared session so disconnect cleanup doesn't enter the
    // 30-second unsaved-empty-root reconnect grace period.
    send(
        &mut client_writer,
        json!({"type": "persist_session", "id": 9}),
    )
    .await;
    until(&mut client_reader, |e| {
        matches!(e, ServerEvent::Done { id: 9 })
    })
    .await;

    let _ = home;
    drop(client_writer);
    drop(client_reader);
    tokio::time::timeout(Duration::from_secs(5), server_task)
        .await
        .expect("server task shutdown")
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn read_client_frame_bytes_survives_select_cancellation_and_enforces_limit() {
    let (mut writer, reader) = tokio::io::duplex(64);
    let mut reader = BufReader::new(reader);
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<()>();

    // Split a JSON frame right inside a 4-byte UTF-8 emoji across two writes
    // and fire a competing `select!` branch in between.
    let full = "{\"type\":\"message\",\"id\":1,\"content\":\"hi 🦀\"}\n";
    let emoji_pos = full.find('🦀').unwrap();
    let split_at = emoji_pos + 2; // mid-UTF-8 codepoint

    writer
        .write_all(&full.as_bytes()[..split_at])
        .await
        .unwrap();
    let mut frame = Vec::new();

    // First poll consumes the first half, then `rx.recv()` cancels it.
    tx.send(()).unwrap();
    let mut woke_other_arm = false;
    loop {
        tokio::select! {
            n = read_client_frame_bytes(&mut reader, &mut frame, 1024) => {
                assert_eq!(n.unwrap(), full.len());
                break;
            }
            Some(()) = rx.recv() => {
                woke_other_arm = true;
                // Deliver the remaining bytes (second half of UTF-8 emoji + newline).
                writer.write_all(&full.as_bytes()[split_at..]).await.unwrap();
            }
        }
    }
    assert!(woke_other_arm, "competing select arm should have fired");
    assert_eq!(std::str::from_utf8(&frame).unwrap(), full);

    // Oversized unterminated frame must fail cleanly with InvalidData.
    // Spawn the write concurrently so writing > 64 bytes into the duplex(64)
    // pipe does not deadlock waiting for this task to start reading.
    frame.clear();
    let writer_task = tokio::spawn(async move {
        let _ = writer.write_all(&vec![b'x'; 200]).await;
    });
    let err = read_client_frame_bytes(&mut reader, &mut frame, 128)
        .await
        .expect_err("oversized frame must be rejected");
    assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
    drop(reader);
    let _ = writer_task.await;
}
