use super::*;

#[test]
fn session_mutations_correlate_interleaved_terminals_after_receipt() {
    for scoped in [false, true] {
        let mut state = state_with_session();
        if scoped {
            state.legacy_event_to_api(&json!({
                "type":"turn_state", "session_id":state.session_id,
                "runtime_generation":"runtime", "latest_turn_id":0,
            }));
        }
        // Include every invalid environment from the issue's SDK reproduction.
        // The bridge forwards string maps for daemon validation, not success.
        let requests = [
            json!({"id":71,"req":"set_session_env","env":{"BAD=KEY":"v"}}),
            json!({"id":72,"req":"set_session_env","env":{"BAD":"nul\0value"}}),
            json!({"id":73,"req":"set_session_env","env":{"RAYU_SESSION_ID":"x"}}),
            json!({"id":74,"req":"set_session_env","env":{"":"v"}}),
            json!({"id":75,"req":"set_session_env","env":{"GOOD":"v"}}),
            json!({"id":76,"req":"rename_session","title":"idle title"}),
            json!({"id":77,"req":"set_session_saved","saved":true}),
        ];
        let mut ids = Vec::new();
        for request in &requests {
            let outbound = state.api_request_to_legacy(request);
            let [Outbound::Legacy(legacy)] = outbound.as_slice() else {
                panic!("{request}: {outbound:?}");
            };
            let id = legacy["id"].as_u64().unwrap();
            assert!(
                state
                    .legacy_event_to_api(&json!({"type":"ack","id":id}))
                    .is_empty(),
                "receipt must not resolve {request}"
            );
            ids.push(id);
        }
        assert_eq!(state.pending_simple.len(), requests.len());
        // Deliver terminals in reverse order. A terminal must resolve only its
        // own API request, even when all receipts precede all completions.
        for index in (0..requests.len()).rev() {
            let succeeds = index >= 4;
            let terminal = if succeeds {
                json!({"type":"done","id":ids[index]})
            } else {
                json!({"type":"error","id":ids[index],"message":"Invalid session environment"})
            };
            assert_eq!(
                state.legacy_event_to_api(&terminal),
                vec![ServerFrame::reply(
                    requests[index]["id"].as_u64().unwrap(),
                    if succeeds {
                        ApiEvent::Ok
                    } else {
                        ApiEvent::Error {
                            code: ErrorCode::Internal,
                            message: "Invalid session environment".into(),
                            detail_code: None,
                            model_code: None,
                            request_url: None,
                            retry_after_secs: None,
                            notice: None,
                        }
                    }
                )],
                "scoped={scoped}, request={}",
                requests[index]
            );
            assert_eq!(state.pending_simple.len(), index);
            assert!(!state.observed_turn_active);
            assert!(state.pending_message_id.is_none());
        }
        assert!(state.pending_control_done_ids.is_empty());
        assert!(state.pending_activity_snapshots.is_empty());
    }
}

#[test]
fn receipt_only_controls_keep_ack_compatibility() {
    for mut request in [
        json!({"req":"cancel"}),
        json!({"req":"soft_interrupt","content":"next"}),
        json!({"req":"notify_auth_changed","provider":"openai"}),
        json!({"req":"invalidate_usage","provider":"openai"}),
        json!({"req":"invalidate_usage","provider":"claude"}),
        json!({"req":"cancel_soft_interrupts"}),
        json!({"req":"background_tool"}),
    ] {
        let mut state = state_with_session();
        request["id"] = json!(7);
        let actions = state.api_request_to_legacy(&request);
        let [Outbound::Legacy(legacy)] = actions.as_slice() else {
            panic!("{request}: {actions:?}");
        };
        assert_eq!(
            state.legacy_event_to_api(&json!({"type":"ack","id":legacy["id"]})),
            vec![ServerFrame::reply(7, ApiEvent::Ok)],
            "{request}"
        );
        assert!(state.pending_simple.is_empty());
    }
}

#[test]
fn fallible_controls_wait_for_terminal_reply_without_settling_concurrent_turn() {
    for scoped in [false, true] {
        for (request, terminal, error) in [
            (
                json!({"req":"set_session_env","env":{"BAD=KEY":"v"}}),
                "done",
                "Invalid session environment",
            ),
            (
                json!({"req":"set_session_saved","saved":true}),
                "done",
                "Agent is busy",
            ),
            (
                json!({"req":"rename_session","title":"name"}),
                "done",
                "Agent is busy",
            ),
            (json!({"req":"clear"}), "done", "Agent is busy"),
            (
                json!({"req":"applet_action","instance":"missing","action":{}}),
                "done",
                "Applet not found",
            ),
            (
                json!({"req":"close_applet","instance":"missing"}),
                "done",
                "Applet not found",
            ),
            (
                json!({"req":"rewind","message_index":1}),
                "history",
                "Cannot rewind while a turn is processing.",
            ),
            (
                json!({"req":"rewind_undo"}),
                "history",
                "Cannot undo rewind while a turn is processing.",
            ),
        ] {
            for succeeds in [false, true] {
                let mut state = BridgeState {
                    session_id: Some("s1".into()),
                    observed_turn_active: true,
                    pending_message_id: Some(999),
                    ..Default::default()
                };
                if scoped {
                    state.legacy_event_to_api(&json!({"type":"turn_started","identity":{"runtime_generation":"runtime","turn_id":99}}));
                }
                let mut request = request.clone();
                request["id"] = json!(7);
                request["session_id"] = json!("s1");
                let actions = state.api_request_to_legacy(&request);
                let [Outbound::Legacy(legacy)] = actions.as_slice() else {
                    panic!("{request}: {actions:?}");
                };
                let id = legacy["id"].clone();
                assert!(
                    state
                        .legacy_event_to_api(&json!({"type":"ack","id":id}))
                        .is_empty(),
                    "{request}"
                );
                assert_eq!(state.pending_simple.len(), 1);
                // Unrelated acknowledgement must not consume this control.
                assert!(
                    state
                        .legacy_event_to_api(&json!({"type":"ack","id":123456}))
                        .is_empty()
                );
                assert_eq!(state.pending_simple.len(), 1);
                let event = if succeeds {
                    json!({"type":terminal,"id":id,"session_id":"s1","messages":[]})
                } else {
                    json!({"type":"error","id":id,"message":error})
                };
                let expected_code =
                    crate::capabilities::classify_daemon_error(error, ErrorCode::Internal);
                assert_eq!(
                    state.legacy_event_to_api(&event),
                    vec![ServerFrame::reply(
                        7,
                        if succeeds {
                            ApiEvent::Ok
                        } else {
                            ApiEvent::Error {
                                code: expected_code,
                                message: error.into(),
                                detail_code: None,
                                model_code: None,
                                request_url: None,
                                retry_after_secs: None,
                                notice: None,
                            }
                        }
                    )],
                    "{request}, scoped={scoped}, succeeds={succeeds}"
                );
                assert!(state.pending_simple.is_empty());
                assert!(state.pending_control_done_ids.is_empty());
                assert!(state.observed_turn_active);
                assert_eq!(state.pending_message_id, Some(999));
                if scoped {
                    assert!(state.turn_fence.active());
                }
            }
        }
    }
}

#[test]
fn runtime_commands_are_capability_gated_and_never_send_a_prompt() {
    let request = json!({"id": 501, "req": "runtime_command", "session_id": "s1", "command": "memory", "args": ["status"]});
    let mut state = BridgeState {
        session_id: Some("s1".into()),
        ..Default::default()
    };
    let output = state.api_request_to_legacy(&request);
    assert!(matches!(
        &output[..],
        [Outbound::Reply(ServerFrame {
            event: ApiEvent::Error { .. },
            ..
        })]
    ));
    state.runtime_commands_supported = true;
    let output = state.api_request_to_legacy(&request);
    let [Outbound::Legacy(legacy)] = &output[..] else {
        panic!("expected native runtime command")
    };
    assert_eq!(legacy["type"], "runtime_command");
    assert_eq!(legacy["command"], "memory");
    assert_eq!(legacy["args"], json!(["status"]));
    assert!(legacy.get("content").is_none());
    let frames = state.legacy_event_to_api(&json!({"type": "runtime_command_result", "id": legacy["id"], "command": "memory", "data": {"enabled": true}, "message": "Memory on"}));
    assert_eq!(frames.len(), 1);
    assert_eq!(frames[0].reply_to, Some(501));
    assert!(
        matches!(&frames[0].event, ApiEvent::RuntimeCommandResult { session_id, command: rayucode_harness_api::RuntimeCommand::Memory, .. } if session_id == "s1")
    );
}

#[test]
fn runtime_commands_reject_wrong_session_unknown_commands_and_malformed_args() {
    let mut state = BridgeState {
        session_id: Some("s1".into()),
        runtime_commands_supported: true,
        ..Default::default()
    };
    for request in [
        json!({"id": 1, "req": "runtime_command", "session_id": "s2", "command": "memory"}),
        json!({"id": 2, "req": "runtime_command", "session_id": "s1", "command": "nonexistent"}),
        json!({"id": 3, "req": "runtime_command", "session_id": "s1", "command": "memory", "args": "on"}),
    ] {
        let output = state.api_request_to_legacy(&request);
        assert!(matches!(
            &output[..],
            [Outbound::Reply(ServerFrame {
                event: ApiEvent::Error { .. },
                ..
            })]
        ));
    }
    assert!(state.pending_simple.is_empty());
}

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::MutexGuard;

#[test]
fn token_usage_preserves_cache_creation_and_missing_counters() {
    let mut state = BridgeState {
        session_id: Some("s1".into()),
        ..Default::default()
    };
    for cache_creation_input in [None, Some(0), Some(42)] {
        let mut legacy = json!({
            "type": "tokens", "input": 10, "output": 5, "cache_read_input": 2
        });
        if let Some(tokens) = cache_creation_input {
            legacy["cache_creation_input"] = json!(tokens);
        }
        let frames = state.legacy_event_to_api(&legacy);
        assert_eq!(frames.len(), 1);
        assert_eq!(
            frames[0].event,
            ApiEvent::TokenUsage {
                session_id: "s1".into(),
                input: 10,
                output: 5,
                cache_read_input: Some(2),
                cache_creation_input,
                effective_budget: None,
            }
        );
    }
}

#[test]
fn kv_cache_miss_is_forwarded_with_session() {
    let mut state = BridgeState {
        session_id: Some("s1".into()),
        ..Default::default()
    };
    let wire = serde_json::to_value(rayu_protocol_like_kv_miss()).unwrap();
    let frames = state.legacy_event_to_api(&wire);
    assert_eq!(
        frames.iter().map(|f| f.event.clone()).collect::<Vec<_>>(),
        vec![ApiEvent::KvCacheMiss {
            session_id: "s1".into(),
            reason: "prefix_changed".into(),
            harness_caused: true,
            missed_tokens: 46_000,
            expected_tokens: 50_000,
            read_tokens: 4_000,
            documented_cause: None,
            message: "KV cache miss: ~46K tokens resent".into(),
        }]
    );
}

fn rayu_protocol_like_kv_miss() -> Value {
    json!({
        "type": "kv_cache_miss", "reason": "prefix_changed", "harness_caused": true,
        "missed_tokens": 46_000, "expected_tokens": 50_000, "read_tokens": 4_000,
        "message": "KV cache miss: ~46K tokens resent"
    })
}

struct ScopedRayuHome {
    path: PathBuf,
    previous: Option<OsString>,
    _guard: MutexGuard<'static, ()>,
}

impl ScopedRayuHome {
    fn new(label: &str) -> Self {
        let guard = rayu_home_test_lock();
        let previous = std::env::var_os("RAYU_HOME");
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "rayucode-harness-api-{label}-{}-{unique}",
            std::process::id()
        ));
        std::fs::create_dir_all(&path).expect("create isolated RAYU_HOME");
        // SAFETY: all tests in this module that mutate RAYU_HOME share `LOCK`,
        // and this guard restores the prior value before it is released.
        unsafe { std::env::set_var("RAYU_HOME", &path) };
        Self {
            path,
            previous,
            _guard: guard,
        }
    }
}

impl Drop for ScopedRayuHome {
    fn drop(&mut self) {
        match self.previous.take() {
            Some(value) => unsafe { std::env::set_var("RAYU_HOME", value) },
            None => unsafe { std::env::remove_var("RAYU_HOME") },
        }
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn write_session_record(home: &Path, session_id: &str, working_dir: &Path) -> PathBuf {
    write_session_record_with_titles(home, session_id, working_dir, None, None)
}

fn write_session_record_with_titles(
    home: &Path,
    session_id: &str,
    working_dir: &Path,
    title: Option<&str>,
    custom_title: Option<&str>,
) -> PathBuf {
    let sessions = home.join("sessions");
    std::fs::create_dir_all(&sessions).expect("create sessions directory");
    let path = sessions.join(format!("{session_id}.json"));
    std::fs::write(
        &path,
        json!({
            "working_dir": working_dir,
            "title": title,
            "custom_title": custom_title,
            "messages": [{"role": "user", "content": "hello"}],
        })
        .to_string(),
    )
    .expect("write session record");
    path
}

#[test]
fn persisted_metadata_reads_large_transcripts_from_bounded_windows() {
    let home = ScopedRayuHome::new("bounded-metadata");
    let sessions = home.path.join("sessions");
    std::fs::create_dir_all(&sessions).expect("create sessions directory");
    let path = sessions.join("session_large.json");
    let mut file = std::fs::File::create(&path).expect("create large session");
    write!(
        file,
        "{{\"id\":\"session_large\",\"title\":\"Generated title\",\"messages\":[\""
    )
    .unwrap();
    for _ in 0..(2 * 1024) {
        file.write_all(&[b'x'; 1024]).unwrap();
    }
    write!(
        file,
        "\"],\"working_dir\":\"/workspace/large\",\"custom_title\":\"Pinned title\"}}"
    )
    .unwrap();
    drop(file);

    let metadata = BridgeState::resolve_session_metadata("session_large").expect("metadata");
    assert_eq!(metadata.working_dir.as_deref(), Some("/workspace/large"));
    assert_eq!(metadata.title.as_deref(), Some("Generated title"));
    assert_eq!(metadata.custom_title.as_deref(), Some("Pinned title"));
    assert_eq!(metadata.display_title().as_deref(), Some("Pinned title"));
}

fn only_reply_event(outbound: Vec<Outbound>) -> ApiEvent {
    assert_eq!(outbound.len(), 1, "expected exactly one reply");
    match outbound.into_iter().next().expect("one outbound") {
        Outbound::Reply(frame) => frame.event,
        other => panic!("expected API reply, got {other:?}"),
    }
}

fn state_with_session() -> BridgeState {
    BridgeState {
        session_id: Some("s1".into()),
        ..Default::default()
    }
}

#[test]
fn connection_phase_is_forwarded_to_api_clients() {
    let mut state = state_with_session();
    let frames = state.legacy_event_to_api(&json!({
        "type": "connection_phase",
        "phase": "sending request",
    }));

    assert_eq!(frames.len(), 1);
    assert_eq!(frames[0].reply_to, None);
    assert_eq!(
        frames[0].event,
        ApiEvent::ConnectionPhase {
            session_id: "s1".into(),
            phase: "sending request".into(),
        }
    );
}

#[test]
fn wake_request_is_forwarded_with_explicit_session_and_payload() {
    let mut state = state_with_session();
    let frames = state.legacy_event_to_api(&json!({
        "type": "wake_requested",
        "session_id": "target",
        "reason": "background_task_completed",
        "notification": "finished",
    }));
    assert_eq!(frames.len(), 1);
    assert_eq!(
        frames[0].event,
        ApiEvent::WakeRequested {
            session_id: "target".into(),
            reason: "background_task_completed".into(),
            notification: "finished".into(),
        }
    );
}

#[test]
fn api_sessions_enable_server_account_routing_on_create_attach_and_reconnect() {
    let mut state = BridgeState::default();
    for request in [
        json!({"req": "create_session", "id": 1}),
        json!({"req": "attach_session", "id": 2, "session_id": "s1"}),
        json!({"req": "attach_session", "id": 3, "session_id": "s1"}),
    ] {
        let outbound = state.api_request_to_legacy(&request);
        let subscription = outbound
            .iter()
            .find_map(|outbound| match outbound {
                Outbound::Legacy(value) if value["type"] == "subscribe" => Some(value),
                _ => None,
            })
            .expect("every attachment must subscribe to the daemon");
        assert_eq!(
            subscription["supports_server_failover"], true,
            "API clients must route exhausted accounts rather than retry the same account: {request}"
        );
    }
}

#[test]
fn create_session_maps_to_subscribe() {
    let mut state = BridgeState::default();
    let out = state.api_request_to_legacy(&json!({"req": "create_session", "id": 1}));
    let Outbound::Legacy(value) = &out[0] else {
        panic!("expected legacy outbound");
    };
    assert_eq!(value["type"], "subscribe");
    assert!(value["working_dir"].is_string());
    assert!(value.get("system_prompt").is_none());
}

#[test]
fn create_session_forwards_full_system_prompt_including_empty() {
    for prompt in ["You are a helpful tutor.\nAnswer briefly.", ""] {
        let mut state = BridgeState::default();
        let out = state.api_request_to_legacy(&json!({
            "req": "create_session", "id": 1, "system_prompt": prompt,
        }));
        let Outbound::Legacy(value) = &out[0] else {
            panic!("expected legacy outbound");
        };
        assert_eq!(value["system_prompt"], prompt);
    }
}

#[test]
fn attach_session_does_not_forward_system_prompt_override() {
    let mut state = BridgeState::default();
    let out = state.api_request_to_legacy(&json!({
        "req": "attach_session", "id": 1, "session_id": "existing",
        "system_prompt": "must not replace the existing prompt",
    }));
    let Outbound::Legacy(value) = &out[0] else {
        panic!("expected legacy outbound");
    };
    assert!(value.get("system_prompt").is_none());
}

#[test]
fn create_session_preserves_explicit_working_dir() {
    let mut state = BridgeState::default();
    let out = state.api_request_to_legacy(&json!({
        "req": "create_session",
        "id": 1,
        "working_dir": "/workspace/explicit",
    }));
    let Outbound::Legacy(value) = &out[0] else {
        panic!("expected legacy outbound");
    };
    assert_eq!(value["working_dir"], "/workspace/explicit");
}

#[test]
fn created_session_reports_requested_working_dir_before_first_prompt() {
    let _home = ScopedRayuHome::new("create-unpersisted-working-dir");
    let mut state = BridgeState::default();
    let out = state.api_request_to_legacy(&json!({
        "req": "create_session", "id": 7, "working_dir": "/workspace/fresh",
    }));
    let Outbound::Legacy(probe) = &out[1] else {
        panic!("expected state")
    };
    let reply = state.legacy_event_to_api(&json!({
        "type": "state", "id": probe["id"], "session_id": "fresh",
        "message_count": 0, "is_processing": false,
    }));
    let ApiEvent::Attached { session } = &reply[0].event else {
        panic!("expected attached")
    };
    assert_eq!(session.working_dir.as_deref(), Some("/workspace/fresh"));
    assert!(state.pending_create_dir.is_none());
}

#[test]
fn attach_session_defers_to_daemon_even_with_persisted_working_dir() {
    let home = ScopedRayuHome::new("attach-working-dir");
    let original = home.path.join("original");
    std::fs::create_dir_all(&original).unwrap();
    write_session_record(&home.path, "existing", &original);
    let mut state = BridgeState::default();
    let out = state.api_request_to_legacy(&json!({
        "req": "attach_session",
        "id": 1,
        "session_id": "existing",
    }));
    let Outbound::Legacy(value) = &out[0] else {
        panic!("expected legacy outbound");
    };
    assert_eq!(value["target_session_id"], "existing");
    assert!(
        value.get("working_dir").is_none(),
        "disk cwd must not override a newer live root"
    );
}

#[test]
fn attach_session_without_persisted_working_dir_reclaims_live_target() {
    let _home = ScopedRayuHome::new("attach-missing-working-dir");
    let mut state = BridgeState::default();
    let out = state.api_request_to_legacy(&json!({
        "req": "attach_session", "id": 41, "session_id": "live-empty",
    }));
    assert_eq!(out.len(), 3);
    let Outbound::Legacy(subscribe) = &out[0] else {
        panic!("expected subscribe")
    };
    assert_eq!(subscribe["type"], "subscribe");
    assert_eq!(subscribe["target_session_id"], "live-empty");
    assert!(subscribe.get("working_dir").is_none());
    let Outbound::Legacy(probe) = &out[1] else {
        panic!("expected state")
    };
    let reply = state.legacy_event_to_api(&json!({
        "type": "state", "id": probe["id"], "session_id": "live-empty",
        "message_count": 0, "is_processing": false,
    }));
    assert_eq!(reply.len(), 2);
    assert_eq!(reply[0].reply_to, Some(41));
    assert!(
        matches!(&reply[0].event, ApiEvent::Attached { session } if session.session_id == "live-empty")
    );
    assert_eq!(state.session_id.as_deref(), Some("live-empty"));
    assert!(state.pending_attach_id.is_none());
    assert!(state.pending_attach_subscribe_id.is_none());
}

#[test]
fn attach_session_unknown_target_error_is_correlated_and_clears_pending_attach() {
    let _home = ScopedRayuHome::new("attach-unknown-target");
    let mut state = BridgeState::default();
    let out = state.api_request_to_legacy(&json!({
        "req": "attach_session", "id": 43, "session_id": "missing",
    }));
    let Outbound::Legacy(subscribe) = &out[0] else {
        panic!("expected subscribe")
    };
    let frames = state.legacy_event_to_api(&json!({
        "type": "error", "id": subscribe["id"],
        "message": "Unknown session 'missing' or session has no working directory",
    }));
    assert_eq!(frames.len(), 1);
    assert_eq!(frames[0].reply_to, Some(43));
    assert!(matches!(
        frames[0].event,
        ApiEvent::Error {
            code: ErrorCode::UnknownSession,
            ..
        }
    ));
    assert!(state.pending_attach_id.is_none());
    assert!(state.pending_model_probe.is_none());
    assert!(state.session_id.is_none());
    let event = only_reply_event(state.api_request_to_legacy(&json!({
        "req": "clear_session", "id": 44, "session_id": "missing",
    })));
    assert!(matches!(event, ApiEvent::Error { .. }));
}

#[test]
fn subscribe_forwards_hello_client_name() {
    let mut state = BridgeState::default();
    state.client_name = Some("rayu-ios/0.3.0".into());
    let out =
        state.api_request_to_legacy(&json!({"req": "attach_session", "id": 1, "session_id": "s1"}));
    let Outbound::Legacy(value) = &out[0] else {
        panic!("expected legacy outbound");
    };
    assert_eq!(value["client_name"], "rayu-ios/0.3.0");

    let mut state = BridgeState::default();
    let out = state.api_request_to_legacy(&json!({"req": "create_session", "id": 1}));
    let Outbound::Legacy(value) = &out[0] else {
        panic!("expected legacy outbound");
    };
    assert!(value.get("client_name").is_none());
}

#[test]
fn desktop_owned_session_requests_crash_on_disconnect() {
    let mut state = BridgeState::with_crash_on_disconnect(true);
    let out = state.api_request_to_legacy(&json!({"req": "create_session", "id": 1}));
    let Outbound::Legacy(value) = &out[0] else {
        panic!("expected legacy outbound");
    };
    assert_eq!(value["crash_on_disconnect"], true);
}

#[test]
fn detach_disarms_crash_on_disconnect() {
    let mut state = BridgeState::with_crash_on_disconnect(true);
    state.session_id = Some("abc".into());
    let out = state.api_request_to_legacy(&json!({
        "req": "detach_session",
        "id": 2,
        "session_id": "abc",
    }));
    let Outbound::Legacy(value) = &out[0] else {
        panic!("expected legacy outbound");
    };
    assert_eq!(value["type"], "prepare_disconnect");
}

#[test]
fn state_event_answers_pending_attach() {
    let home = ScopedRayuHome::new("attach-title");
    let project = home.path.join("project");
    std::fs::create_dir_all(&project).unwrap();
    write_session_record_with_titles(
        &home.path,
        "abc",
        &project,
        Some("Generated attach title"),
        Some("Persisted attach rename"),
    );
    let mut state = BridgeState::default();
    let out = state.api_request_to_legacy(&json!({"req": "create_session", "id": 5}));
    assert_eq!(
        out.len(),
        3,
        "subscribe + state chase + model catalog probe"
    );
    let Outbound::Legacy(state_req) = &out[1] else {
        panic!("expected legacy state request");
    };
    assert_eq!(state_req["type"], "state");
    let state_id = state_req["id"].as_u64().unwrap();

    // A subscribe `done` must not leak a turn_done.
    let done = state.legacy_event_to_api(&json!({"type": "done", "id": 1}));
    assert!(done.is_empty());

    let frames = state.legacy_event_to_api(&json!({
        "type": "state", "id": state_id, "session_id": "abc",
        "message_count": 0, "is_processing": false,
    }));
    assert_eq!(frames.len(), 2);
    assert_eq!(frames[0].reply_to, Some(5));
    match &frames[0].event {
        ApiEvent::Attached { session } => {
            assert_eq!(session.session_id, "abc");
            assert_eq!(session.title.as_deref(), Some("Persisted attach rename"));
            assert_eq!(session.working_dir.as_deref(), project.to_str());
        }
        other => panic!("unexpected: {other:?}"),
    }
    assert_eq!(state.session_id.as_deref(), Some("abc"));
}

#[test]
fn send_message_then_done_becomes_turn_done() {
    let mut state = state_with_session();
    let out = state.api_request_to_legacy(
        &json!({"req": "send_message", "id": 2, "session_id": "s1", "content": "hi"}),
    );
    let Outbound::Legacy(message) = &out[0] else {
        panic!("expected legacy outbound");
    };
    assert_eq!(message["type"], "message");
    let legacy_id = message["id"].as_u64().unwrap();

    let deltas = state.legacy_event_to_api(&json!({"type": "text_delta", "text": "yo"}));
    assert!(matches!(
        &deltas[0].event,
        ApiEvent::TextDelta { session_id, text, .. } if session_id == "s1" && text == "yo"
    ));

    let done = state.legacy_event_to_api(&json!({"type": "done", "id": legacy_id}));
    assert!(matches!(
        &done[1].event,
        ApiEvent::TurnDone { session_id, .. } if session_id == "s1"
    ));
    assert!(matches!(&done[0].event, ApiEvent::TextDone { .. }));
}

/// The daemon acking the in-flight message is the only signal that the agent
/// took delivery, so it must surface as its own event rather than being
/// swallowed as a bookkeeping ack. A client that shows "sent" until the first
/// token of the reply is showing a lie for as long as the model thinks.
#[test]
fn acking_the_pending_message_reports_acceptance() {
    let mut state = state_with_session();
    let out = state.api_request_to_legacy(
        &json!({"req": "send_message", "id": 2, "session_id": "s1", "content": "hi"}),
    );
    let Outbound::Legacy(message) = &out[0] else {
        panic!("expected legacy outbound");
    };
    let legacy_id = message["id"].as_u64().unwrap();

    let accepted = state.legacy_event_to_api(&json!({"type": "ack", "id": legacy_id}));
    assert!(matches!(
        &accepted[0].event,
        ApiEvent::MessageAccepted { session_id } if session_id == "s1"
    ));
    // The turn must still end normally: the acceptance event must not consume
    // the pending id the `done` boundary depends on.
    let done = state.legacy_event_to_api(&json!({"type": "done", "id": legacy_id}));
    assert!(matches!(&done[0].event, ApiEvent::TurnDone { .. }));
}

#[test]
fn image_soft_interrupt_preserves_pending_message_correlation() {
    let mut state = state_with_session();
    let normal = state.api_request_to_legacy(
        &json!({"req": "send_message", "id": 2, "session_id": "s1", "content": "first"}),
    );
    let Outbound::Legacy(normal) = &normal[0] else {
        panic!("expected legacy message");
    };
    let normal_id = normal["id"].as_u64().unwrap();

    let interrupt = state.api_request_to_legacy(&json!({
        "req": "soft_interrupt", "id": 3, "session_id": "s1", "content": "look",
        "images": [["image/png", "aW1hZ2U="]], "urgent": true
    }));
    let Outbound::Legacy(interrupt) = &interrupt[0] else {
        panic!("expected legacy soft interrupt");
    };
    assert_eq!(interrupt["type"], "soft_interrupt");
    assert_eq!(interrupt["images"], json!([["image/png", "aW1hZ2U="]]));
    let interrupt_id = interrupt["id"].as_u64().unwrap();

    let interrupt_ack = state.legacy_event_to_api(&json!({"type": "ack", "id": interrupt_id}));
    assert_eq!(interrupt_ack.len(), 1);
    assert_eq!(interrupt_ack[0].reply_to, Some(3));
    assert!(matches!(interrupt_ack[0].event, ApiEvent::Ok));

    let accepted = state.legacy_event_to_api(&json!({"type": "ack", "id": normal_id}));
    assert!(matches!(
        &accepted[0].event,
        ApiEvent::MessageAccepted { session_id } if session_id == "s1"
    ));
    let done = state.legacy_event_to_api(&json!({"type": "done", "id": normal_id}));
    assert!(matches!(&done[0].event, ApiEvent::TurnDone { .. }));
}

#[test]
fn idle_soft_interrupt_done_becomes_turn_done() {
    let mut state = state_with_session();
    let interrupt = state.api_request_to_legacy(&json!({
        "req": "soft_interrupt", "id": 3, "session_id": "s1", "content": "start"
    }));
    let Outbound::Legacy(interrupt) = &interrupt[0] else {
        panic!("expected legacy soft interrupt");
    };
    let interrupt_id = interrupt["id"].as_u64().unwrap();

    let done = state.legacy_event_to_api(&json!({"type": "done", "id": interrupt_id}));
    assert!(matches!(
        &done[0].event,
        ApiEvent::TurnDone { session_id, .. } if session_id == "s1"
    ));
}

fn ids_state() -> BridgeState {
    BridgeState {
        session_id: Some("s1".into()),
        soft_interrupt_ids_supported: true,
        ..Default::default()
    }
}

fn legacy_out(out: &[Outbound]) -> &serde_json::Value {
    match out {
        [Outbound::Legacy(value)] => value,
        other => panic!("expected one legacy frame, got {other:?}"),
    }
}

#[test]
fn soft_interrupt_forwards_client_id() {
    let mut state = ids_state();
    let out = state.api_request_to_legacy(&json!({
        "req": "soft_interrupt", "id": 3, "session_id": "s1",
        "content": "steer", "client_id": "f1"
    }));
    let legacy = legacy_out(&out);
    assert_eq!(legacy["type"], "soft_interrupt");
    assert_eq!(legacy["client_id"], "f1");

    let mut state = ids_state();
    let out = state.api_request_to_legacy(&json!({
        "req": "soft_interrupt", "id": 4, "session_id": "s1", "content": "plain"
    }));
    assert!(legacy_out(&out).get("client_id").is_none());
}

#[test]
fn soft_interrupt_injected_closes_open_text_and_carries_ids() {
    let mut state = ids_state();
    state.legacy_event_to_api(&json!({"type": "text_delta", "text": "working on it"}));
    let frames = state.legacy_event_to_api(&json!({
        "type": "soft_interrupt_injected",
        "content": "first\n\nsecond",
        "point": "D",
        "client_ids": ["f1", "f2"],
    }));
    assert_eq!(frames.len(), 2, "{frames:?}");
    assert!(matches!(frames[0].event, ApiEvent::TextDone { .. }));
    assert_eq!(
        frames[1].event,
        ApiEvent::SoftInterruptInjected {
            session_id: "s1".into(),
            client_ids: vec!["f1".into(), "f2".into()],
            point: "D".into(),
            tools_skipped: None,
            display_role: None,
        }
    );

    // Daemon-originated injections are forwarded too, with no ids.
    let frames = state.legacy_event_to_api(&json!({
        "type": "soft_interrupt_injected",
        "content": "[Background Task Completed]",
        "display_role": "background_task",
        "point": "B",
    }));
    assert!(matches!(
        &frames[..],
        [frame] if matches!(&frame.event, ApiEvent::SoftInterruptInjected {
            client_ids, display_role: Some(role), point, ..
        } if client_ids.is_empty() && role == "background_task" && point == "B")
    ));
}

#[test]
fn cancel_soft_interrupts_by_id_waits_for_the_exact_result() {
    let mut state = ids_state();
    let out = state.api_request_to_legacy(&json!({
        "req": "cancel_soft_interrupts", "id": 9, "session_id": "s1",
        "client_ids": ["f1", "f2"]
    }));
    let legacy = legacy_out(&out);
    assert_eq!(legacy["client_ids"], json!(["f1", "f2"]));
    let legacy_id = legacy["id"].as_u64().unwrap();

    assert!(
        state
            .legacy_event_to_api(&json!({"type": "ack", "id": legacy_id}))
            .is_empty(),
        "the early ack is not the answer"
    );
    let frames = state.legacy_event_to_api(&json!({
        "type": "soft_interrupts_cancelled", "id": legacy_id,
        "cancelled": ["f2"], "not_queued": ["f1"]
    }));
    assert_eq!(frames.len(), 1);
    assert_eq!(frames[0].reply_to, Some(9));
    assert_eq!(
        frames[0].event,
        ApiEvent::SoftInterruptsCancelled {
            cancelled: vec!["f2".into()],
            not_queued: vec!["f1".into()],
        }
    );
}

#[test]
fn cancel_soft_interrupts_without_ids_keeps_legacy_behavior() {
    let mut state = ids_state();
    let out = state.api_request_to_legacy(&json!({
        "req": "cancel_soft_interrupts", "id": 9, "session_id": "s1"
    }));
    let legacy = legacy_out(&out);
    assert!(legacy.get("client_ids").is_none());
    let id = legacy["id"].as_u64().unwrap();
    let frames = state.legacy_event_to_api(&json!({"type": "ack", "id": id}));
    assert!(matches!(&frames[..], [f] if f.reply_to == Some(9) && f.event == ApiEvent::Ok));
}

#[test]
fn filtered_cancel_is_refused_by_an_old_daemon_instead_of_clearing_everything() {
    let mut state = state_with_session();
    let out = state.api_request_to_legacy(&json!({
        "req": "cancel_soft_interrupts", "id": 9, "session_id": "s1", "client_ids": ["f1"]
    }));
    assert!(matches!(
        &out[..],
        [Outbound::Reply(frame)] if matches!(frame.event, ApiEvent::Error { code: ErrorCode::UnknownRequest, .. })
    ));

    let mut state = ids_state();
    let out = state.api_request_to_legacy(&json!({
        "req": "cancel_soft_interrupts", "id": 9, "session_id": "s1", "client_ids": "f1"
    }));
    assert!(matches!(
        &out[..],
        [Outbound::Reply(frame)] if matches!(frame.event, ApiEvent::Error { code: ErrorCode::InvalidRequest, .. })
    ));
}

#[test]
fn background_tool_reports_what_moved() {
    let mut state = ids_state();
    let out = state.api_request_to_legacy(&json!({
        "req": "background_tool", "id": 5, "session_id": "s1"
    }));
    let id = legacy_out(&out)["id"].as_u64().unwrap();
    assert!(
        state
            .legacy_event_to_api(&json!({"type": "ack", "id": id}))
            .is_empty()
    );
    let frames = state.legacy_event_to_api(&json!({
        "type": "background_tool_result", "id": id, "moved": true,
        "tool_call_id": "call_1", "tool_name": "bash"
    }));
    assert_eq!(frames[0].reply_to, Some(5));
    assert_eq!(
        frames[0].event,
        ApiEvent::BackgroundToolResult {
            moved: true,
            tool_call_id: Some("call_1".into()),
            tool_name: Some("bash".into()),
        }
    );

    // Against an older daemon the plain ack still answers.
    let mut state = state_with_session();
    let out = state.api_request_to_legacy(&json!({
        "req": "background_tool", "id": 6, "session_id": "s1"
    }));
    let id = legacy_out(&out)["id"].as_u64().unwrap();
    let frames = state.legacy_event_to_api(&json!({"type": "ack", "id": id}));
    assert!(matches!(&frames[..], [f] if f.reply_to == Some(6) && f.event == ApiEvent::Ok));
}

#[test]
fn turn_done_reports_interrupts_left_in_the_queue() {
    let mut state = ids_state();
    let out = state.api_request_to_legacy(&json!({
        "req": "send_message", "id": 1, "session_id": "s1", "content": "go"
    }));
    let id = legacy_out(&out)["id"].as_u64().unwrap();
    state.legacy_event_to_api(&json!({"type": "ack", "id": id}));
    assert!(
        state
            .legacy_event_to_api(&json!({"type": "soft_interrupt_queue", "pending": 2}))
            .is_empty()
    );
    let frames = state.legacy_event_to_api(&json!({"type": "done", "id": id}));
    assert!(matches!(
        frames.last().map(|f| &f.event),
        Some(ApiEvent::TurnDone {
            pending_soft_interrupts: Some(2),
            ..
        })
    ));

    // The count belongs to that turn only.
    let out = state.api_request_to_legacy(&json!({
        "req": "send_message", "id": 2, "session_id": "s1", "content": "again"
    }));
    let id = legacy_out(&out)["id"].as_u64().unwrap();
    let frames = state.legacy_event_to_api(&json!({"type": "done", "id": id}));
    assert!(matches!(
        frames.last().map(|f| &f.event),
        Some(ApiEvent::TurnDone {
            pending_soft_interrupts: None,
            ..
        })
    ));
}

#[test]
fn context_only_message_waits_for_persistence_event_and_replies_ok() {
    let mut state = state_with_session();
    let out = state.api_request_to_legacy(&json!({
        "req": "send_message", "id": 27, "session_id": "s1",
        "content": "context", "no_reply": true
    }));
    let Outbound::Legacy(message) = &out[0] else {
        panic!("expected legacy outbound");
    };
    assert_eq!(message["type"], "message");
    assert_eq!(message["no_reply"], true);
    let legacy_id = message["id"].as_u64().unwrap();

    assert!(
        state
            .legacy_event_to_api(&json!({"type": "ack", "id": legacy_id}))
            .is_empty(),
        "the daemon's early ack does not prove persistence"
    );
    let frames =
        state.legacy_event_to_api(&json!({"type": "context_message_added", "id": legacy_id}));
    assert_eq!(frames.len(), 1);
    assert_eq!(frames[0].reply_to, Some(27));
    assert!(matches!(frames[0].event, ApiEvent::Ok));
    assert!(
        state
            .legacy_event_to_api(&json!({"type": "done", "id": legacy_id}))
            .is_empty(),
        "context-only messages never create turn boundaries"
    );
}

#[test]
fn context_only_message_error_is_correlated_to_the_request() {
    let mut state = state_with_session();
    let out = state.api_request_to_legacy(&json!({
        "req": "send_message", "id": 28, "session_id": "s1",
        "content": "context", "no_reply": true
    }));
    let Outbound::Legacy(message) = &out[0] else {
        panic!("expected legacy outbound");
    };
    let legacy_id = message["id"].as_u64().unwrap();
    let frames = state
        .legacy_event_to_api(&json!({"type": "error", "id": legacy_id, "message": "save failed"}));
    assert_eq!(frames[0].reply_to, Some(28));
    assert!(matches!(
        &frames[0].event,
        ApiEvent::Error { message, .. } if message == "save failed"
    ));
    assert!(
        state
            .legacy_event_to_api(&json!({"type": "context_message_added", "id": legacy_id}))
            .is_empty()
    );
}

/// An ack for an ack-terminal control is still a plain request reply:
/// promoting those to acceptance would wiggle a message that nobody sent.
#[test]
fn acking_an_unrelated_request_stays_a_reply() {
    let mut state = state_with_session();
    let out = state.api_request_to_legacy(&json!({"req": "cancel", "id": 9, "session_id": "s1"}));
    let Outbound::Legacy(cancel) = &out[0] else {
        panic!("expected legacy outbound");
    };
    let legacy_id = cancel["id"].as_u64().unwrap();
    let frames = state.legacy_event_to_api(&json!({"type": "ack", "id": legacy_id}));
    assert_eq!(frames[0].reply_to, Some(9));
    assert!(matches!(&frames[0].event, ApiEvent::Ok));
}

#[test]
fn ping_pong_roundtrip() {
    let mut state = state_with_session();
    let out = state.api_request_to_legacy(&json!({"req": "ping", "id": 9}));
    let Outbound::Legacy(ping) = &out[0] else {
        panic!("expected legacy outbound");
    };
    let legacy_id = ping["id"].as_u64().unwrap();
    let frames = state.legacy_event_to_api(&json!({"type": "pong", "id": legacy_id}));
    assert_eq!(frames[0].reply_to, Some(9));
    assert!(matches!(frames[0].event, ApiEvent::Pong));
}

#[test]
fn history_reply_is_mapped() {
    let mut state = state_with_session();
    let out = state.api_request_to_legacy(&json!({"req": "get_history", "id": 4}));
    let Outbound::Legacy(get) = &out[0] else {
        panic!("expected legacy outbound");
    };
    let legacy_id = get["id"].as_u64().unwrap();
    let frames = state.legacy_event_to_api(&json!({
        "type": "history",
        "id": legacy_id,
        "session_id": "s1",
        "messages": [{"role": "user", "content": "hi"}],
    }));
    match &frames[0].event {
        ApiEvent::History { messages, .. } => {
            assert_eq!(messages.len(), 1);
            assert_eq!(messages[0].role, "user");
        }
        other => panic!("unexpected: {other:?}"),
    }
}

#[test]
fn unknown_legacy_events_are_dropped() {
    let mut state = state_with_session();
    let frames = state.legacy_event_to_api(&json!({"type": "swarm_event", "data": {}}));
    assert!(frames.is_empty());
}

#[test]
fn unknown_api_request_gets_error_reply() {
    let mut state = BridgeState::default();
    let out = state.api_request_to_legacy(&json!({"req": "frobnicate", "id": 3}));
    let Outbound::Reply(frame) = &out[0] else {
        panic!("expected direct reply");
    };
    assert_eq!(frame.reply_to, Some(3));
    assert!(matches!(
        frame.event,
        ApiEvent::Error {
            code: ErrorCode::UnknownRequest,
            ..
        }
    ));
}

#[test]
fn error_routes_to_pending_request() {
    let mut state = state_with_session();
    let out = state.api_request_to_legacy(&json!({"req": "clear", "id": 7}));
    let Outbound::Legacy(clear) = &out[0] else {
        panic!("expected legacy outbound");
    };
    let legacy_id = clear["id"].as_u64().unwrap();
    let frames =
        state.legacy_event_to_api(&json!({"type": "error", "id": legacy_id, "message": "nope"}));
    assert_eq!(frames[0].reply_to, Some(7));
}

/// Attaching must volunteer the model identity: a client that has to know to
/// ask would show "unknown model" forever, which is what this fixes.
#[test]
fn attaching_probes_and_reports_the_model() {
    let mut state = BridgeState::default();
    let out = state.api_request_to_legacy(&json!({"req": "create_session", "id": 7}));
    let Outbound::Legacy(catalog) = &out[2] else {
        panic!("expected a legacy catalog probe");
    };
    assert_eq!(catalog["type"], "get_model_catalog");
    let catalog_id = catalog["id"].as_u64().unwrap();

    // The daemon answers the probe with a `history`-shaped reply carrying no
    // messages. That must become an unsolicited model_info event, not a reply
    // to some client request that never asked for history.
    let frames = state.legacy_event_to_api(&json!({
        "type": "history", "id": catalog_id, "messages": [],
        "provider_name": "anthropic", "provider_model": "claude-sonnet-4-5",
    }));
    assert_eq!(frames.len(), 2);
    assert!(matches!(frames[1].event, ApiEvent::RuntimeInfo { .. }));
    assert_eq!(
        frames[0].reply_to, None,
        "the probe was not client-initiated"
    );
    match &frames[0].event {
        ApiEvent::ModelInfo {
            provider, model, ..
        } => {
            assert_eq!(provider.as_deref(), Some("anthropic"));
            assert_eq!(model.as_deref(), Some("claude-sonnet-4-5"));
        }
        other => panic!("unexpected: {other:?}"),
    }
}

/// A real `get_history` reply must still be a history reply after the probe has
/// been consumed, or the probe would swallow the client's own request.
#[test]
fn a_client_history_request_is_untouched_by_the_probe() {
    let mut state = BridgeState::default();
    let out = state.api_request_to_legacy(&json!({"req": "create_session", "id": 1}));
    let Outbound::Legacy(catalog) = &out[2] else {
        panic!("expected a catalog probe");
    };
    let catalog_id = catalog["id"].as_u64().unwrap();
    state.legacy_event_to_api(&json!({"type": "history", "id": catalog_id, "messages": []}));

    let out = state.api_request_to_legacy(&json!({"req": "get_history", "id": 9}));
    let Outbound::Legacy(request) = &out[0] else {
        panic!("expected a legacy history request");
    };
    let history_id = request["id"].as_u64().unwrap();
    let frames = state.legacy_event_to_api(&json!({
        "type": "history", "id": history_id,
        "messages": [{"role": "user", "content": "hi"}],
    }));
    assert_eq!(frames[0].reply_to, Some(9));
    assert!(matches!(frames[0].event, ApiEvent::History { .. }));
}

/// Switching model mid-session must reach the client, or the caption goes stale
/// and confidently lies about which model answered.
#[test]
fn a_model_change_is_forwarded() {
    let mut state = state_with_session();
    let frames = state.legacy_event_to_api(&json!({
        "type": "model_changed", "id": 3,
        "model": "gpt-5.6", "provider_name": "openai",
    }));
    match &frames[0].event {
        ApiEvent::ModelInfo {
            provider, model, ..
        } => {
            assert_eq!(provider.as_deref(), Some("openai"));
            assert_eq!(model.as_deref(), Some("gpt-5.6"));
        }
        other => panic!("unexpected: {other:?}"),
    }
}

/// A failed model change must not be reported as the active model.
#[test]
fn a_failed_model_change_is_not_reported() {
    let mut state = state_with_session();
    let frames = state.legacy_event_to_api(&json!({
        "type": "model_changed", "id": 3, "model": "nope", "error": "no such model",
    }));
    assert!(frames.is_empty());
}

/// An auth change re-resolves the route, so the push must update the caption.
#[test]
fn an_available_models_push_updates_the_model() {
    let mut state = state_with_session();
    let frames = state.legacy_event_to_api(&json!({
        "type": "available_models_updated",
        "provider_name": "anthropic", "provider_model": "claude-opus-4-5",
        "available_models": ["claude-opus-4-5"],
    }));
    match &frames[0].event {
        ApiEvent::ModelInfo {
            session_id, model, ..
        } => {
            assert_eq!(session_id, "s1");
            assert_eq!(model.as_deref(), Some("claude-opus-4-5"));
        }
        other => panic!("unexpected: {other:?}"),
    }
}

#[test]
fn create_session_in_a_rayucode_checkout_requests_selfdev() {
    // Regression: external client opens its own crate, and without the `selfdev`
    // flag the daemon hands back an agent with no self-dev tools or prompt.
    let mut state = BridgeState::default();
    let repo = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(std::path::Path::parent)
        .expect("workspace root")
        .join("crates/rayucode-tui");
    let out = state.api_request_to_legacy(&json!({
        "req": "create_session",
        "id": 1,
        "working_dir": repo.display().to_string(),
    }));
    let Outbound::Legacy(value) = &out[0] else {
        panic!("expected legacy outbound");
    };
    assert_eq!(value["selfdev"], json!(true));
}

#[test]
fn create_session_outside_a_checkout_leaves_selfdev_unset() {
    let mut state = BridgeState::default();
    let out = state.api_request_to_legacy(&json!({
        "req": "create_session",
        "id": 1,
        "working_dir": "/",
    }));
    let Outbound::Legacy(value) = &out[0] else {
        panic!("expected legacy outbound");
    };
    assert!(value.get("selfdev").is_none(), "got {value}");
}

/// A turn that fails ends with `error` instead of `done`. The bridge must let
/// go of the pending message, or a later unrelated `done` reusing that legacy
/// id would be reported to the client as this turn finally finishing, and a
/// client that trusts `turn_done` would unblock on a turn that never ran.
#[test]
fn a_failed_turn_clears_the_pending_message() {
    let mut state = state_with_session();
    let out = state.api_request_to_legacy(&json!({
        "req": "send_message", "id": 11, "content": "hi",
    }));
    let Outbound::Legacy(message) = &out[0] else {
        panic!("expected a legacy message");
    };
    let legacy_id = message["id"].as_u64().expect("a legacy id");

    let frames = state.legacy_event_to_api(&json!({
        "type": "error", "id": legacy_id, "message": "dns error",
    }));
    assert!(
        frames
            .iter()
            .any(|frame| matches!(frame.event, ApiEvent::Error { .. })),
        "the failure was not forwarded"
    );

    // The same id arriving as `done` afterwards is no longer this turn.
    let frames = state.legacy_event_to_api(&json!({"type": "done", "id": legacy_id}));
    assert!(
        !frames
            .iter()
            .any(|frame| matches!(frame.event, ApiEvent::TurnDone { .. })),
        "a failed turn reported a second, phantom completion"
    );
}

#[test]
fn background_notifications_become_progress_events() {
    let mut state = state_with_session();
    let frames = state.legacy_event_to_api(&json!({
        "type": "notification",
        "from_session": "background_task",
        "message": "**Background task progress** `t9` · `bash`\n\n[#####-----] 50% · Running tests (reported)",
    }));
    assert_eq!(frames.len(), 1);
    match &frames[0].event {
        ApiEvent::BackgroundProgress {
            session_id,
            task_id,
            percent,
            done,
            ..
        } => {
            assert_eq!(session_id, "s1");
            assert_eq!(task_id, "t9");
            assert_eq!(*percent, Some(50.0));
            assert!(!done);
        }
        other => panic!("unexpected background event: {other:?}"),
    }
}

/// A DM or a shared-context push is not progress, and inventing a bar for it
/// would put a phantom task on every client's screen.
#[test]
fn unrelated_notifications_are_dropped() {
    let mut state = state_with_session();
    let frames = state.legacy_event_to_api(&json!({
        "type": "notification",
        "from_session": "fox",
        "message": "hello from another agent",
    }));
    assert!(frames.is_empty());
}

/// The daemon answers a `ping` that arrives as the first frame on a connection
/// and then closes it, because it classifies ping as a one-shot lightweight
/// control request. Forwarding an unattached ping therefore destroys the
/// client's connection before it ever gets a session, which is the opposite of
/// what a liveness probe should do.
#[test]
fn ping_before_attach_is_answered_locally() {
    let mut state = BridgeState::default();
    let out = state.api_request_to_legacy(&json!({"req": "ping", "id": 4}));
    match out.as_slice() {
        [Outbound::Reply(frame)] => {
            assert_eq!(frame.reply_to, Some(4));
            assert_eq!(frame.event, ApiEvent::Pong);
        }
        other => panic!("ping must not reach the daemon before attach: {other:?}"),
    }
}

/// Once attached the connection is a normal session connection, so ping is a
/// genuine round trip and should measure the daemon, not the bridge.
#[test]
fn ping_after_attach_reaches_the_daemon() {
    let mut state = state_with_session();
    let out = state.api_request_to_legacy(&json!({"req": "ping", "id": 5}));
    match out.as_slice() {
        [Outbound::Legacy(value)] => assert_eq!(value["type"], "ping"),
        other => panic!("expected a forwarded ping: {other:?}"),
    }
}

/// The daemon closes the connection on a stateful request that arrives before
/// a subscribe. Forwarding one therefore does not just fail the request: it
/// destroys the client's whole connection, taking every other in-flight
/// request with it, and the SDK sees a bare EPIPE. Answer locally.
#[test]
fn stateful_requests_before_attach_are_refused_locally() {
    for req in [
        "send_message",
        "cancel",
        "soft_interrupt",
        "clear",
        "rewind",
        "get_history",
    ] {
        let mut state = BridgeState::default();
        let out = state.api_request_to_legacy(&json!({
            "req": req,
            "id": 7,
            "session_id": "session_does_not_exist",
        }));
        assert_eq!(out.len(), 1, "{req} should produce exactly one reply");
        let Outbound::Reply(frame) = &out[0] else {
            panic!("{req} was forwarded to the daemon, which will close the connection");
        };
        assert_eq!(frame.reply_to, Some(7));
        match &frame.event {
            ApiEvent::Error { code, message, .. } => {
                assert_eq!(*code, ErrorCode::UnknownSession, "{req}");
                assert!(
                    message.contains("session_does_not_exist"),
                    "{req} error should name the session: {message}"
                );
            }
            other => panic!("{req} expected an error frame, got {other:?}"),
        }
    }
}

/// The legacy protocol has no session field, so a request naming a *different*
/// session than the attached one would be applied to the attached one. A
/// `clear` or `rewind` aimed at the wrong id would then destroy a transcript
/// the caller never named.
#[test]
fn requests_for_another_session_do_not_hit_the_attached_one() {
    let mut state = state_with_session();
    let out = state.api_request_to_legacy(&json!({
        "req": "clear",
        "id": 9,
        "session_id": "some_other_session",
    }));
    let Outbound::Reply(frame) = &out[0] else {
        panic!("clear for another session must not reach the daemon");
    };
    match &frame.event {
        ApiEvent::Error { code, message, .. } => {
            assert_eq!(*code, ErrorCode::UnknownSession);
            assert!(message.contains("s1") && message.contains("some_other_session"));
        }
        other => panic!("expected an error frame, got {other:?}"),
    }
}

/// The guard must not break the normal path: the attached session's own id,
/// and an omitted id, both still reach the daemon.
#[test]
fn attached_requests_still_reach_the_daemon() {
    let mut state = state_with_session();
    let named = state.api_request_to_legacy(&json!({
        "req": "get_history", "id": 1, "session_id": "s1",
    }));
    assert!(matches!(named[0], Outbound::Legacy(_)), "explicit id");

    let bare = state.api_request_to_legacy(&json!({"req": "get_history", "id": 2}));
    assert!(matches!(bare[0], Outbound::Legacy(_)), "omitted id");
}

/// Reading around without attaching is the entire point of `peek_session` and
/// `list_sessions`, so the attach guard must leave them alone.
#[test]
fn browsing_requests_work_without_attaching() {
    let _home = ScopedRayuHome::new("browsing-without-attach");
    let mut state = BridgeState::default();
    for req in ["list_sessions", "peek_session", "ping"] {
        let out = state.api_request_to_legacy(&json!({
            "req": req, "id": 1, "session_id": "whatever",
        }));
        let Outbound::Reply(frame) = &out[0] else {
            panic!("{req} should be answered locally");
        };
        assert!(
            !matches!(frame.event, ApiEvent::Error { .. }),
            "{req} must not be refused by the attach guard: {:?}",
            frame.event
        );
    }
}

/// A client may pipeline: `create_session` then `send_message` without
/// awaiting the attach. The subscribe is already on the wire, so the daemon
/// will have a session by the time the message lands. Refusing here would
/// break the SDK's own `run()` path.
#[test]
fn a_message_pipelined_behind_create_session_is_forwarded() {
    let mut state = BridgeState::default();
    state.api_request_to_legacy(&json!({"req": "create_session", "id": 1}));
    let out = state.api_request_to_legacy(&json!({
        "req": "send_message", "id": 2, "content": "hi",
    }));
    let Outbound::Legacy(value) = &out[0] else {
        panic!("a pipelined message must reach the daemon, not be refused");
    };
    assert_eq!(value["type"], "message");
}

// --- Capabilities added to close the API coverage gaps --------------------

/// The catalog arrives on attach, so a picker must open without a round trip.
#[test]
fn list_models_is_answered_from_the_cached_catalog() {
    let mut state = state_with_session();
    state.legacy_event_to_api(&json!({
        "type": "available_models_updated",
        "provider_model": "claude-opus-5",
        "available_models": ["claude-opus-5", "claude-fable-5"],
    }));

    let out = state.api_request_to_legacy(&json!({"id": 9, "req": "list_models"}));
    match &out[..] {
        [Outbound::Reply(frame)] => match &frame.event {
            ApiEvent::Models {
                models, current, ..
            } => {
                assert_eq!(models, &["claude-opus-5", "claude-fable-5"]);
                assert_eq!(current.as_deref(), Some("claude-opus-5"));
            }
            other => panic!("unexpected: {other:?}"),
        },
        other => panic!("expected one local reply, got {other:?}"),
    }
}

#[test]
fn model_usage_survives_catalogs_and_live_updates_without_a_round_trip() {
    let mut state = state_with_session();
    let mut route = json!({"model":"test-model","provider":"OpenAI","api_method":"openai-oauth",
        "available":true,"detail":"ready", "usage":{"count":2,"last_used_unix_secs":30,
        "tracking_started_unix_secs":10,"selection_count":5,"last_selected_unix_secs":9}});
    let catalog = json!({"type":"available_models_updated","provider_model":"test-model",
        "available_models":["test-model"],"available_model_routes":[route.clone()]});
    state.legacy_event_to_api(&catalog);
    route["usage"]["count"] = json!(3);
    route["usage"]["last_used_unix_secs"] = json!(40);
    let frames = state.legacy_event_to_api(&json!({"type":"model_usage_updated","route":route}));
    let ApiEvent::RuntimeInfo { routes, .. } = &frames[0].event else {
        panic!("usage must push runtime info");
    };
    assert_eq!(routes[0].usage.as_ref().unwrap().count, 3);
    // A pending catalog reply must not undo a newer usage delta.
    state.legacy_event_to_api(&catalog);
    let out = state.api_request_to_legacy(&json!({"id":88,"req":"get_runtime_info"}));
    let [Outbound::Reply(frame)] = &out[..] else {
        panic!("warm cache must answer locally");
    };
    let ApiEvent::RuntimeInfo { routes, .. } = &frame.event else {
        panic!("expected runtime info");
    };
    let usage = routes[0].usage.as_ref().unwrap();
    assert_eq!(usage.count, 3);
    assert_eq!(usage.last_used_unix_secs, Some(40));
    assert_eq!(usage.selection_count, 5);
    assert_eq!(usage.tracking_started_unix_secs, Some(10));
}

#[test]
fn model_usage_before_catalog_is_retained_and_legacy_routes_stay_optional() {
    let mut state = state_with_session();
    let route = json!({"model":"m","provider":"OpenAI","api_method":"openai-oauth",
        "available":true,"detail":"ready"});
    let mut update = route.clone();
    update["usage"] = json!({"count":1,"last_used_unix_secs":20,"tracking_started_unix_secs":10});
    state.legacy_event_to_api(&json!({"type":"model_usage_updated","route":update}));
    state.legacy_event_to_api(
        &json!({"type":"available_models_updated","available_models":["m"],
        "available_model_routes":[route.clone()]}),
    );
    assert_eq!(state.available_routes[0].usage.as_ref().unwrap().count, 1);
    let legacy: rayucode_harness_api::ModelRouteInfo = serde_json::from_value(route).unwrap();
    assert_eq!(legacy.usage, None);
    assert!(serde_json::to_value(legacy).unwrap().get("usage").is_none());
    assert!(
        state
            .legacy_event_to_api(&json!({"type":"model_usage_updated","route":{"usage":"bad"}}))
            .is_empty()
    );
}

/// A client can ask before the catalog lands. Answering "no models" then would
/// be a lie that empties its picker, so the request waits for the real answer.
#[test]
fn list_models_before_the_catalog_asks_the_daemon() {
    let mut state = state_with_session();
    let out = state.api_request_to_legacy(&json!({"id": 9, "req": "list_models"}));
    match &out[..] {
        [Outbound::Legacy(value)] => assert_eq!(value["type"], "get_model_catalog"),
        other => panic!("expected a daemon round trip, got {other:?}"),
    }

    let legacy_id = match &out[0] {
        Outbound::Legacy(value) => value["id"].as_u64().unwrap(),
        _ => unreachable!(),
    };
    let frames = state.legacy_event_to_api(&json!({
        "type": "history", "id": legacy_id, "session_id": "s1",
        "available_models": ["a", "b"], "provider_model": "a",
    }));
    match &frames[0].event {
        ApiEvent::Models { models, .. } => assert_eq!(models, &["a", "b"]),
        other => panic!("unexpected: {other:?}"),
    }
    assert_eq!(frames[0].reply_to, Some(9));
}

/// A switch must resolve the caller's request *and* tell every other client
/// watching the session that the model moved under them.
#[test]
fn a_requested_model_change_replies_and_broadcasts() {
    let mut state = state_with_session();
    let out = state.api_request_to_legacy(&json!({
        "id": 4, "req": "set_model", "model": "claude-fable-5",
    }));
    let legacy_id = match &out[..] {
        [Outbound::Legacy(value)] => {
            assert_eq!(value["type"], "set_model");
            assert_eq!(value["model"], "claude-fable-5");
            value["id"].as_u64().unwrap()
        }
        other => panic!("expected a daemon request, got {other:?}"),
    };

    let frames = state.legacy_event_to_api(&json!({
        "type": "model_changed", "id": legacy_id,
        "model": "claude-fable-5", "provider_name": "anthropic",
    }));
    assert_eq!(frames.len(), 2, "expected a reply and a broadcast");
    assert_eq!(frames[0].reply_to, Some(4));
    assert!(matches!(frames[0].event, ApiEvent::Ok));
    assert_eq!(frames[1].reply_to, None);
    assert!(matches!(frames[1].event, ApiEvent::ModelInfo { .. }));
    // The cache must follow, or a picker reopened after the switch is wrong.
    assert_eq!(state.current_model.as_deref(), Some("claude-fable-5"));
}

/// The daemon reports a rejected switch in-band, on a success-shaped event.
/// Reporting success there would leave the client's picker showing a model
/// the session is not using.
#[test]
fn a_rejected_model_change_fails_the_request() {
    let mut state = state_with_session();
    let out = state.api_request_to_legacy(&json!({
        "id": 4, "req": "set_model", "model": "nope",
    }));
    let legacy_id = match &out[0] {
        Outbound::Legacy(value) => value["id"].as_u64().unwrap(),
        _ => unreachable!(),
    };
    let frames = state.legacy_event_to_api(&json!({
        "type": "model_changed", "id": legacy_id,
        "model": "nope", "error": "unknown model",
    }));
    match &frames[..] {
        [frame] => {
            assert_eq!(frame.reply_to, Some(4));
            match &frame.event {
                ApiEvent::Error { code, message, .. } => {
                    assert_eq!(*code, ErrorCode::InvalidRequest);
                    assert_eq!(message, "unknown model");
                }
                other => panic!("unexpected: {other:?}"),
            }
        }
        other => panic!("expected one error reply, got {other:?}"),
    }
    assert_eq!(
        state.current_model, None,
        "a failed switch must not be cached"
    );
}

#[test]
fn an_empty_model_is_refused_locally() {
    let mut state = state_with_session();
    let out = state.api_request_to_legacy(&json!({"id": 4, "req": "set_model", "model": ""}));
    match &out[..] {
        [Outbound::Reply(frame)] => {
            assert!(matches!(frame.event, ApiEvent::Error { .. }));
        }
        other => panic!("expected a local rejection, got {other:?}"),
    }
}

#[test]
fn reasoning_effort_reports_provider_refusal() {
    let mut state = state_with_session();
    let out = state.api_request_to_legacy(&json!({
        "id": 5, "req": "set_reasoning_effort", "effort": "max",
    }));
    let legacy_id = match &out[0] {
        Outbound::Legacy(value) => {
            assert_eq!(value["effort"], "max");
            value["id"].as_u64().unwrap()
        }
        _ => unreachable!(),
    };
    let frames = state.legacy_event_to_api(&json!({
        "type": "reasoning_effort_changed", "id": legacy_id,
        "error": "provider does not support reasoning effort",
    }));
    assert_eq!(frames[0].reply_to, Some(5));
    assert!(matches!(frames[0].event, ApiEvent::Error { .. }));
}

/// An effort change is identity, like a model change: every attached client
/// needs to hear it, not only the requester. A change made by another client
/// (no pending request here) must still arrive as a `model_info` broadcast,
/// and the requester's own change gets the broadcast after its `Ok`.
#[test]
fn reasoning_effort_changes_are_broadcast_as_model_info() {
    let mut state = state_with_session();

    // Unsolicited change (another client's request id): broadcast only.
    let frames = state.legacy_event_to_api(&json!({
        "type": "reasoning_effort_changed", "id": 999, "effort": "high",
    }));
    assert_eq!(frames.len(), 1);
    assert_eq!(frames[0].reply_to, None);
    match &frames[0].event {
        ApiEvent::ModelInfo {
            reasoning_effort, ..
        } => assert_eq!(reasoning_effort.as_deref(), Some("high")),
        other => panic!("expected model_info, got {other:?}"),
    }

    // The same effort again is not news: no broadcast.
    let frames = state.legacy_event_to_api(&json!({
        "type": "reasoning_effort_changed", "id": 999, "effort": "high",
    }));
    assert!(frames.is_empty(), "unchanged effort must not re-broadcast");

    // This client's own change: Ok reply first, then the broadcast.
    let out = state.api_request_to_legacy(&json!({
        "id": 7, "req": "set_reasoning_effort", "effort": "low",
    }));
    let legacy_id = match &out[0] {
        Outbound::Legacy(value) => value["id"].as_u64().unwrap(),
        _ => unreachable!(),
    };
    let frames = state.legacy_event_to_api(&json!({
        "type": "reasoning_effort_changed", "id": legacy_id, "effort": "low",
    }));
    assert_eq!(frames.len(), 2);
    assert_eq!(frames[0].reply_to, Some(7));
    assert!(matches!(frames[0].event, ApiEvent::Ok));
    assert!(matches!(
        &frames[1].event,
        ApiEvent::ModelInfo { reasoning_effort, .. }
            if reasoning_effort.as_deref() == Some("low")
    ));
}

/// Compaction can be refused (nothing to compact, a turn in flight) and the
/// daemon says so with `success: false`, not an error frame. Telling the
/// client "done" would claim work that never happened.
#[test]
fn a_refused_compaction_is_an_error_not_a_success() {
    let mut state = state_with_session();
    let out = state.api_request_to_legacy(&json!({"id": 6, "req": "compact"}));
    let legacy_id = match &out[0] {
        Outbound::Legacy(value) => value["id"].as_u64().unwrap(),
        _ => unreachable!(),
    };
    let frames = state.legacy_event_to_api(&json!({
        "type": "compact_result", "id": legacy_id,
        "message": "nothing to compact", "success": false,
    }));
    match &frames[0].event {
        ApiEvent::Error { message, .. } => assert_eq!(message, "nothing to compact"),
        other => panic!("unexpected: {other:?}"),
    }
}

#[test]
fn a_scheduled_compaction_reports_its_status() {
    let mut state = state_with_session();
    let out = state.api_request_to_legacy(&json!({"id": 6, "req": "compact"}));
    let legacy_id = match &out[0] {
        Outbound::Legacy(value) => value["id"].as_u64().unwrap(),
        _ => unreachable!(),
    };
    let frames = state.legacy_event_to_api(&json!({
        "type": "compact_result", "id": legacy_id,
        "message": "compacting in the background", "success": true,
    }));
    match &frames[0].event {
        ApiEvent::Compacted { message, .. } => assert_eq!(message, "compacting in the background"),
        other => panic!("unexpected: {other:?}"),
    }
}

/// Saving forwards the flag and label so the daemon can title the session.
#[test]
fn set_session_saved_forwards_flag_and_label() {
    let mut state = state_with_session();
    let save = state.api_request_to_legacy(&json!({
        "id": 7, "req": "set_session_saved", "saved": true, "label": "yc mcp",
    }));
    match &save[0] {
        Outbound::Legacy(value) => {
            assert_eq!(value["type"], "set_session_saved");
            assert_eq!(value["saved"], true);
            assert_eq!(value["label"], "yc mcp");
        }
        other => panic!("unexpected: {other:?}"),
    }
    let unsave = state.api_request_to_legacy(&json!({
        "id": 8, "req": "set_session_saved", "saved": false,
    }));
    match &unsave[0] {
        Outbound::Legacy(value) => {
            assert_eq!(value["saved"], false);
            assert!(value.get("label").is_none());
        }
        other => panic!("unexpected: {other:?}"),
    }
}

#[test]
fn set_session_env_requires_attachment_and_forwards_replacement() {
    let mut state = state_with_session();
    for env in [json!({"TOKEN": "private-secret", "EMPTY": ""}), json!({})] {
        let output = state.api_request_to_legacy(&json!({
            "id": 7, "req": "set_session_env", "env": env,
        }));
        let [Outbound::Legacy(legacy)] = &output[..] else {
            panic!("expected legacy setter");
        };
        assert_eq!(legacy["type"], "set_session_env");
        assert_eq!(legacy["env"], env);
    }
    for env in [Value::Null, json!([]), json!({"TOKEN": 42})] {
        let output = state.api_request_to_legacy(&json!({
            "id": 8, "req": "set_session_env", "env": env,
        }));
        assert!(matches!(
            &output[..],
            [Outbound::Reply(ServerFrame {
                event: ApiEvent::Error { .. },
                ..
            })]
        ));
    }
    let output = BridgeState::default().api_request_to_legacy(&json!({
        "id": 9, "req": "set_session_env", "env": {},
    }));
    assert!(matches!(
        &output[..],
        [Outbound::Reply(ServerFrame {
            event: ApiEvent::Error { .. },
            ..
        })]
    ));
}

/// Clearing a title is distinct from setting an empty one, so an absent title
/// must not be sent as `""`, which the daemon would store as a real title.
#[test]
fn renaming_distinguishes_clearing_from_setting() {
    let mut state = state_with_session();
    let set = state.api_request_to_legacy(&json!({
        "id": 7, "req": "rename_session", "title": "my session",
    }));
    match &set[0] {
        Outbound::Legacy(value) => assert_eq!(value["title"], "my session"),
        other => panic!("unexpected: {other:?}"),
    }

    let clear = state.api_request_to_legacy(&json!({"id": 8, "req": "rename_session"}));
    match &clear[0] {
        Outbound::Legacy(value) => assert!(
            value.get("title").is_none(),
            "a cleared title must be absent, not empty: {value}"
        ),
        other => panic!("unexpected: {other:?}"),
    }
}

#[test]
fn a_rename_push_becomes_a_typed_event() {
    let mut state = state_with_session();
    let frames = state.legacy_event_to_api(&json!({
        "type": "session_renamed", "session_id": "s1",
        "title": "my session", "display_title": "my session",
    }));
    match &frames[0].event {
        ApiEvent::SessionRenamed {
            session_id,
            title,
            display_title,
        } => {
            assert_eq!(session_id, "s1");
            assert_eq!(title.as_deref(), Some("my session"));
            assert_eq!(display_title, "my session");
        }
        other => panic!("unexpected: {other:?}"),
    }
}

/// Every capability request is stateful, so none may be forwarded before the
/// connection is attached: the daemon closes the connection on those.
#[test]
fn capability_requests_need_an_attached_session() {
    for (req, extra) in [
        ("list_models", json!({})),
        ("set_model", json!({"model": "x"})),
        ("set_reasoning_effort", json!({"effort": "high"})),
        ("compact", json!({})),
        ("rename_session", json!({})),
        ("rewind_undo", json!({})),
        ("cancel_soft_interrupts", json!({})),
        ("background_tool", json!({})),
    ] {
        let mut state = BridgeState::default();
        let mut request = json!({"id": 1, "req": req});
        for (key, value) in extra.as_object().unwrap() {
            request[key] = value.clone();
        }
        let out = state.api_request_to_legacy(&request);
        match &out[..] {
            [Outbound::Reply(frame)] => match &frame.event {
                ApiEvent::Error { code, .. } => assert_eq!(
                    *code,
                    ErrorCode::UnknownSession,
                    "{req} should report an unattached session"
                ),
                other => panic!("{req}: unexpected {other:?}"),
            },
            other => panic!("{req} reached the daemon unattached: {other:?}"),
        }
    }
}

#[test]
fn another_sessions_broadcast_does_not_replace_the_attachment() {
    let home = ScopedRayuHome::new("other-session-broadcast");
    write_session_record(&home.path, "session_retriever_1_a", Path::new("/workspace"));
    let mut state = BridgeState::default();
    let attach = state.api_request_to_legacy(&json!({
        "id": 7,
        "req": "attach_session",
        "session_id": "session_retriever_1_a",
    }));
    let state_id = match &attach[1] {
        Outbound::Legacy(value) => value["id"].as_u64().expect("state request id"),
        other => panic!("unexpected attach output: {other:?}"),
    };
    state.legacy_event_to_api(&json!({
        "type": "state",
        "id": state_id,
        "session_id": "session_retriever_1_a",
    }));

    state.legacy_event_to_api(&json!({
        "type": "session",
        "session_id": "session_pawprint_2_b",
    }));

    assert!(matches!(
        state
            .api_request_to_legacy(&json!({
                "id": 8,
                "req": "send_message",
                "session_id": "session_retriever_1_a",
                "content": "still routed to the attached session",
            }))
            .as_slice(),
        [Outbound::Legacy(_)]
    ));
}

#[test]
fn another_sessions_state_does_not_replace_the_attachment() {
    let home = ScopedRayuHome::new("other-session-state");
    write_session_record(&home.path, "session_retriever_1_a", Path::new("/workspace"));
    let mut state = BridgeState::default();
    let attach = state.api_request_to_legacy(&json!({
        "id": 7,
        "req": "attach_session",
        "session_id": "session_retriever_1_a",
    }));
    let state_id = match &attach[1] {
        Outbound::Legacy(value) => value["id"].as_u64().expect("state request id"),
        other => panic!("unexpected attach output: {other:?}"),
    };
    state.legacy_event_to_api(&json!({
        "type": "state",
        "id": state_id,
        "session_id": "session_retriever_1_a",
    }));

    state.legacy_event_to_api(&json!({
        "type": "state",
        "id": state_id + 100,
        "session_id": "session_pawprint_2_b",
    }));

    assert!(matches!(
        state
            .api_request_to_legacy(&json!({
                "id": 8,
                "req": "send_message",
                "session_id": "session_retriever_1_a",
                "content": "still routed to the attached session",
            }))
            .as_slice(),
        [Outbound::Legacy(_)]
    ));
}

#[test]
fn legacy_request_ids_are_unique_across_bridge_connections() {
    let home = ScopedRayuHome::new("unique-legacy-request-ids");
    write_session_record(&home.path, "session_first", Path::new("/workspace/first"));
    write_session_record(&home.path, "session_second", Path::new("/workspace/second"));
    let mut first = BridgeState::default();
    let mut second = BridgeState::default();
    let first_attach = first.api_request_to_legacy(&json!({
        "id": 1,
        "req": "attach_session",
        "session_id": "session_first",
    }));
    let second_attach = second.api_request_to_legacy(&json!({
        "id": 1,
        "req": "attach_session",
        "session_id": "session_second",
    }));
    let request_id = |outbound: &[Outbound]| match &outbound[1] {
        Outbound::Legacy(value) => value["id"].as_u64().expect("state request id"),
        other => panic!("unexpected attach output: {other:?}"),
    };

    assert_ne!(request_id(&first_attach), request_id(&second_attach));
}

#[test]
fn colliding_state_id_for_another_target_does_not_complete_attach() {
    let home = ScopedRayuHome::new("colliding-state-id");
    write_session_record(&home.path, "session_wanted", Path::new("/workspace"));
    let mut state = BridgeState::default();
    let attach = state.api_request_to_legacy(&json!({
        "id": 7,
        "req": "attach_session",
        "session_id": "session_wanted",
    }));
    let state_id = match &attach[1] {
        Outbound::Legacy(value) => value["id"].as_u64().expect("state request id"),
        other => panic!("unexpected attach output: {other:?}"),
    };

    assert!(
        state
            .legacy_event_to_api(&json!({
                "type": "state",
                "id": state_id,
                "session_id": "session_other",
            }))
            .is_empty()
    );
    assert!(state.session_id.is_none());
}

/// A session id becomes a filesystem path, so it must be treated as untrusted.
///
/// The id arrives straight off the wire and is interpolated into
/// `<home>/sessions/<id>.json`. Without validation, a traversal id is a
/// readable path, and `peek_session` returns whatever it finds there.
#[test]
fn a_session_id_cannot_escape_the_sessions_directory() {
    for hostile in [
        "../../../etc/passwd",
        "../.ssh/id_rsa",
        "a/b",
        "a\\b",
        "..",
        "",
        "with space",
        "semi;colon",
    ] {
        assert!(
            BridgeState::session_record_path(hostile).is_none(),
            "`{hostile}` must not resolve to a session record path"
        );
    }
}

#[test]
fn a_plain_session_id_still_resolves() {
    let path = BridgeState::session_record_path("session_otter_1785728596263_80eb5ad6012a1864")
        .expect("a normal session id must resolve");
    assert!(path.ends_with("session_otter_1785728596263_80eb5ad6012a1864.json"));
    assert!(
        path.parent().is_some_and(|dir| dir.ends_with("sessions")),
        "records live in the sessions directory: {}",
        path.display()
    );
}

/// Session records must be read from the *instance's* home, not the user's.
///
/// `launch()` gives an embedded instance its own `RAYU_HOME` precisely so it
/// cannot see the user's work. Reading the user's home directly made
/// `peek_session` return the real transcripts of the rayu instance the user runs
/// interactively, from a client that was supposed to be sandboxed.
#[test]
fn session_records_are_read_from_the_instance_home() {
    let home = ScopedRayuHome::new("instance-home");
    let path = BridgeState::session_record_path("session_x_1_a");
    let path = path.expect("a normal session id must resolve");
    assert!(
        path.starts_with(&home.path),
        "RAYU_HOME must scope session records, got {}",
        path.display()
    );
}

#[test]
fn unattached_list_sessions_handles_no_session_candidates() {
    let home = ScopedRayuHome::new("empty-session-discovery");
    let sessions_dir = home.path.join("sessions");
    let mut state = BridgeState::default();

    // Missing directory, empty directory, and entries that are all filtered out.
    for layout in 0..3 {
        if layout == 1 {
            std::fs::create_dir(&sessions_dir).unwrap();
        } else if layout == 2 {
            std::fs::write(sessions_dir.join("not-a-session.txt"), "ignored").unwrap();
            std::fs::create_dir(sessions_dir.join("directory.json")).unwrap();
        }
        for limit in [None, Some(0), Some(10)] {
            let event = only_reply_event(state.api_request_to_legacy(&json!({
                "req": "list_sessions", "id": 1, "limit": limit,
            })));
            assert_eq!(event, ApiEvent::Sessions { sessions: vec![] });
            assert_eq!(
                only_reply_event(state.api_request_to_legacy(&json!({"req": "ping", "id": 2}))),
                ApiEvent::Pong,
            );
        }
    }

    write_session_record(&home.path, "first_session", &home.path);
    assert_eq!(BridgeState::stored_session_ids(None), ["first_session"]);
}

#[test]
fn user_connections_are_global_independent_and_fresh_in_list_metadata() {
    let home = ScopedRayuHome::new("global-user-presence");
    for id in [
        "connected-idle",
        "connected-busy",
        "loaded-history",
        "headless",
    ] {
        write_session_record(&home.path, id, &home.path);
    }
    let mut state = BridgeState {
        user_connected_sessions: ["connected-idle".into(), "connected-busy".into()]
            .into_iter()
            .collect(),
        ..Default::default()
    };
    let ApiEvent::Sessions { sessions } =
        only_reply_event(state.api_request_to_legacy(&json!({"req":"list_sessions","id":7})))
    else {
        panic!("expected list");
    };
    for session in sessions {
        assert_eq!(
            session.user_connected,
            session.session_id.starts_with("connected-")
        );
        assert_eq!(
            session.status, "idle",
            "connection truth must not overwrite lifecycle/attachment status"
        );
    }
    let ApiEvent::Sessions { sessions: limited } = only_reply_event(
        state.api_request_to_legacy(&json!({"req":"list_sessions","id":9,"limit":0})),
    ) else {
        panic!("expected list");
    };
    assert_eq!(
        limited.len(),
        2,
        "connected idle users survive an empty recency page"
    );
    assert!(limited.iter().all(|session| session.user_connected));
    state.user_connected_sessions.clear();
    let ApiEvent::Sessions { sessions } =
        only_reply_event(state.api_request_to_legacy(&json!({"req":"list_sessions","id":8})))
    else {
        panic!("expected list");
    };
    assert!(sessions.iter().all(|session| !session.user_connected));
    let legacy: SessionInfo =
        serde_json::from_value(json!({"session_id":"legacy","status":"idle"})).unwrap();
    assert!(!legacy.user_connected);
}

#[test]
fn unattached_list_sessions_discovers_all_persisted_records() {
    let home = ScopedRayuHome::new("persisted-discovery");
    let first_root = home.path.join("first-project");
    let second_root = home.path.join("second-project");
    std::fs::create_dir_all(&first_root).unwrap();
    std::fs::create_dir_all(&second_root).unwrap();
    write_session_record_with_titles(
        &home.path,
        "persisted_one",
        &first_root,
        Some("  Generated first title  "),
        None,
    );
    write_session_record_with_titles(
        &home.path,
        "persisted_two",
        &second_root,
        Some("Generated second title"),
        Some("  Custom second title  "),
    );
    std::fs::write(home.path.join("sessions/not-a-session.txt"), "ignored").unwrap();

    let event = only_reply_event(
        BridgeState::default().api_request_to_legacy(&json!({"req": "list_sessions", "id": 1})),
    );
    let ApiEvent::Sessions { sessions } = event else {
        panic!("expected sessions reply, got {event:?}");
    };
    assert_eq!(
        sessions
            .iter()
            .map(|session| session.session_id.as_str())
            .collect::<Vec<_>>(),
        ["persisted_one", "persisted_two"]
    );
    assert_eq!(sessions[0].working_dir.as_deref(), first_root.to_str());
    assert_eq!(sessions[1].working_dir.as_deref(), second_root.to_str());
    assert_eq!(sessions[0].title.as_deref(), Some("Generated first title"));
    assert_eq!(sessions[1].title.as_deref(), Some("Custom second title"));
}

#[test]
fn limited_session_list_reads_compact_index_without_transcript_records() {
    let home = ScopedRayuHome::new("metadata-index");
    assert!(BridgeState::recent_session_index_entries().is_empty());
    let mut connection = Connection::open(home.path.join("session-metadata-v1.sqlite3")).unwrap();
    let transaction = connection.transaction().unwrap();
    for index in 0..100 {
        transaction
            .execute(
                "INSERT INTO recent_sessions (
                     session_id, working_dir, todo_title, saved, updated_at_ms,
                     last_active_at_ms, save_label
                 ) VALUES (?1, '/indexed/project', ?2, ?4, ?3, ?3, ?5)",
                params![
                    format!("indexed_{index:03}"),
                    format!("Indexed goal {index}"),
                    index,
                    index == 99,
                    (index == 99).then_some("investor catch up"),
                ],
            )
            .unwrap();
    }
    transaction.commit().unwrap();

    let event = only_reply_event(
        BridgeState::default()
            .api_request_to_legacy(&json!({"req": "list_sessions", "id": 1, "limit": 100})),
    );
    let ApiEvent::Sessions { sessions } = event else {
        panic!("expected sessions reply, got {event:?}");
    };
    assert_eq!(sessions.len(), 100);
    let newest = sessions
        .iter()
        .find(|session| session.session_id == "indexed_099")
        .expect("indexed newest session");
    assert!(newest.saved);
    assert_eq!(newest.save_label.as_deref(), Some("investor catch up"));
    assert_eq!(newest.updated_at_ms, Some(99));
    assert_eq!(newest.last_active_at_ms, Some(99));
    // A save label is the name the user chose, so it outranks derived titles.
    assert_eq!(newest.title.as_deref(), Some("investor catch up"));
    assert!(
        sessions
            .iter()
            .filter(|session| session.session_id != "indexed_099")
            .all(|session| {
                session
                    .title
                    .as_deref()
                    .is_some_and(|title| title.starts_with("Indexed goal "))
            })
    );
}

#[test]
fn runtime_info_reports_the_active_provider_and_complete_route_catalog() {
    let mut state = state_with_session();
    state.legacy_event_to_api(&json!({
        "type": "available_models_updated",
        "provider_name": "anthropic",
        "provider_model": "claude-sonnet",
        "reasoning_effort": "high",
        "resolved_credential": "oauth",
        "available_models": ["claude-sonnet", "gemini-pro"],
        "available_model_routes": [
            {
                "model": "claude-sonnet",
                "provider": "anthropic",
                "api_method": "messages",
                "available": true,
                "detail": "ready"
            },
            {
                "model": "gemini-pro",
                "provider": "gemini",
                "api_method": "generateContent",
                "available": false,
                "detail": "credential missing"
            }
        ]
    }));

    let event = only_reply_event(state.api_request_to_legacy(&json!({
        "req": "get_runtime_info",
        "id": 4,
        "session_id": "s1"
    })));
    let ApiEvent::RuntimeInfo {
        session_id,
        provider,
        model,
        reasoning_effort,
        auth_method,
        routes,
        ..
    } = event
    else {
        panic!("expected runtime info, got {event:?}");
    };
    assert_eq!(session_id, "s1");
    assert_eq!(provider.as_deref(), Some("anthropic"));
    assert_eq!(model.as_deref(), Some("claude-sonnet"));
    assert_eq!(reasoning_effort.as_deref(), Some("high"));
    // The daemon's resolved credential travels with the identity, so a
    // client never has to guess it from a model that has both routes.
    assert_eq!(auth_method.as_deref(), Some("oauth"));
    assert_eq!(routes.len(), 2);
    assert_eq!(routes[1].provider, "gemini");
    assert!(!routes[1].available);
}

#[test]
fn retention_never_archives_users_connected_in_other_windows() {
    let home = ScopedRayuHome::new("connected-retention");
    let old_time = SystemTime::now() - std::time::Duration::from_secs(3 * 86_400);
    for id in ["old-connected", "old-disconnected"] {
        let path = write_session_record(&home.path, id, &home.path);
        std::fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_times(std::fs::FileTimes::new().set_modified(old_time))
            .unwrap();
    }
    let mut state = BridgeState {
        user_connected_sessions: ["old-connected".into()].into_iter().collect(),
        ..Default::default()
    };
    only_reply_event(state.api_request_to_legacy(
        &json!({"req":"set_retention_policy","id":1,"archive_after_days":1}),
    ));
    let ApiEvent::Sessions { sessions } = only_reply_event(
        state.api_request_to_legacy(&json!({"req":"list_sessions","id":2,"include_archived":true})),
    ) else {
        panic!("expected list");
    };
    let connected = sessions
        .iter()
        .find(|session| session.session_id == "old-connected")
        .unwrap();
    assert!(connected.user_connected);
    assert!(!connected.archived);
    assert!(
        sessions
            .iter()
            .find(|session| session.session_id == "old-disconnected")
            .unwrap()
            .archived
    );
}

#[test]
fn archive_restore_and_retention_are_reversible_and_owner_only() {
    let home = ScopedRayuHome::new("archive");
    let root = home.path.join("project");
    std::fs::create_dir_all(&root).unwrap();
    write_session_record(&home.path, "recent_session", &root);
    let old_record = write_session_record(&home.path, "old_session", &root);
    let old_time = SystemTime::now() - std::time::Duration::from_secs(3 * 86_400);
    std::fs::File::options()
        .write(true)
        .open(&old_record)
        .unwrap()
        .set_times(std::fs::FileTimes::new().set_modified(old_time))
        .unwrap();

    let mut state = BridgeState::default();
    assert!(matches!(
        only_reply_event(state.api_request_to_legacy(&json!({
            "req": "archive_session",
            "id": 1,
            "session_id": "recent_session"
        }))),
        ApiEvent::Ok
    ));
    let ApiEvent::Sessions { sessions } =
        only_reply_event(state.api_request_to_legacy(&json!({"req": "list_sessions", "id": 2})))
    else {
        panic!("expected sessions");
    };
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].session_id, "old_session");

    assert!(matches!(
        only_reply_event(state.api_request_to_legacy(&json!({
            "req": "restore_session",
            "id": 3,
            "session_id": "recent_session"
        }))),
        ApiEvent::Ok
    ));
    assert!(matches!(
        only_reply_event(state.api_request_to_legacy(&json!({
            "req": "set_retention_policy",
            "id": 4,
            "archive_after_days": 1
        }))),
        ApiEvent::Ok
    ));

    let ApiEvent::Sessions { sessions } = only_reply_event(state.api_request_to_legacy(&json!({
        "req": "list_sessions",
        "id": 5,
        "include_archived": true
    }))) else {
        panic!("expected sessions");
    };
    let old = sessions
        .iter()
        .find(|session| session.session_id == "old_session")
        .expect("old session remains restorable");
    assert!(old.archived);
    assert!(old.archived_at_ms.is_some());
    let recent = sessions
        .iter()
        .find(|session| session.session_id == "recent_session")
        .expect("restored session is listed");
    assert!(!recent.archived);

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(home.path.join("sdk-archive.json"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
        let home_mode = std::fs::metadata(&home.path).unwrap().permissions().mode() & 0o777;
        assert_eq!(home_mode, 0o700);
    }
}

#[test]
fn notify_auth_changed_is_secret_free_and_acknowledged() {
    let mut state = BridgeState::default();
    let outbound = state.api_request_to_legacy(&json!({
        "req": "notify_auth_changed", "id": 42, "provider": "openai"
    }));
    let [Outbound::Legacy(notify)] = outbound.as_slice() else {
        panic!("expected one non-transcript control request");
    };
    assert_eq!(notify["type"], "notify_auth_changed");
    assert_eq!(notify["provider"], "openai");
    assert!(notify.get("content").is_none());
    let frames = state.legacy_event_to_api(&json!({"type": "ack", "id": notify["id"]}));
    assert_eq!(frames[0].reply_to, Some(42));
    assert!(matches!(frames[0].event, ApiEvent::Ok));
    let event = only_reply_event(state.api_request_to_legacy(&json!({
        "req": "notify_auth_changed", "id": 43, "provider": "invalid\nprivate-fixture-secret"
    })));
    assert!(matches!(
        event,
        ApiEvent::Error {
            code: ErrorCode::InvalidRequest,
            ..
        }
    ));
    assert!(!format!("{event:?}").contains("private-fixture-secret"));
}

#[test]
fn usage_invalidation_maps_each_provider_and_rejects_bad_input() {
    for (provider, legacy_type) in [
        ("claude", "invalidate_anthropic_usage"),
        ("openai", "invalidate_openai_usage"),
    ] {
        for label in [None, Some("work")] {
            let mut state = BridgeState::default();
            let mut request = json!({"req": "invalidate_usage", "id": 7, "provider": provider});
            if let Some(label) = label {
                request["account_label"] = json!(label);
            }
            let outbound = state.api_request_to_legacy(&request);
            let [Outbound::Legacy(legacy)] = outbound.as_slice() else {
                panic!("expected one control request");
            };
            assert_eq!(legacy["type"], legacy_type);
            assert_eq!(legacy["account_label"].as_str(), label);
            let frames = state.legacy_event_to_api(&json!({"type": "ack", "id": legacy["id"]}));
            assert_eq!(frames[0].reply_to, Some(7));
            assert!(matches!(frames[0].event, ApiEvent::Ok));
            // The daemon's trailing `done` must not be mistaken for a turn ending.
            assert!(
                state
                    .legacy_event_to_api(&json!({"type": "done", "id": legacy["id"]}))
                    .is_empty()
            );
        }
    }
    for request in [
        json!({"req": "invalidate_usage", "id": 8, "provider": "gemini"}),
        json!({"req": "invalidate_usage", "id": 9, "provider": "claude", "account_label": ""}),
        json!({"req": "invalidate_usage", "id": 10, "provider": "openai", "account_label": "a\nb"}),
    ] {
        let event = only_reply_event(BridgeState::default().api_request_to_legacy(&request));
        assert!(matches!(
            event,
            ApiEvent::Error {
                code: ErrorCode::InvalidRequest,
                ..
            }
        ));
    }
}

#[test]
fn credential_provisioning_normalizes_gemini_and_supports_rayu() {
    let home = ScopedRayuHome::new("credentials");
    let config = home.path.join("config/rayucode");
    std::fs::create_dir_all(&config).unwrap();
    std::fs::write(
        config.join("gemini.env"),
        "GOOGLE_API_KEY=stale\nKEEP_ME=yes\n",
    )
    .unwrap();
    let mut state = BridgeState::default();

    let outbound = state.api_request_to_legacy(&json!({
        "req": "set_api_key",
        "id": 7,
        "provider": "google-gemini",
        "api_key": "gemini-secret"
    }));
    let [Outbound::Legacy(notify)] = outbound.as_slice() else {
        panic!("credential change should notify the daemon: {outbound:?}");
    };
    assert_eq!(notify["provider"], "gemini");
    let legacy_id = notify["id"].as_u64().unwrap();
    let frames = state.legacy_event_to_api(&json!({"type": "ack", "id": legacy_id}));
    assert!(matches!(
        &frames[0].event,
        ApiEvent::CredentialUpdated { provider, configured }
            if provider == "gemini" && *configured
    ));
    let gemini = std::fs::read_to_string(config.join("gemini.env")).unwrap();
    assert!(gemini.contains("GEMINI_API_KEY=gemini-secret\n"));
    assert!(gemini.contains("KEEP_ME=yes\n"));
    assert!(!gemini.contains("GOOGLE_API_KEY"));

    let outbound = state.api_request_to_legacy(&json!({
        "req": "set_api_key",
        "id": 8,
        "provider": "subscription",
        "api_key": "rayu-secret"
    }));
    let [Outbound::Legacy(notify)] = outbound.as_slice() else {
        panic!("rayu credential should notify the daemon: {outbound:?}");
    };
    assert_eq!(notify["provider"], "rayu");
    assert_eq!(
        std::fs::read_to_string(config.join("rayu.env")).unwrap(),
        "RAYU_API_KEY=rayu-secret\n"
    );

    // Setting a Rayu API key via alias `rayu-api` clears any prior OAuth session
    // and account caches so the runtime immediately switches to the API key.
    let session_path = home.path.join("rayu-auth.json");
    let entitlements_path = home.path.join("rayu-entitlements.json");
    std::fs::write(
        &session_path,
        r#"{"accessToken":"old-jwt","refreshToken":"old-rt","expiresAt":9999999999999,"user":{"id":1,"email":"a@b.test","displayName":"A","avatarUrl":null,"role":"user"}}"#,
    )
    .unwrap();
    std::fs::write(&entitlements_path, "{}").unwrap();

    let outbound = state.api_request_to_legacy(&json!({
        "req": "set_api_key",
        "id": 80,
        "provider": "rayu-api",
        "api_key": "rayu_sk_live_bridge_switch"
    }));
    let [Outbound::Legacy(notify)] = outbound.as_slice() else {
        panic!("rayu-api set_api_key should notify the daemon: {outbound:?}");
    };
    assert_eq!(notify["provider"], "rayu");
    assert_eq!(
        std::fs::read_to_string(config.join("rayu.env")).unwrap(),
        "RAYU_API_KEY=rayu_sk_live_bridge_switch\n"
    );
    assert!(
        !session_path.exists(),
        "set_api_key(rayu-api) must clear prior OAuth session file"
    );
    assert!(
        !entitlements_path.exists(),
        "set_api_key(rayu-api) must clear stale account caches"
    );

    // Clearing the Rayu API key removes RAYU_API_KEY and apikey state while preserving
    // any separate OAuth session file.
    std::fs::write(
        &session_path,
        r#"{"accessToken":"fresh-jwt","refreshToken":"fresh-rt","expiresAt":9999999999999,"user":{"id":1,"email":"a@b.test","displayName":"A","avatarUrl":null,"role":"user"}}"#,
    )
    .unwrap();
    let apikey_state = home.path.join("rayu-apikey-state.json");
    std::fs::write(&apikey_state, "{}").unwrap();
    let outbound = state.api_request_to_legacy(&json!({
        "req": "clear_api_key",
        "id": 81,
        "provider": "rayu-api"
    }));
    let [Outbound::Legacy(notify)] = outbound.as_slice() else {
        panic!("rayu-api clear_api_key should notify the daemon: {outbound:?}");
    };
    assert_eq!(notify["provider"], "rayu");
    assert!(
        !std::fs::read_to_string(config.join("rayu.env"))
            .unwrap()
            .contains("RAYU_API_KEY=")
    );
    assert!(!apikey_state.exists());
    assert!(
        session_path.exists(),
        "clear_api_key(rayu-api) must not remove a separate OAuth session"
    );

    let event = only_reply_event(state.api_request_to_legacy(&json!({
        "req": "set_api_key",
        "id": 9,
        "provider": "gemini",
        "api_key": "line one\nline two"
    })));
    assert!(matches!(
        event,
        ApiEvent::Error {
            code: ErrorCode::InvalidRequest,
            ..
        }
    ));

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&config).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            std::fs::metadata(config.join("gemini.env"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }
}

#[cfg(unix)]
#[test]
fn owner_only_writes_refuse_symlink_targets_and_directories() {
    use std::os::unix::fs::symlink;

    let home = ScopedRayuHome::new("credential-symlinks");
    let outside_file = home.path.join("outside.env");
    std::fs::write(&outside_file, "unchanged\n").unwrap();
    let config = home.path.join("config/rayucode");
    std::fs::create_dir_all(&config).unwrap();
    symlink(&outside_file, config.join("gemini.env")).unwrap();
    let mut state = BridgeState::default();
    let event = only_reply_event(state.api_request_to_legacy(&json!({
        "req": "set_api_key",
        "id": 1,
        "provider": "gemini",
        "api_key": "must-not-land"
    })));
    assert!(matches!(
        event,
        ApiEvent::Error {
            code: ErrorCode::Internal,
            ..
        }
    ));
    assert_eq!(
        std::fs::read_to_string(&outside_file).unwrap(),
        "unchanged\n"
    );

    std::fs::remove_file(config.join("gemini.env")).unwrap();
    std::fs::remove_dir(&config).unwrap();
    let outside_dir = home.path.join("outside-config");
    std::fs::create_dir_all(&outside_dir).unwrap();
    symlink(&outside_dir, &config).unwrap();
    let event = only_reply_event(BridgeState::default().api_request_to_legacy(&json!({
        "req": "set_api_key",
        "id": 2,
        "provider": "rayu",
        "api_key": "must-not-land"
    })));
    assert!(matches!(
        event,
        ApiEvent::Error {
            code: ErrorCode::Internal,
            ..
        }
    ));
    assert!(!outside_dir.join("rayu.env").exists());
}

#[test]
fn rayu_only_bridge_rejects_third_party_credentials_and_scopes_rayu_key_to_product() {
    let _rayu_only = rayucode_build_meta::scoped_other_providers_enabled_for_tests(false);
    let home = ScopedRayuHome::new("rayu-only-creds");
    let config = home.path.join("config/rayucode");
    std::fs::create_dir_all(&config).unwrap();

    let cli_session = home.path.join("rayu-auth.json");
    let vscode_session = home.path.join("auth").join("vscode.json");
    std::fs::create_dir_all(vscode_session.parent().unwrap()).unwrap();
    let session_json = r#"{"accessToken":"jwt","refreshToken":"rt","expiresAt":9999999999999,"user":{"id":1,"email":"a@b.test","displayName":"A","avatarUrl":null,"role":"user"}}"#;
    std::fs::write(&cli_session, session_json).unwrap();
    std::fs::write(&vscode_session, session_json).unwrap();

    let mut state = BridgeState::default();
    state.client_product = Some(rayucode_base::product::Product::Vscode);

    for forbidden in [
        "openai",
        "openai-api",
        "anthropic",
        "claude",
        "claude-api",
        "gemini",
        "openrouter",
        "cursor",
    ] {
        let set_event = only_reply_event(state.api_request_to_legacy(&json!({
            "req": "set_api_key",
            "id": 100,
            "provider": forbidden,
            "api_key": "sk-forbidden"
        })));
        assert!(
            matches!(
                set_event,
                ApiEvent::Error {
                    code: ErrorCode::InvalidRequest,
                    ..
                }
            ),
            "expected InvalidRequest for third-party set_api_key({forbidden}), got {set_event:?}"
        );

        let clear_event = only_reply_event(state.api_request_to_legacy(&json!({
            "req": "clear_api_key",
            "id": 101,
            "provider": forbidden
        })));
        assert!(
            matches!(
                clear_event,
                ApiEvent::Error {
                    code: ErrorCode::InvalidRequest,
                    ..
                }
            ),
            "expected InvalidRequest for third-party clear_api_key({forbidden}), got {clear_event:?}"
        );

        let notify_event = only_reply_event(state.api_request_to_legacy(&json!({
            "req": "notify_auth_changed",
            "id": 102,
            "provider": forbidden
        })));
        assert!(
            matches!(
                notify_event,
                ApiEvent::Error {
                    code: ErrorCode::InvalidRequest,
                    ..
                }
            ),
            "expected InvalidRequest for third-party notify_auth_changed({forbidden}), got {notify_event:?}"
        );
    }
    assert!(!config.join("openai.env").exists());
    assert!(!config.join("anthropic.env").exists());
    assert!(!config.join("gemini.env").exists());
    assert!(!config.join("openrouter.env").exists());
    assert!(!config.join("cursor.env").exists());

    // invalidate_usage accepts rayu cleanly and rejects third-party providers
    let rayu_usage_event = only_reply_event(state.api_request_to_legacy(&json!({
        "req": "invalidate_usage",
        "id": 103,
        "provider": "rayu"
    })));
    assert!(matches!(rayu_usage_event, ApiEvent::Ok));
    let openai_usage_event = only_reply_event(state.api_request_to_legacy(&json!({
        "req": "invalidate_usage",
        "id": 104,
        "provider": "openai"
    })));
    assert!(matches!(
        openai_usage_event,
        ApiEvent::Error {
            code: ErrorCode::InvalidRequest,
            ..
        }
    ));

    // Setting Rayu API key from VS Code clears auth/vscode.json while preserving CLI rayu-auth.json
    let outbound = state.api_request_to_legacy(&json!({
        "req": "set_api_key",
        "id": 105,
        "provider": "rayu",
        "api_key": "rayu_sk_live_vscode_only"
    }));
    let [Outbound::Legacy(notify)] = outbound.as_slice() else {
        panic!("rayu set_api_key should notify daemon: {outbound:?}");
    };
    assert_eq!(notify["provider"], "rayu");
    assert_eq!(notify["client_product"], "vscode");
    assert!(!vscode_session.exists());
    assert!(
        cli_session.exists(),
        "VS Code set_api_key must not wipe CLI rayu-auth.json"
    );
}

#[cfg(unix)]
#[test]
fn rooted_file_operations_reject_traversal_and_symlink_escapes_and_bound_results() {
    use std::os::unix::fs::symlink;

    let home = ScopedRayuHome::new("rooted-files");
    let root = home.path.join("project");
    let outside = home.path.join("outside");
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(root.join("src/unicode.txt"), "éx secret\n").unwrap();
    for index in 0..8 {
        std::fs::write(root.join(format!("src/match-{index}.txt")), "needle\n").unwrap();
    }
    std::fs::write(outside.join("outside-secret.txt"), "outside needle\n").unwrap();
    symlink(&outside, root.join("escape")).unwrap();
    write_session_record(&home.path, "s1", &root);
    let mut state = state_with_session();

    for hostile in ["../outside/outside-secret.txt", "escape/outside-secret.txt"] {
        let event = only_reply_event(state.api_request_to_legacy(&json!({
            "req": "read_file",
            "id": 1,
            "session_id": "s1",
            "path": hostile
        })));
        assert!(matches!(
            event,
            ApiEvent::Error {
                code: ErrorCode::InvalidRequest,
                ..
            }
        ));
    }

    let event = only_reply_event(state.api_request_to_legacy(&json!({
        "req": "read_file",
        "id": 2,
        "session_id": "s1",
        "path": "src/unicode.txt",
        "max_bytes": 2
    })));
    assert!(matches!(
        event,
        ApiEvent::FileContent {
            content,
            truncated: true,
            ..
        } if content == "é"
    ));

    let event = only_reply_event(state.api_request_to_legacy(&json!({
        "req": "find_files",
        "id": 3,
        "session_id": "s1",
        "query": "outside-secret",
        "limit": 1000000
    })));
    assert!(matches!(event, ApiEvent::Files { paths, .. } if paths.is_empty()));

    let event = only_reply_event(state.api_request_to_legacy(&json!({
        "req": "search_text",
        "id": 4,
        "session_id": "s1",
        "query": "needle",
        "limit": 3
    })));
    let ApiEvent::TextMatches { matches, .. } = event else {
        panic!("expected bounded text matches, got {event:?}");
    };
    assert_eq!(matches.len(), 3);
    assert!(
        matches
            .iter()
            .all(|found| !found.path.starts_with("escape/"))
    );

    let event = only_reply_event(state.api_request_to_legacy(&json!({
        "req": "file_status",
        "id": 5,
        "session_id": "s1",
        "path": "src/missing.txt"
    })));
    assert!(matches!(
        event,
        ApiEvent::FileStatus {
            exists: false,
            ref kind,
            ..
        } if kind == "missing"
    ));
}

#[test]
fn an_empty_catalog_replaces_stale_models_and_is_cached() {
    let mut state = state_with_session();
    state.legacy_event_to_api(&json!({
        "type": "available_models_updated", "available_models": ["old-model"]
    }));
    let frames = state.legacy_event_to_api(&json!({
        "type": "available_models_updated", "available_models": [],
        "available_model_routes": []
    }));
    assert!(matches!(&frames[1].event, ApiEvent::RuntimeInfo { routes, .. } if routes.is_empty()));
    let event = only_reply_event(state.api_request_to_legacy(&json!({
        "req": "list_models", "id": 80, "session_id": "s1"
    })));
    assert!(matches!(event, ApiEvent::Models { models, .. } if models.is_empty()));
}

#[test]
fn runtime_info_waits_for_initial_catalog_and_propagates_errors() {
    let mut state = state_with_session();
    let out = state.api_request_to_legacy(&json!({
        "req": "get_runtime_info", "id": 81, "session_id": "s1"
    }));
    let Outbound::Legacy(probe) = &out[0] else {
        panic!("must fetch catalog");
    };
    assert_eq!(probe["type"], "get_model_catalog");
    let frames = state.legacy_event_to_api(&json!({
        "type": "error", "id": probe["id"], "message": "catalog unavailable"
    }));
    assert_eq!(frames[0].reply_to, Some(81));
    assert!(matches!(frames[0].event, ApiEvent::Error { .. }));

    let out = state.api_request_to_legacy(&json!({
        "req": "get_runtime_info", "id": 82, "session_id": "s1"
    }));
    let Outbound::Legacy(probe) = &out[0] else {
        panic!("must retry catalog");
    };
    let frames = state.legacy_event_to_api(&json!({
        "type": "history", "id": probe["id"], "provider_model": "ready-model",
        "available_models": ["ready-model"], "messages": []
    }));
    assert_eq!(frames[0].reply_to, Some(82));
    assert!(
        matches!(&frames[0].event, ApiEvent::RuntimeInfo { model, .. }
        if model.as_deref() == Some("ready-model"))
    );
}

#[test]
fn route_availability_changes_are_broadcast_without_polling() {
    let mut state = state_with_session();
    for available in [true, false] {
        let frames = state.legacy_event_to_api(&json!({
            "type": "available_models_updated", "provider_model": "model",
            "available_models": ["model"],
            "available_model_routes": [{
                "model": "model", "provider": "provider", "api_method": "api",
                "available": available, "detail": "status"
            }]
        }));
        assert_eq!(frames[1].reply_to, None);
        assert!(
            matches!(&frames[1].event, ApiEvent::RuntimeInfo { routes, .. }
            if routes.len() == 1 && routes[0].available == available)
        );
    }
}

#[test]
fn model_picker_presentation_reaches_runtime_info_with_the_original_identity() {
    let mut state = state_with_session();
    for label in ["Mini Max M4", "MiniMax M4"] {
        let frames = state.legacy_event_to_api(&json!({
            "type": "available_models_updated", "provider_model": "minimax-m4",
            "available_models": ["minimax-m4"],
            "available_model_routes": [{
                "model": "minimax-m4", "provider": "Rayu", "api_method": "rayu",
                "available": true, "detail": "legacy detail",
                "presentation": {"label": label, "detail": "Credits x3 · 1M ctx"}
            }]
        }));
        let ApiEvent::RuntimeInfo { routes, .. } = &frames[1].event else {
            panic!("expected a runtime catalog update");
        };
        assert_eq!(routes[0].model, "minimax-m4");
        assert_eq!(routes[0].api_method, "rayu");
        assert_eq!(routes[0].detail, "legacy detail");
        let presentation = routes[0].presentation.as_ref().unwrap();
        assert_eq!(presentation.label, label);
        assert_eq!(presentation.detail, "Credits x3 · 1M ctx");
    }
}

#[test]
fn reattaching_does_not_reuse_the_previous_sessions_catalog() {
    let mut state = state_with_session();
    state.legacy_event_to_api(&json!({
        "type": "available_models_updated", "provider_model": "old-model",
        "reasoning_effort": "high", "available_models": ["old-model"]
    }));
    let out = state.api_request_to_legacy(&json!({
        "req": "attach_session", "id": 83, "session_id": "s2"
    }));
    let Outbound::Legacy(request) = &out[1] else {
        panic!("state request");
    };
    state.legacy_event_to_api(&json!({
        "type": "state", "id": request["id"], "session_id": "s2"
    }));
    assert!(state.available_models.is_empty());
    assert!(state.current_model.is_none());
    assert!(state.current_effort.is_none());
    let out = state.api_request_to_legacy(&json!({
        "req": "get_runtime_info", "id": 84, "session_id": "s2"
    }));
    assert!(matches!(&out[0], Outbound::Legacy(request) if request["type"] == "get_model_catalog"));
}

#[test]
fn explicit_null_effort_clears_cached_identity() {
    let mut state = state_with_session();
    state.note_models(&json!({"reasoning_effort": "high"}));
    state.note_models(&json!({"reasoning_effort": null}));
    assert!(state.current_effort.is_none());
}

#[test]
fn switching_provider_does_not_reuse_the_previous_providers_effort() {
    for event in [
        json!({"type": "model_changed", "id": 99, "provider_name": "second", "model": "new"}),
        json!({"type": "available_models_updated", "provider_name": "second", "provider_model": "new"}),
    ] {
        let mut state = state_with_session();
        state.note_models(&json!({"provider_name": "first", "reasoning_effort": "high"}));
        let frames = state.legacy_event_to_api(&event);
        assert!(matches!(
            &frames[0].event,
            ApiEvent::ModelInfo {
                reasoning_effort: None,
                ..
            }
        ));
        assert!(state.current_effort.is_none());
    }
}

#[test]
fn available_models_updated_preserves_effort_across_same_provider_aliases_and_initial_provider() {
    for (initial_provider, refreshed_provider) in [
        ("Anthropic", "anthropic"),
        ("claude", "Anthropic"),
        ("OpenAI", "openai"),
        ("codex", "OpenAI"),
        ("Rayu", "rayu"),
    ] {
        let mut state = state_with_session();
        state.note_models(&json!({
            "provider_name": initial_provider,
            "provider_model": "active-model",
            "reasoning_effort": "high"
        }));
        let frames = state.legacy_event_to_api(&json!({
            "type": "available_models_updated",
            "provider_name": refreshed_provider,
            "provider_model": "active-model",
            "available_models": ["active-model"]
        }));
        assert_eq!(
            state.current_effort.as_deref(),
            Some("high"),
            "provider `{initial_provider}` -> `{refreshed_provider}` must not wipe cached effort"
        );
        assert!(
            matches!(
                &frames[0].event,
                ApiEvent::ModelInfo { reasoning_effort, .. } if reasoning_effort.as_deref() == Some("high")
            ),
            "ModelInfo should preserve effort for `{initial_provider}` -> `{refreshed_provider}`"
        );
        assert!(
            matches!(
                &frames[1].event,
                ApiEvent::RuntimeInfo { reasoning_effort, .. } if reasoning_effort.as_deref() == Some("high")
            ),
            "RuntimeInfo should preserve effort for `{initial_provider}` -> `{refreshed_provider}`"
        );
    }

    // Discovering the provider for the first time after an effort event must not wipe effort.
    let mut state = state_with_session();
    state.legacy_event_to_api(&json!({
        "type": "reasoning_effort_changed",
        "id": 999,
        "effort": "high"
    }));
    let frames = state.legacy_event_to_api(&json!({
        "type": "available_models_updated",
        "provider_name": "anthropic",
        "provider_model": "claude-opus-4-7",
        "available_models": ["claude-opus-4-7"]
    }));
    assert_eq!(state.current_effort.as_deref(), Some("high"));
    assert!(matches!(
        &frames[1].event,
        ApiEvent::RuntimeInfo { reasoning_effort, .. } if reasoning_effort.as_deref() == Some("high")
    ));
}

#[test]
fn model_change_without_provider_preserves_known_provider() {
    let mut state = state_with_session();
    state.note_models(&json!({"provider_name": "known", "reasoning_effort": "high"}));
    let frames =
        state.legacy_event_to_api(&json!({"type": "model_changed", "id": 99, "model": "new"}));
    assert!(
        matches!(&frames[0].event, ApiEvent::ModelInfo { provider, reasoning_effort, .. }
        if provider.as_deref() == Some("known") && reasoning_effort.as_deref() == Some("high"))
    );
}

/// A successful change that leaves no effort must clear the cache, or later
/// identity events would keep advertising the old level.
#[test]
fn a_successful_change_to_no_effort_clears_the_cached_effort() {
    let mut state = state_with_session();
    state.note_models(&json!({"reasoning_effort": "high"}));
    let frames = state.legacy_event_to_api(&json!({
        "type": "reasoning_effort_changed", "id": 999,
    }));
    assert!(state.current_effort.is_none());
    assert!(matches!(
        &frames[0].event,
        ApiEvent::ModelInfo {
            reasoning_effort: None,
            ..
        }
    ));
}

/// A model switch can clear or change the effort (the new model may not
/// advertise the old level). The daemon now reports it on `model_changed`,
/// and the broadcast identity must follow it instead of the stale cache.
#[test]
fn model_change_reports_the_effort_the_new_model_runs_with() {
    let mut state = state_with_session();
    state.note_models(&json!({"provider_name": "known", "reasoning_effort": "max"}));
    let frames = state.legacy_event_to_api(&json!({
        "type": "model_changed", "id": 99, "model": "new", "reasoning_effort": "high",
    }));
    assert!(
        matches!(&frames[0].event, ApiEvent::ModelInfo { reasoning_effort, .. }
        if reasoning_effort.as_deref() == Some("high"))
    );

    let frames = state.legacy_event_to_api(&json!({
        "type": "model_changed", "id": 99, "model": "plain", "reasoning_effort": null,
    }));
    assert!(matches!(
        &frames[0].event,
        ApiEvent::ModelInfo {
            reasoning_effort: None,
            ..
        }
    ));
    assert!(state.current_effort.is_none());
}

#[test]
fn observer_and_server_initiated_turns_finish_without_a_local_message_id() {
    for id in [0, 999_999] {
        let mut state = state_with_session();
        state.legacy_event_to_api(&json!({"type":"text_delta", "text":"finished"}));
        let frames = state.legacy_event_to_api(&json!({"type":"done", "id":id}));
        assert!(
            matches!(&frames.last().unwrap().event, ApiEvent::TurnDone { session_id, .. } if session_id == "s1")
        );
        assert!(
            state
                .legacy_event_to_api(&json!({"type":"done", "id":id}))
                .is_empty()
        );
    }
}

#[test]
fn observer_turn_ignores_control_done_even_after_the_control_reply() {
    let mut state = state_with_session();
    let actions = state.api_request_to_legacy(
        &json!({"req":"notify_auth_changed", "provider":"openai", "id":22, "session_id":"s1"}),
    );
    let Outbound::Legacy(control) = &actions[0] else {
        panic!()
    };
    state.legacy_event_to_api(&json!({"type":"ack", "id":control["id"]}));
    state.legacy_event_to_api(&json!({"type":"text_delta", "text":"still working"}));
    assert!(
        state
            .legacy_event_to_api(&json!({"type":"done", "id":control["id"]}))
            .is_empty()
    );
    assert!(state.observed_turn_active);
    assert!(matches!(
        state
            .legacy_event_to_api(&json!({"type":"done", "id":0}))
            .last()
            .unwrap()
            .event,
        ApiEvent::TurnDone { .. }
    ));
}

#[test]
fn reconnect_activity_is_forwarded_and_busy_attach_can_finish_without_more_text() {
    for active in [false, true] {
        let mut state = BridgeState::default();
        let actions = state
            .api_request_to_legacy(&json!({"req":"attach_session", "id":22, "session_id":"s1"}));
        let Outbound::Legacy(probe) = &actions[1] else {
            panic!()
        };
        let frames = state.legacy_event_to_api(
            &json!({"type":"state", "id":probe["id"], "session_id":"s1", "is_processing":active}),
        );
        assert!(
            matches!(&frames[1].event, ApiEvent::SessionStatus { status, .. } if status == if active { "running" } else { "idle" })
        );
        let Outbound::Legacy(subscribe) = &actions[0] else {
            panic!()
        };
        assert!(
            state
                .legacy_event_to_api(&json!({"type":"done", "id":subscribe["id"]}))
                .is_empty()
        );
        let done = state.legacy_event_to_api(&json!({"type":"done", "id":0}));
        assert_eq!(!done.is_empty(), active);
    }
}

#[test]
fn history_activity_is_forwarded_but_catalog_history_is_not_a_turn_boundary() {
    let mut state = state_with_session();
    for active in [true, false] {
        let actions =
            state.api_request_to_legacy(&json!({"req":"get_history", "id":22, "session_id":"s1"}));
        let Outbound::Legacy(probe) = &actions[0] else {
            panic!()
        };
        let frames = state.legacy_event_to_api(&json!({"type":"history", "id":probe["id"], "session_id":"s1", "messages":[], "activity":{"is_processing":active}}));
        assert!(
            matches!(&frames[1].event, ApiEvent::SessionStatus { status, .. } if status == if active { "running" } else { "idle" })
        );
    }
    assert!(
        state
            .legacy_event_to_api(
                &json!({"type":"history", "id":999999, "activity":{"is_processing":false}})
            )
            .is_empty()
    );
}

#[test]
fn delayed_history_activity_cannot_resurrect_or_stop_a_newer_turn() {
    for active in [true, false] {
        let mut state = state_with_session();
        state.legacy_event_to_api(&json!({"type":"text_delta", "text":"first"}));
        let actions =
            state.api_request_to_legacy(&json!({"req":"get_history", "id":22, "session_id":"s1"}));
        let Outbound::Legacy(probe) = &actions[0] else {
            panic!()
        };
        state.legacy_event_to_api(&json!({"type":"done", "id":0}));
        if !active {
            state.legacy_event_to_api(&json!({"type":"text_delta", "text":"next"}));
        }
        let frames = state.legacy_event_to_api(&json!({"type":"history", "id":probe["id"], "messages":[], "activity":{"is_processing":active}}));
        assert_eq!(
            frames.len(),
            3,
            "history, panel and applets only, no stale activity"
        );
        assert_eq!(state.observed_turn_active, !active);
    }
}

#[test]
fn list_and_attach_expose_swarm_ownership_without_nesting_forks() {
    let home = ScopedRayuHome::new("swarm-sidebar");
    // Keep the runtime override isolated as well, including under test runners
    // that already set RAYU_RUNTIME_DIR.
    let previous_runtime = std::env::var_os("RAYU_RUNTIME_DIR");
    struct RuntimeGuard(Option<OsString>);
    impl Drop for RuntimeGuard {
        fn drop(&mut self) {
            match self.0.take() {
                Some(value) => unsafe { std::env::set_var("RAYU_RUNTIME_DIR", value) },
                None => unsafe { std::env::remove_var("RAYU_RUNTIME_DIR") },
            }
        }
    }
    let _runtime = RuntimeGuard(previous_runtime);
    let runtime = home.path.join("runtime");
    unsafe { std::env::set_var("RAYU_RUNTIME_DIR", &runtime) };
    let swarm_dir = runtime.join("durable-state/swarm");
    std::fs::create_dir_all(&swarm_dir).unwrap();
    let snapshot_path = swarm_dir.join("swarm.json");
    let snapshot = |status: &str| {
        json!({"updated_at_unix_ms": 1, "members": [
            {"session_id": "child", "report_back_to_session_id": "root", "task_label": "API reviewer", "status": status}
        ]})
    };
    std::fs::write(&snapshot_path, snapshot("running").to_string()).unwrap();
    for id in ["root", "child", "fork"] {
        write_session_record_with_titles(
            &home.path,
            id,
            &home.path,
            Some("Generated"),
            Some("Custom"),
        );
    }
    let fork_path = home.path.join("sessions/fork.json");
    let mut fork: Value = serde_json::from_slice(&std::fs::read(&fork_path).unwrap()).unwrap();
    fork["parent_id"] = json!("root");
    std::fs::write(fork_path, fork.to_string()).unwrap();
    let mut state = BridgeState::default();
    let list = |state: &mut BridgeState| {
        let ApiEvent::Sessions { sessions } = only_reply_event(
            state.api_request_to_legacy(&json!({"req": "list_sessions", "id": 1})),
        ) else {
            panic!("expected sessions")
        };
        sessions
    };
    let sessions = list(&mut state);
    let child = sessions.iter().find(|s| s.session_id == "child").unwrap();
    assert_eq!(child.parent_session_id.as_deref(), Some("root"));
    assert_eq!(child.agent_label.as_deref(), Some("API reviewer"));
    assert_eq!(child.swarm_status.as_deref(), Some("running"));
    assert_eq!(child.title.as_deref(), Some("Custom"));
    assert!(
        sessions
            .iter()
            .filter(|s| s.session_id != "child")
            .all(|s| s.parent_session_id.is_none() && s.swarm_status.is_none())
    );
    std::fs::write(&snapshot_path, snapshot("completed").to_string()).unwrap();
    let sessions = list(&mut state);
    assert_eq!(
        sessions
            .iter()
            .find(|s| s.session_id == "child")
            .unwrap()
            .swarm_status
            .as_deref(),
        Some("completed")
    );

    let out = state
        .api_request_to_legacy(&json!({"req": "attach_session", "id": 2, "session_id": "child"}));
    let Outbound::Legacy(probe) = &out[1] else {
        panic!("expected state probe")
    };
    let frames = state.legacy_event_to_api(
        &json!({"type": "state", "id": probe["id"], "session_id": "child", "is_processing": false}),
    );
    let ApiEvent::Attached { session } = &frames[0].event else {
        panic!("expected attach")
    };
    assert_eq!(session.parent_session_id.as_deref(), Some("root"));
    assert_eq!(session.agent_label.as_deref(), Some("API reviewer"));
    assert_eq!(session.swarm_status.as_deref(), Some("completed"));

    std::fs::remove_file(snapshot_path).unwrap();
    assert!(
        list(&mut state)
            .iter()
            .all(|s| s.parent_session_id.is_none() && s.swarm_status.is_none())
    );
}

#[test]
fn history_image_boundaries_survive_loss_of_tool_data() {
    let mut state = state_with_session();
    let out = state.api_request_to_legacy(&json!({"req": "get_history", "id": 4}));
    let Outbound::Legacy(get) = &out[0] else {
        panic!("expected legacy request")
    };
    let frames = state.legacy_event_to_api(&json!({
        "type": "history", "id": get["id"], "session_id": "s1",
        "messages": [
            {"role": "assistant", "content": "before"},
            {"role": "tool", "content": "read image", "tool_data": {"id": "read-1", "name": "read"}},
            {"role": "assistant", "content": "after"}
        ],
        "images": [{"media_type": "image/png", "data": "bytes", "label": null,
            "source": {"kind": "tool_result", "tool_name": "read"},
            "anchor": {"kind": "tool_call", "id": "read-1"}, "history_message_index": 2}]
    }));
    let ApiEvent::History {
        messages, images, ..
    } = &frames[0].event
    else {
        panic!("expected history")
    };
    assert_eq!(messages.len(), 3);
    assert_eq!(messages[1].role, "tool");
    let tool = messages[1]
        .tool
        .as_ref()
        .expect("tool rows carry their call");
    assert_eq!((tool.id.as_str(), tool.name.as_str()), ("read-1", "read"));
    assert!(messages[0].tool.is_none());
    assert_eq!(images.len(), 1);
    assert_eq!(images[0].history_message_index, Some(2));
    assert_eq!(
        messages[images[0].history_message_index.unwrap()].content,
        "after"
    );
}

#[test]
fn history_response_stats_roundtrip_and_active_turn_suppression() {
    for active in [false, true] {
        let mut state = state_with_session();
        let out = state.api_request_to_legacy(&json!({"req":"get_history", "id":44}));
        let Outbound::Legacy(request) = &out[0] else {
            panic!("expected history request")
        };
        let stats = json!({"input_tokens":30,"output_tokens":4,"cache_read_tokens":6,"cache_creation_tokens":8});
        let frames = state.legacy_event_to_api(&json!({
            "type":"history", "id":request["id"], "session_id":"s1",
            "messages":[
                {"role":"user","content":"earlier"},
                {"role":"assistant","content":"earlier answer","response_stats":stats},
                {"role":"user","content":"current"},
                {"role":"assistant","content":"current answer","response_stats":stats}
            ], "activity":{"is_processing":active}
        }));
        let ApiEvent::History { messages, .. } = &frames[0].event else {
            panic!("expected history")
        };
        assert!(messages[0].response_stats.is_none());
        let previous = messages[1].response_stats.as_ref().unwrap();
        assert_eq!(previous.input_tokens, Some(30));
        assert_eq!(previous.output_tokens, Some(4));
        assert_eq!(previous.cache_read_tokens, Some(6));
        assert_eq!(previous.cache_creation_tokens, Some(8));
        assert_eq!(previous.duration_secs, None);
        assert_eq!(messages[3].response_stats.is_some(), !active);
    }
}

#[test]
fn history_response_stats_old_and_malformed_fields_are_optional() {
    let mut state = state_with_session();
    let out = state.api_request_to_legacy(&json!({"req":"get_history", "id":45}));
    let Outbound::Legacy(request) = &out[0] else {
        panic!("expected history request")
    };
    let frames =
        state.legacy_event_to_api(&json!({"type":"history", "id":request["id"], "messages":[
            {"role":"assistant","content":"old"},
            {"role":"assistant","content":"bad","response_stats":{"input_tokens":"oops"}}
        ]}));
    let ApiEvent::History { messages, .. } = &frames[0].event else {
        panic!("expected history")
    };
    assert!(
        messages
            .iter()
            .all(|message| message.response_stats.is_none())
    );
}

#[test]
fn history_response_stats_cross_real_render_protocol_and_sdk_boundary() {
    let mut session = rayucode_base::session::Session::create(None, None);
    session.messages = serde_json::from_value(json!([
        {"id":"u","role":"user","content":[{"type":"text","text":"question"}]},
        {"id":"a","role":"assistant","content":[{"type":"text","text":"answer"}],
            "token_usage":{"input_tokens":123,"output_tokens":45,"cache_read_input_tokens":7,"cache_creation_input_tokens":8}}
    ])).unwrap();
    let legacy: Vec<_> = rayucode_base::session::render_messages(&session)
        .into_iter()
        .map(|row| rayucode_base::protocol::HistoryMessage {
            role: row.role,
            content: row.content,
            tool_calls: None,
            tool_data: row.tool_data,
            is_engine_internal: false,
            tool_duration_ms: row.tool_duration_ms,
            response_stats: row.response_stats,
        })
        .collect();
    let mut state = state_with_session();
    let out = state.api_request_to_legacy(&json!({"req":"get_history", "id":46}));
    let Outbound::Legacy(request) = &out[0] else {
        panic!("expected history request")
    };
    let frames = state.legacy_event_to_api(&json!({"type":"history", "id":request["id"],
        "messages":legacy,"activity":{"is_processing":false}}));
    let ApiEvent::History { messages, .. } = &frames[0].event else {
        panic!("expected history")
    };
    let stats = messages[1].response_stats.as_ref().unwrap();
    assert_eq!(stats.input_tokens, Some(123));
    assert_eq!(stats.output_tokens, Some(45));
    assert_eq!(stats.cache_read_tokens, Some(7));
    assert_eq!(stats.cache_creation_tokens, Some(8));
    assert_eq!(stats.duration_secs, None);
}

#[test]
fn rayu_credits_cross_live_event_and_history_sdk_boundary() {
    let mut state = state_with_session();
    let live = state.legacy_event_to_api(&json!({
        "type": "rayu_credits",
        "credits": 1.25,
        "turn_credits": 3.75,
        "billable_tokens": 1250,
        "tokens_per_credit": 1000
    }));
    assert_eq!(live.len(), 1);
    assert!(matches!(
        &live[0].event,
        ApiEvent::RayuCredits {
            credits,
            turn_credits,
            billable_tokens: Some(1250),
            tokens_per_credit: Some(1000),
            ..
        } if (*credits - 1.25).abs() < 1e-9 && (*turn_credits - 3.75).abs() < 1e-9
    ));

    let mut session = rayucode_base::session::Session::create(None, None);
    session.messages = serde_json::from_value(json!([
        {"id":"u","role":"user","content":[{"type":"text","text":"question"}]},
        {"id":"a1","role":"assistant","content":[{"type":"tool_use","id":"t1","name":"read","input":{}}],
            "token_usage":{"input_tokens":100,"output_tokens":20,"rayu_credits":1.25}},
        {"id":"tr","role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content":"ok"}]},
        {"id":"a2","role":"assistant","content":[{"type":"text","text":"answer"}],
            "token_usage":{"input_tokens":150,"output_tokens":30,"rayu_credits":2.50}}
    ]))
    .unwrap();
    let legacy: Vec<_> = rayucode_base::session::render_messages(&session)
        .into_iter()
        .map(|row| rayucode_base::protocol::HistoryMessage {
            role: row.role,
            content: row.content,
            tool_calls: None,
            tool_data: row.tool_data,
            is_engine_internal: false,
            tool_duration_ms: row.tool_duration_ms,
            response_stats: row.response_stats,
        })
        .collect();
    let out = state.api_request_to_legacy(&json!({"req":"get_history", "id":47}));
    let Outbound::Legacy(request) = &out[0] else {
        panic!("expected history request")
    };
    let frames = state.legacy_event_to_api(&json!({
        "type": "history",
        "id": request["id"],
        "messages": legacy,
        "activity": {"is_processing": false}
    }));
    let ApiEvent::History { messages, .. } = &frames[0].event else {
        panic!("expected history")
    };
    let final_msg = messages
        .iter()
        .rev()
        .find(|m| m.role == "assistant")
        .expect("final assistant row");
    let stats = final_msg.response_stats.as_ref().expect("response stats");
    assert_eq!(stats.rayu_credits, Some(3.75));
    assert_eq!(
        rayucode_harness_api::rayu_credits_label(stats.rayu_credits.unwrap(), false),
        "Credits: 3.75"
    );
}

fn recovery_attach(state: &mut BridgeState, target: Option<&str>) -> (Value, Value) {
    let request = match target {
        Some(target) => json!({"req":"attach_session", "id":71, "session_id":target}),
        None => json!({"req":"create_session", "id":71}),
    };
    let out = state.api_request_to_legacy(&request);
    let Outbound::Legacy(subscribe) = &out[0] else {
        panic!("subscribe")
    };
    let Outbound::Legacy(snapshot) = &out[1] else {
        panic!("state")
    };
    (
        json!({"type":"history", "id":subscribe["id"], "session_id":"recover",
            "messages":[{"role":"user", "content":"finish task"}],
            "activity":{"is_processing":false}, "was_interrupted":true,
            "reload_recovery":{"continuation_message":"Continue the exact task", "reconnect_notice":"Recovered build"}}),
        json!({"type":"state", "id":snapshot["id"], "session_id":"recover", "is_processing":false}),
    )
}

#[test]
fn attachment_recovery_preserves_directive_in_both_history_state_orders() {
    for history_first in [true, false] {
        for target in [None, Some("recover")] {
            let mut state = BridgeState::default();
            let (history, snapshot) = recovery_attach(&mut state, target);
            if !history_first {
                let frames = state.legacy_event_to_api(&snapshot);
                assert!(matches!(frames[0].event, ApiEvent::Attached { .. }));
            }
            let frames = state.legacy_event_to_api(&history);
            assert_eq!(frames.len(), 3);
            assert!(matches!(frames[2].event, ApiEvent::AppletState { .. }));
            assert_eq!(frames[0].reply_to, None);
            assert!(frames[0].seq.is_some());
            assert_eq!(
                frames[0].event,
                ApiEvent::SessionRecovery {
                    session_id: "recover".into(),
                    continuation_message: "Continue the exact task".into(),
                    reconnect_notice: Some("Recovered build".into()),
                }
            );
            if history_first {
                assert!(
                    state.session_id.is_none(),
                    "history must not establish attachment identity"
                );
                let frames = state.legacy_event_to_api(&snapshot);
                assert!(matches!(frames[0].event, ApiEvent::Attached { .. }));
            }
            assert!(
                state.legacy_event_to_api(&history).is_empty(),
                "duplicate attach history"
            );
            let out = state.api_request_to_legacy(&json!({"req":"get_history", "id":72}));
            let Outbound::Legacy(refresh) = &out[0] else {
                panic!("get_history")
            };
            let mut refreshed = history.clone();
            refreshed["id"] = refresh["id"].clone();
            let frames = state.legacy_event_to_api(&refreshed);
            assert!(matches!(frames[0].event, ApiEvent::History { .. }));
            assert!(
                !frames
                    .iter()
                    .any(|f| matches!(f.event, ApiEvent::SessionRecovery { .. }))
            );
            // Each new attachment gets its own single opportunity.
            let (history, _) = recovery_attach(&mut state, target);
            assert_eq!(state.legacy_event_to_api(&history).len(), 3);
        }
    }
}

#[test]
fn attachment_recovery_ignores_wrong_session_and_request_without_consuming_intent() {
    let mut state = BridgeState {
        session_id: Some("previous".into()),
        ..Default::default()
    };
    let (history, _) = recovery_attach(&mut state, Some("recover"));
    let mut unrelated = history.clone();
    unrelated["session_id"] = json!("other");
    assert!(state.legacy_event_to_api(&unrelated).is_empty());
    unrelated = history.clone();
    unrelated["id"] = json!(u64::MAX);
    assert!(state.legacy_event_to_api(&unrelated).is_empty());
    let frames = state.legacy_event_to_api(&history);
    assert!(
        matches!(&frames[0].event, ApiEvent::SessionRecovery {session_id, ..} if session_id == "recover")
    );
}

#[test]
fn attachment_recovery_suppresses_empty_active_completed_and_blank_directives_once() {
    for case in ["empty", "active", "completed", "blank"] {
        let mut state = BridgeState::default();
        let (mut history, _) = recovery_attach(&mut state, Some("recover"));
        let recoverable = history.clone();
        match case {
            "empty" => history["messages"] = json!([]),
            "active" => history["activity"]["is_processing"] = json!(true),
            "completed" => {
                history["was_interrupted"] = json!(false);
                history["reload_recovery"] = Value::Null;
            }
            "blank" => history["reload_recovery"]["continuation_message"] = json!("  "),
            _ => unreachable!(),
        }
        assert!(
            matches!(
                state.legacy_event_to_api(&history).as_slice(),
                [
                    ServerFrame {
                        event: ApiEvent::SidePanelState { .. },
                        ..
                    },
                    ServerFrame {
                        event: ApiEvent::AppletState { .. },
                        ..
                    }
                ]
            ),
            "{case}"
        );
        assert!(
            state.legacy_event_to_api(&recoverable).is_empty(),
            "{case} duplicate"
        );
    }
}

#[test]
fn attachment_recovery_supports_interrupted_legacy_history_and_server_directive_priority() {
    for interrupted in [true, false] {
        let mut state = BridgeState::default();
        let (mut history, _) = recovery_attach(&mut state, Some("recover"));
        history["was_interrupted"] = json!(interrupted);
        if interrupted {
            history["reload_recovery"] = Value::Null;
        }
        let frames = state.legacy_event_to_api(&history);
        let ApiEvent::SessionRecovery {
            continuation_message,
            reconnect_notice,
            ..
        } = &frames[0].event
        else {
            panic!("recovery")
        };
        if interrupted {
            assert_eq!(
                continuation_message,
                "Your session was interrupted by a server reload while a tool was running. The tool was aborted and results may be incomplete. Continue exactly where you left off and do not ask the user what to do next."
            );
            assert_eq!(reconnect_notice, &None);
        } else {
            assert_eq!(continuation_message, "Continue the exact task");
            assert_eq!(reconnect_notice.as_deref(), Some("Recovered build"));
        }
    }
}

#[test]
fn attachment_recovery_is_cleared_on_attach_failure() {
    let mut state = BridgeState::default();
    let (history, _) = recovery_attach(&mut state, Some("recover"));
    let frames = state
        .legacy_event_to_api(&json!({"type":"error", "id":history["id"], "message":"missing"}));
    assert!(matches!(frames[0].event, ApiEvent::Error { .. }));
    assert!(state.legacy_event_to_api(&history).is_empty());
}

#[test]
fn hidden_system_reminder_is_forwarded_without_visible_content_or_no_reply() {
    let mut state = state_with_session();
    let out = state.api_request_to_legacy(&json!({"req":"send_message", "id":91,
        "session_id":"s1", "content":"", "system_reminder":"continue task"}));
    assert_eq!(out.len(), 1);
    let Outbound::Legacy(message) = &out[0] else {
        panic!("message")
    };
    assert_eq!(message["type"], "message");
    assert_eq!(message["content"], "");
    assert_eq!(message["system_reminder"], "continue task");
    assert!(message.get("no_reply").is_none());
    let frames = state.legacy_event_to_api(&json!({"type":"done", "id":message["id"]}));
    assert!(
        matches!(&frames[0].event, ApiEvent::TurnDone { session_id, .. } if session_id == "s1")
    );
    let out = state.api_request_to_legacy(&json!({"req":"send_message", "id":92,
        "session_id":"s1", "content":"normal user message"}));
    let Outbound::Legacy(message) = &out[0] else {
        panic!("message")
    };
    assert!(message.get("system_reminder").is_none());
}

#[test]
fn session_list_exposes_durable_edit_stats_without_phantom_sidecar_sessions() {
    let home = ScopedRayuHome::new("edit-stats-list");
    write_session_record(&home.path, "session_edits", Path::new("/workspace"));
    let stats = rayucode_harness_api::SessionEditStats {
        added: 42,
        removed: 9,
        approximate: false,
    };
    rayucode_harness_api::record_session_edit(&home.path.join("sessions"), "session_edits", stats)
        .unwrap();
    let mut state = BridgeState::default();
    let out = state.api_request_to_legacy(&json!({"req":"list_sessions","id":77}));
    let Outbound::Reply(frame) = &out[0] else {
        panic!("expected direct reply")
    };
    let ApiEvent::Sessions { sessions } = &frame.event else {
        panic!("expected sessions")
    };
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].session_id, "session_edits");
    assert_eq!(sessions[0].edit_stats, Some(stats));
    // Repeated refresh reads the updated sidecar, without a daemon restart.
    rayucode_harness_api::record_session_edit(&home.path.join("sessions"), "session_edits", stats)
        .unwrap();
    let out = state.api_request_to_legacy(&json!({"req":"list_sessions","id":78}));
    let Outbound::Reply(frame) = &out[0] else {
        panic!("expected direct reply")
    };
    let ApiEvent::Sessions { sessions } = &frame.event else {
        panic!("expected sessions")
    };
    assert_eq!(sessions[0].edit_stats.unwrap().added, 84);
}

fn markdown_panel() -> Value {
    json!({"focused_page_id":"notes","pages":[{"id":"notes","title":"Notes",
        "file_path":"/notes.md","format":"markdown","source":"managed",
        "content":"# Notes\n```mermaid\ngraph LR; A-->B\n```","updated_at_ms":42}]})
}

#[test]
fn pdf_panels_opt_in_and_survive_native_api_attach_reconnect_and_live_updates() {
    let snapshot = json!({"focus_revision":123,"focused_page_id":"report","pages":[{
        "id":"report","title":"Report","file_path":"/report.pdf","format":"pdf",
        "source":"linked_file","content":"PDF document fallback","updated_at_ms":42,
        "pdf_data":"JVBERi0xLjQKJSVFT0Y="
    }]});
    for action in ["create_session", "attach_session"] {
        let mut state = BridgeState::default();
        let actions = state.api_request_to_legacy(&json!({
            "req":action,"id":71,"session_id":"recover","working_dir":"/workspace"
        }));
        assert!(actions.iter().any(|action| matches!(action,
            Outbound::Legacy(request) if request["type"] == "subscribe"
                && request["supports_pdf_panels"] == true
        )));
    }
    let mut state = BridgeState::default();
    for _ in 0..2 {
        let (mut history, reply) = recovery_attach(&mut state, Some("recover"));
        history["side_panel"] = snapshot.clone();
        state.legacy_event_to_api(&reply);
        assert_panel(
            &state.legacy_event_to_api(&history),
            "recover",
            snapshot.clone(),
        );
        assert_panel(
            &state.legacy_event_to_api(&json!({
                "type":"side_panel_state","snapshot":snapshot
            })),
            "recover",
            snapshot.clone(),
        );
    }
}

fn assert_panel(frames: &[ServerFrame], session: &str, snapshot: Value) {
    let panels: Vec<_> = frames
        .iter()
        .filter(|f| matches!(f.event, ApiEvent::SidePanelState { .. }))
        .collect();
    assert_eq!(panels.len(), 1);
    assert_eq!(panels[0].reply_to, None);
    assert!(panels[0].seq.is_some());
    assert_eq!(
        panels[0].event,
        ApiEvent::SidePanelState {
            session_id: session.into(),
            snapshot: serde_json::from_value(snapshot).unwrap(),
        }
    );
}

#[test]
fn side_panel_live_updates_preserve_content_focus_and_session_routing() {
    let mut state = state_with_session();
    for snapshot in [markdown_panel(), json!({})] {
        assert_panel(
            &state.legacy_event_to_api(&json!({"type":"side_panel_state", "snapshot":snapshot})),
            "s1",
            snapshot,
        );
    }
    assert_panel(
        &state.legacy_event_to_api(
            &json!({"type":"side_panel_state", "session_id":"other", "snapshot":markdown_panel()}),
        ),
        "other",
        markdown_panel(),
    );
    assert_eq!(state.session_id.as_deref(), Some("s1"));
    for snapshot in [Value::Null, json!({"pages":"broken"})] {
        assert!(
            state
                .legacy_event_to_api(&json!({"type":"side_panel_state","snapshot":snapshot}))
                .is_empty()
        );
    }
    assert!(
        BridgeState::default()
            .legacy_event_to_api(&json!({"type":"side_panel_state", "snapshot":markdown_panel()}))
            .is_empty()
    );
}

#[test]
fn side_panel_attach_and_reconnect_hydrate_in_either_order_and_clear_empty() {
    for history_first in [false, true] {
        for target in [None, Some("recover")] {
            let mut state = BridgeState::default();
            for snapshot in [Some(markdown_panel()), None] {
                let (mut history, state_reply) = recovery_attach(&mut state, target);
                if let Some(snapshot) = &snapshot {
                    history["side_panel"] = snapshot.clone();
                }
                if !history_first {
                    state.legacy_event_to_api(&state_reply);
                }
                assert_panel(
                    &state.legacy_event_to_api(&history),
                    "recover",
                    snapshot.unwrap_or(json!({})),
                );
                if history_first {
                    state.legacy_event_to_api(&state_reply);
                }
                assert!(state.legacy_event_to_api(&history).is_empty());
            }
        }
    }
}

#[test]
fn side_panel_state_hydration_requires_correlated_attachment() {
    let mut state = BridgeState::default();
    let (_, mut reply) = recovery_attach(&mut state, Some("recover"));
    reply["side_panel"] = markdown_panel();
    let mut wrong = reply.clone();
    wrong["session_id"] = json!("other");
    assert!(state.legacy_event_to_api(&wrong).is_empty());
    wrong = reply.clone();
    wrong["id"] = json!(u64::MAX);
    assert!(state.legacy_event_to_api(&wrong).is_empty());
    assert_panel(
        &state.legacy_event_to_api(&reply),
        "recover",
        markdown_panel(),
    );
}

#[test]
fn side_panel_history_refresh_hydrates_but_catalog_does_not_clear_panel() {
    let mut state = state_with_session();
    let actions =
        state.api_request_to_legacy(&json!({"req":"get_history", "id":12, "session_id":"s1"}));
    let Outbound::Legacy(request) = &actions[0] else {
        panic!("history request")
    };
    assert_panel(&state.legacy_event_to_api(&json!({"type":"history", "id":request["id"], "session_id":"s1", "messages":[], "side_panel":markdown_panel()})), "s1", markdown_panel());
    let (_, _) = recovery_attach(&mut state, Some("recover"));
    let id = state.pending_model_probe.unwrap();
    let frames =
        state.legacy_event_to_api(&json!({"type":"history", "id":id, "session_id":"recover"}));
    assert!(
        !frames
            .iter()
            .any(|f| matches!(f.event, ApiEvent::SidePanelState { .. }))
    );
}

#[path = "translate_tests/text_framing_tests.rs"]
mod text_framing_tests;

#[path = "translate_tests/tool_controls.rs"]
mod tool_controls;

#[test]
fn session_list_recovers_save_label_missing_from_older_index_rows() {
    let home = ScopedRayuHome::new("save-label-fallback");
    let sessions_dir = home.path.join("sessions");
    std::fs::create_dir_all(&sessions_dir).unwrap();
    std::fs::write(
        sessions_dir.join("session_labelled.json"),
        json!({
            "title": "Fundraising catch-up",
            "messages": [{"role": "user", "content": "hello"}],
            "saved": true,
            "save_label": "investor catch up work",
        })
        .to_string(),
    )
    .unwrap();
    assert!(BridgeState::recent_session_index_entries().is_empty());
    let connection = Connection::open(home.path.join("session-metadata-v1.sqlite3")).unwrap();
    connection
        .execute(
            "INSERT INTO recent_sessions (session_id, generated_title, saved, updated_at_ms)
             VALUES ('session_labelled', 'Fundraising catch-up', 1, 5)",
            [],
        )
        .unwrap();

    let event = only_reply_event(
        BridgeState::default().api_request_to_legacy(&json!({"req": "list_sessions", "id": 1})),
    );
    let ApiEvent::Sessions { sessions } = event else {
        panic!("expected sessions reply, got {event:?}");
    };
    let labelled = sessions
        .iter()
        .find(|session| session.session_id == "session_labelled")
        .expect("labelled session listed");
    assert!(labelled.saved);
    assert_eq!(
        labelled.save_label.as_deref(),
        Some("investor catch up work")
    );
}

#[test]
fn limited_session_list_always_includes_saved_sessions() {
    let home = ScopedRayuHome::new("saved-beyond-limit");
    assert!(BridgeState::recent_session_index_entries().is_empty());
    let connection = Connection::open(home.path.join("session-metadata-v1.sqlite3")).unwrap();
    for index in 0..5 {
        connection
            .execute(
                "INSERT INTO recent_sessions (session_id, saved, save_label, updated_at_ms)
                 VALUES (?1, ?2, ?3, ?4)",
                params![
                    format!("indexed_{index}"),
                    index == 0,
                    (index == 0).then_some("old bookmark"),
                    index,
                ],
            )
            .unwrap();
    }

    let event = only_reply_event(
        BridgeState::default()
            .api_request_to_legacy(&json!({"req": "list_sessions", "id": 1, "limit": 2})),
    );
    let ApiEvent::Sessions { sessions } = event else {
        panic!("expected sessions reply, got {event:?}");
    };
    let saved = sessions
        .iter()
        .find(|session| session.session_id == "indexed_0")
        .expect("saved session beyond the limit is listed");
    assert_eq!(saved.save_label.as_deref(), Some("old bookmark"));
}

/// Applet actions and closes forward to the daemon with their payload, and
/// live applet state reaches clients as a full snapshot.
#[test]
fn applet_requests_and_state_translate() {
    let mut state = state_with_session();
    let out = state.api_request_to_legacy(&json!({
        "id": 3, "req": "applet_action", "session_id": "s", "instance": "chart-1",
        "action": {"action": "select", "args": {"i": 2}}, "state": {"q": "x"}, "source_key": "row",
    }));
    match &out[0] {
        Outbound::Legacy(v) => {
            assert_eq!(v["type"], "applet_action");
            assert_eq!(v["instance"], "chart-1");
            assert_eq!(v["action"]["action"], "select");
            assert_eq!(v["state"]["q"], "x");
            assert_eq!(v["source_key"], "row");
        }
        other => panic!("unexpected: {other:?}"),
    }
    let out = state.api_request_to_legacy(&json!({
        "id": 4, "req": "close_applet", "session_id": "s", "instance": "chart-1",
    }));
    assert!(matches!(&out[0], Outbound::Legacy(v) if v["type"] == "close_applet"));
    let frames = state.legacy_event_to_api(&json!({
        "type": "applet_state", "session_id": "s", "snapshot": {"instances": []},
    }));
    assert!(matches!(
        &frames[..],
        [ServerFrame { event: ApiEvent::AppletState { snapshot, .. }, .. }] if snapshot.instances.is_empty()
    ));
}

#[test]
fn untitled_indexed_sessions_are_named_after_their_first_prompt_once() {
    let home = ScopedRayuHome::new("first-prompt-title");
    std::fs::create_dir_all(home.path.join("sessions")).unwrap();
    std::fs::write(
        home.path.join("sessions/session_fox_1_aa.json"),
        json!({
            "id": "session_fox_1_aa",
            "title": null,
            "messages": [
                {"id": "m0", "role": "user", "content": [{"type": "text", "text": "<system-reminder>\n# Session Context\n</system-reminder>"}]},
                {"id": "m1", "role": "user", "display_role": "background_task", "content": [{"type": "text", "text": "background done"}]},
                {"id": "m2", "role": "user", "content": [{"type": "text", "text": "<transcription>\nRename the   sidebar rows\n</transcription>"}]},
                {"id": "m3", "role": "user", "content": [{"type": "text", "text": "later prompt"}]}
            ]
        })
        .to_string(),
    )
    .unwrap();
    std::fs::write(
        home.path.join("sessions/session_owl_2_bb.json"),
        json!({"id": "session_owl_2_bb", "title": null, "messages": []}).to_string(),
    )
    .unwrap();
    std::fs::write(
        home.path.join("sessions/session_owl_2_bb.journal.jsonl"),
        format!(
            "{}\n",
            json!({"meta": {}, "append_messages": [{"id": "j1", "role": "user", "content": [{"type": "text", "text": "Journal prompt"}]}]})
        ),
    )
    .unwrap();
    assert!(BridgeState::recent_session_index_entries().is_empty());
    let connection = Connection::open(home.path.join("session-metadata-v1.sqlite3")).unwrap();
    for (id, at) in [("session_fox_1_aa", 2), ("session_owl_2_bb", 1)] {
        connection
            .execute(
                "INSERT INTO recent_sessions (session_id, updated_at_ms) VALUES (?1, ?2)",
                params![id, at],
            )
            .unwrap();
    }

    let list = || {
        let event = only_reply_event(
            BridgeState::default()
                .api_request_to_legacy(&json!({"req": "list_sessions", "id": 1, "limit": 10})),
        );
        let ApiEvent::Sessions { sessions } = event else {
            panic!("expected sessions reply, got {event:?}");
        };
        sessions
            .into_iter()
            .map(|session| (session.session_id, session.title))
            .collect::<BTreeMap<_, _>>()
    };
    let titles = list();
    assert_eq!(
        titles["session_fox_1_aa"].as_deref(),
        Some("Rename the sidebar rows")
    );
    assert_eq!(
        titles["session_owl_2_bb"].as_deref(),
        Some("Journal prompt")
    );
    let cached: String = connection
        .query_row(
            "SELECT generated_title FROM recent_sessions WHERE session_id = 'session_fox_1_aa'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(cached, "Rename the sidebar rows");
    // A cached title is served without rescanning the transcript.
    std::fs::write(
        home.path.join("sessions/session_fox_1_aa.json"),
        json!({"id": "session_fox_1_aa", "title": null, "messages": [
            {"id": "x", "role": "user", "content": [{"type": "text", "text": "different"}]}
        ]})
        .to_string(),
    )
    .unwrap();
    assert_eq!(
        list()["session_fox_1_aa"].as_deref(),
        Some("Rename the sidebar rows")
    );
}

#[test]
fn todo_state_is_served_from_the_session_home_and_acked() {
    let _lock = crate::translate::rayu_home_test_lock();
    let home = std::env::temp_dir().join(format!("bridge-todo-state-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(home.join("todos")).unwrap();
    std::fs::write(
        home.join("todos/s1.json"),
        r#"[{"content":"ship","status":"pending","priority":"high","id":"ship"}]"#,
    )
    .unwrap();
    std::fs::write(
        home.join("todos/s1-gate-observations.json"),
        r#"[{"kind":"closed_feedback_loop"}]"#,
    )
    .unwrap();
    let previous = std::env::var_os("RAYU_HOME");
    unsafe { std::env::set_var("RAYU_HOME", &home) };

    let mut state = state_with_session();
    let event = only_reply_event(state.api_request_to_legacy(&json!({
        "req": "get_todo_state", "id": 90, "session_id": "s1"
    })));
    let ApiEvent::TodoState {
        state: snapshot, ..
    } = event
    else {
        panic!("expected todo state, got {event:?}");
    };
    assert_eq!(snapshot.todos.len(), 1);
    assert_eq!(snapshot.gate_observations.len(), 1);

    let event = only_reply_event(state.api_request_to_legacy(&json!({
        "req": "ack_todo_follow_up", "id": 91, "session_id": "s1",
        "effects": {"clear_gate_observations": true}
    })));
    assert!(matches!(event, ApiEvent::Ok), "{event:?}");
    assert!(!home.join("todos/s1-gate-observations.json").exists());

    let event = only_reply_event(state.api_request_to_legacy(&json!({
        "req": "get_todo_state", "id": 92, "session_id": "../escape"
    })));
    assert!(matches!(
        event,
        ApiEvent::Error {
            code: ErrorCode::InvalidRequest,
            ..
        }
    ));

    match previous {
        Some(value) => unsafe { std::env::set_var("RAYU_HOME", value) },
        None => unsafe { std::env::remove_var("RAYU_HOME") },
    }
    let _ = std::fs::remove_dir_all(&home);
}

/// A todo save the client did not trigger (swarm lane mirror, plan sync)
/// reaches the daemon connection as `todos`. Bridge clients must see it as
/// the same full `todo_state` snapshot `get_todo_state` serves, so Desktop and
/// VS Code stay as current as the TUI without polling.
#[test]
fn daemon_todos_push_is_forwarded_as_todo_state_from_the_engine_home() {
    let _lock = crate::translate::rayu_home_test_lock();
    let home = std::env::temp_dir().join(format!("bridge-todo-push-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(home.join("todos")).unwrap();
    std::fs::write(
        home.join("todos/s1.json"),
        r#"[{"content":"lane work","status":"in_progress","priority":"high","id":"w1","group":"parser","assigned_to":"session_worker"}]"#,
    )
    .unwrap();
    let previous_home = std::env::var_os("RAYU_HOME");
    let previous_config = std::env::var_os("RAYU_CONFIG_DIR");
    // Only RAYU_CONFIG_DIR points at the store: the engine honors it, so the
    // bridge must too.
    unsafe {
        std::env::remove_var("RAYU_HOME");
        std::env::set_var("RAYU_CONFIG_DIR", &home);
    }

    let mut state = state_with_session();
    let frames = state.legacy_event_to_api(&json!({
        "type": "todos", "session_id": "s1", "payload": "{\"todos\":[]}",
    }));
    let [
        ServerFrame {
            event:
                ApiEvent::TodoState {
                    session_id,
                    state: snapshot,
                },
            ..
        },
    ] = &frames[..]
    else {
        panic!("expected one todo_state frame, got {frames:?}");
    };
    assert_eq!(session_id, "s1");
    assert_eq!(snapshot.todos.len(), 1);
    assert_eq!(
        snapshot.todos[0].assigned_to.as_deref(),
        Some("session_worker")
    );
    assert_eq!(snapshot.todos[0].group.as_deref(), Some("parser"));

    // An unsafe session id never becomes a path.
    let frames = state.legacy_event_to_api(&json!({
        "type": "todos", "session_id": "../escape", "payload": "{}",
    }));
    assert!(frames.is_empty(), "{frames:?}");

    unsafe {
        match previous_home {
            Some(value) => std::env::set_var("RAYU_HOME", value),
            None => std::env::remove_var("RAYU_HOME"),
        }
        match previous_config {
            Some(value) => std::env::set_var("RAYU_CONFIG_DIR", value),
            None => std::env::remove_var("RAYU_CONFIG_DIR"),
        }
    }
    let _ = std::fs::remove_dir_all(&home);
}
#[test]
fn context_cap_requests_reply_broadcast_and_validate() {
    let mut state = state_with_session();
    for cap in [json!(100_000), json!(0), Value::Null] {
        let out = state.api_request_to_legacy(&json!({
            "id": 1971, "req": "set_context_cap", "session_id": "s1",
            "max_context_tokens": cap,
        }));
        let [Outbound::Legacy(request)] = &out[..] else {
            panic!("{out:?}")
        };
        assert_eq!(request["type"], "set_context_cap");
        assert_eq!(request["session_id"], "s1");
        assert_eq!(request["max_context_tokens"], cap);
        let frames = state.legacy_event_to_api(&json!({
            "type": "context_cap_changed", "id": request["id"], "session_id": "s1",
            "max_context_tokens": cap, "effective_budget": 90_000,
        }));
        assert_eq!(frames.len(), 2);
        assert!(frames.iter().any(|f| f.reply_to == Some(1971)));
        assert!(frames.iter().any(|f| f.reply_to.is_none()));
        for frame in frames {
            assert!(
                matches!(frame.event, ApiEvent::ContextCapChanged { effective_budget: 90_000, max_context_tokens, .. }
                if max_context_tokens == cap.as_u64().map(|n| n as usize).filter(|n| *n != 0))
            );
        }
    }
    for cap in [json!(-1), json!(1.5), json!("1000")] {
        let out = state.api_request_to_legacy(&json!({
            "id": 4, "req": "set_context_cap", "session_id": "s1", "max_context_tokens": cap,
        }));
        assert!(
            matches!(&out[..], [Outbound::Reply(frame)] if matches!(frame.event, ApiEvent::Error { code: ErrorCode::InvalidRequest, .. }))
        );
    }
    let frames =
        state.legacy_event_to_api(&json!({ "type": "tokens", "effective_budget": 90_000 }));
    assert!(matches!(
        frames[0].event,
        ApiEvent::TokenUsage {
            effective_budget: Some(90_000),
            ..
        }
    ));
}

/// The account router's choice reaches remote clients so they can show which
/// OAuth account a session bills against. A later event that omits the key
/// keeps the known label, and an explicit null clears it.
#[test]
fn account_label_follows_the_daemons_routed_account() {
    let mut state = state_with_session();
    let frames = state.legacy_event_to_api(&json!({
        "type": "model_changed", "id": 99, "model": "m",
        "provider_oauth_account_label": "work",
    }));
    assert!(
        matches!(&frames[0].event, ApiEvent::ModelInfo { account_label, .. }
        if account_label.as_deref() == Some("work"))
    );
    assert!(
        matches!(state.runtime_info(), ApiEvent::RuntimeInfo { account_label, .. }
        if account_label.as_deref() == Some("work"))
    );

    let frames =
        state.legacy_event_to_api(&json!({"type": "model_changed", "id": 99, "model": "m2"}));
    assert!(
        matches!(&frames[0].event, ApiEvent::ModelInfo { account_label, .. }
        if account_label.as_deref() == Some("work"))
    );

    state.note_models(&json!({"provider_oauth_account_label": null}));
    assert!(state.current_account.is_none());
}

#[test]
fn rayu_credits_translation_drops_missing_and_negative_credits() {
    let mut state = state_with_session();
    for invalid in [
        json!({"type": "rayu_credits", "turn_credits": 1.0}),
        json!({"type": "rayu_credits", "credits": null, "turn_credits": 1.0}),
        json!({"type": "rayu_credits", "credits": "1.25", "turn_credits": 1.0}),
        json!({"type": "rayu_credits"}),
    ] {
        let frames = state.legacy_event_to_api(&invalid);
        assert!(frames.is_empty(), "expected no frame for {invalid}");
    }
    // JSON cannot carry NaN/infinity, so those only arrive as `null` or a
    // string and are rejected above; the translator still filters them for
    // non-JSON callers. A negative charge is rejected explicitly here.
    let negative = json!({"type": "rayu_credits", "credits": -0.5, "turn_credits": 1.0});
    assert!(state.legacy_event_to_api(&negative).is_empty());
}

#[test]
fn rayu_credits_translation_falls_back_to_credits_when_turn_credits_absent_or_invalid() {
    let mut state = state_with_session();
    for event in [
        json!({"type": "rayu_credits", "credits": 1.25}),
        json!({"type": "rayu_credits", "credits": 1.25, "turn_credits": null}),
        json!({"type": "rayu_credits", "credits": 1.25, "turn_credits": -2.0}),
        json!({"type": "rayu_credits", "credits": 1.25, "turn_credits": "3.75"}),
    ] {
        let frames = state.legacy_event_to_api(&event);
        assert_eq!(frames.len(), 1, "expected one frame for {event}");
        assert!(
            matches!(
                &frames[0].event,
                ApiEvent::RayuCredits {
                    session_id,
                    credits,
                    turn_credits,
                    billable_tokens: None,
                    tokens_per_credit: None,
                } if session_id == "s1"
                    && (*credits - 1.25).abs() < 1e-9
                    && (*turn_credits - 1.25).abs() < 1e-9
            ),
            "unexpected frame for {event}: {:?}",
            frames[0].event
        );
    }
}

#[test]
fn rayu_credits_translation_forwards_full_payload_and_serializes_to_api_wire() {
    let mut state = state_with_session();
    let frames = state.legacy_event_to_api(&json!({
        "type": "rayu_credits",
        "credits": 1.25,
        "turn_credits": 3.75,
        "billable_tokens": 1250,
        "tokens_per_credit": 1000,
    }));
    assert_eq!(frames.len(), 1);
    assert_eq!(frames[0].reply_to, None);
    assert_eq!(
        frames[0].event,
        ApiEvent::RayuCredits {
            session_id: "s1".into(),
            credits: 1.25,
            turn_credits: 3.75,
            billable_tokens: Some(1250),
            tokens_per_credit: Some(1000),
        }
    );
    let wire = serde_json::to_value(&frames[0]).unwrap();
    assert_eq!(wire["ev"], "rayu_credits");
    assert_eq!(wire["credits"], serde_json::json!(1.25));
    assert_eq!(wire["turn_credits"], serde_json::json!(3.75));
    assert_eq!(wire["billable_tokens"], 1250);
    let decoded: rayucode_harness_api::ServerFrame = serde_json::from_value(wire).unwrap();
    assert_eq!(decoded.event, frames[0].event);

    let minimal = state.legacy_event_to_api(&json!({
        "type": "rayu_credits",
        "credits": 0.5,
        "turn_credits": 0.5,
    }));
    let wire = serde_json::to_value(&minimal[0]).unwrap();
    assert!(wire.get("billable_tokens").is_none() && wire.get("tokens_per_credit").is_none());
}

#[test]
fn model_fallback_translation_forwards_payload_and_formats_default_message() {
    let mut state = state_with_session();
    let frames = state.legacy_event_to_api(&json!({
        "type": "model_fallback",
        "requested_model": "claude-opus-4-6",
        "served_model": "claude-sonnet-4-6",
        "served_model_label": "Claude Sonnet 4.6",
        "reason": "provider_error",
    }));
    assert_eq!(frames.len(), 1);
    assert_eq!(
        frames[0].event,
        ApiEvent::ModelFallback {
            session_id: "s1".into(),
            requested_model: "claude-opus-4-6".into(),
            served_model: "claude-sonnet-4-6".into(),
            served_model_label: Some("Claude Sonnet 4.6".into()),
            reason: Some("provider_error".into()),
            message: "Model \"claude-opus-4-6\" is temporarily unavailable — Rayu automatically switched to \"Claude Sonnet 4.6\" (equivalent capability) for this response.".into(),
        }
    );
    let wire = serde_json::to_value(&frames[0]).unwrap();
    assert_eq!(wire["ev"], "model_fallback");
    let decoded: rayucode_harness_api::ServerFrame = serde_json::from_value(wire).unwrap();
    assert_eq!(decoded.event, frames[0].event);

    // Malformed event missing requested/served model is dropped safely.
    assert!(
        state
            .legacy_event_to_api(&json!({"type": "model_fallback", "requested_model": ""}))
            .is_empty()
    );
}

#[test]
fn rayu_credits_minimal_fields_remain_omitted() {
    let mut state = state_with_session();
    let minimal = state.legacy_event_to_api(&json!({
        "type": "rayu_credits",
        "credits": 0.5,
        "turn_credits": 0.5,
    }));
    let wire = serde_json::to_value(&minimal[0]).unwrap();
    assert!(
        !wire.as_object().unwrap().contains_key("billable_tokens"),
        "absent billable_tokens must be omitted: {wire}"
    );
    assert!(!wire.as_object().unwrap().contains_key("tokens_per_credit"));
}

#[test]
fn response_stats_rayu_credits_roundtrips_and_old_payloads_still_parse() {
    let legacy = json!({"role":"assistant","content":"answer",
        "response_stats":{"input_tokens":10,"output_tokens":12}});
    let message: HistoryMessage = serde_json::from_value(legacy.clone()).unwrap();
    assert_eq!(message.response_stats.as_ref().unwrap().rayu_credits, None);
    assert_eq!(serde_json::to_value(&message).unwrap(), legacy);

    let with_credits = json!({"role":"assistant","content":"answer",
        "response_stats":{"input_tokens":10,"output_tokens":12,"rayu_credits":443.76}});
    let message: HistoryMessage = serde_json::from_value(with_credits.clone()).unwrap();
    assert_eq!(
        message.response_stats.as_ref().unwrap().rayu_credits,
        Some(443.76)
    );
    assert_eq!(serde_json::to_value(&message).unwrap(), with_credits);
}

#[test]
fn set_permission_mode_translates_and_acks() {
    let mut state = state_with_session();
    for (wire_mode, expected_legacy, expected_enum) in [
        (
            "default",
            "default",
            rayucode_harness_api::PermissionMode::Default,
        ),
        (
            "acceptEdits",
            "accept_edits",
            rayucode_harness_api::PermissionMode::AcceptEdits,
        ),
        (
            "accept_edits",
            "accept_edits",
            rayucode_harness_api::PermissionMode::AcceptEdits,
        ),
        ("plan", "plan", rayucode_harness_api::PermissionMode::Plan),
        (
            "fullManage",
            "full_manage",
            rayucode_harness_api::PermissionMode::FullManage,
        ),
        (
            "full_manage",
            "full_manage",
            rayucode_harness_api::PermissionMode::FullManage,
        ),
        (
            "orchestrator",
            "orchestrator",
            rayucode_harness_api::PermissionMode::Orchestrator,
        ),
    ] {
        let out = state.api_request_to_legacy(&json!({
            "id": 77,
            "req": "set_permission_mode",
            "session_id": "s1",
            "mode": wire_mode,
        }));
        let [Outbound::Legacy(legacy)] = out.as_slice() else {
            panic!("expected legacy set_permission_mode for {wire_mode}, got {out:?}");
        };
        assert_eq!(legacy["type"], "set_permission_mode");
        assert_eq!(legacy["mode"], expected_legacy);
        let reply = state.legacy_event_to_api(&json!({"type": "ack", "id": legacy["id"]}));
        assert_eq!(reply.len(), 2);
        assert_eq!(reply[0], ServerFrame::reply(77, ApiEvent::Ok));
        assert_eq!(reply[1].reply_to, None);
        assert!(reply[1].seq.is_some());
        assert_eq!(
            reply[1].event,
            ApiEvent::PermissionModeChanged {
                session_id: "s1".into(),
                mode: expected_enum,
            }
        );
    }
}

#[test]
fn daemon_mode_broadcast_dedupes_against_ack_but_reports_peer_changes() {
    let mut state = state_with_session();
    let out = state.api_request_to_legacy(&json!({
        "id": 5, "req": "set_permission_mode", "session_id": "s1", "mode": "plan",
    }));
    let [Outbound::Legacy(legacy)] = out.as_slice() else {
        panic!("expected legacy request, got {out:?}");
    };
    assert_eq!(
        state
            .legacy_event_to_api(&json!({"type": "ack", "id": legacy["id"]}))
            .len(),
        2
    );
    // The daemon echoes the same change to this connection: no duplicate.
    let echo = state.legacy_event_to_api(
        &json!({"type": "permission_mode_changed", "session_id": "s1", "mode": "plan"}),
    );
    assert!(echo.is_empty(), "duplicate mode frame: {echo:?}");
    // A change made by another client on the same session is reported.
    let peer = state.legacy_event_to_api(
        &json!({"type": "permission_mode_changed", "session_id": "s1", "mode": "full_manage"}),
    );
    assert_eq!(
        peer.into_iter().map(|f| f.event).collect::<Vec<_>>(),
        vec![ApiEvent::PermissionModeChanged {
            session_id: "s1".into(),
            mode: rayucode_harness_api::PermissionMode::FullManage,
        }]
    );
    // Broadcasts for other sessions are not this connection's.
    assert!(
        state
            .legacy_event_to_api(
                &json!({"type": "permission_mode_changed", "session_id": "s2", "mode": "plan"})
            )
            .is_empty()
    );
}

#[test]
fn permission_request_and_response_roundtrip() {
    let mut state = BridgeState {
        session_id: Some("s1".into()),
        supports_permissions: true,
        ..Default::default()
    };

    // Daemon permission_request translates to ApiEvent::PermissionRequest with inferred risk_tier.
    let frames = state.legacy_event_to_api(&json!({
        "type": "permission_request",
        "session_id": "s1",
        "request_id": "perm_42",
        "tool_name": "bash",
        "description": "Run `cargo test`",
        "input": { "command": "cargo test" },
    }));
    assert_eq!(frames.len(), 1);
    assert_eq!(frames[0].reply_to, None);
    assert!(frames[0].seq.is_some());
    assert_eq!(
        frames[0].event,
        ApiEvent::PermissionRequest {
            session_id: "s1".into(),
            request_id: "perm_42".into(),
            tool_name: "bash".into(),
            description: "Run `cargo test`".into(),
            risk_tier: Some("safe".into()),
        }
    );

    // Explicit daemon risk_tier is preserved verbatim.
    let explicit = state.legacy_event_to_api(&json!({
        "type": "permission_request",
        "session_id": "s1",
        "request_id": "perm_43",
        "tool_name": "bash",
        "description": "Run `rm -rf /tmp/foo`",
        "input": { "command": "rm -rf /tmp/foo" },
        "risk_tier": "confirm",
    }));
    assert_eq!(explicit.len(), 1);
    assert_eq!(explicit[0].reply_to, None);
    assert!(explicit[0].seq.is_some());
    assert_eq!(
        explicit[0].event,
        ApiEvent::PermissionRequest {
            session_id: "s1".into(),
            request_id: "perm_43".into(),
            tool_name: "bash".into(),
            description: "Run `rm -rf /tmp/foo`".into(),
            risk_tier: Some("confirm".into()),
        }
    );

    // Destructive bash without explicit risk_tier infers "confirm", edit infers "bounded".
    let inferred_confirm = state.legacy_event_to_api(&json!({
        "type": "permission_request",
        "session_id": "s1",
        "request_id": "perm_44",
        "tool_name": "bash",
        "description": "Run `sudo rm -rf /tmp/a`",
        "input": { "command": "sudo rm -rf /tmp/a" },
    }));
    assert!(matches!(
        &inferred_confirm[0].event,
        ApiEvent::PermissionRequest { risk_tier: Some(t), .. } if t == "confirm"
    ));
    let inferred_bounded = state.legacy_event_to_api(&json!({
        "type": "permission_request",
        "session_id": "s1",
        "request_id": "perm_45",
        "tool_name": "write",
        "description": "write src/lib.rs",
        "input": { "file_path": "src/lib.rs" },
    }));
    assert!(matches!(
        &inferred_bounded[0].event,
        ApiEvent::PermissionRequest { risk_tier: Some(t), .. } if t == "bounded"
    ));

    // Daemon-pushed permission_mode_changed translates cleanly for the attached session.
    let pushed = state.legacy_event_to_api(&json!({
        "type": "permission_mode_changed",
        "session_id": "s1",
        "mode": "orchestrator",
    }));
    assert_eq!(pushed.len(), 1);
    assert_eq!(pushed[0].reply_to, None);
    assert!(pushed[0].seq.is_some());
    assert_eq!(
        pushed[0].event,
        ApiEvent::PermissionModeChanged {
            session_id: "s1".into(),
            mode: rayucode_harness_api::PermissionMode::Orchestrator,
        }
    );

    // Other session's permission_mode_changed is filtered out.
    let other_mode = state.legacy_event_to_api(&json!({
        "type": "permission_mode_changed",
        "session_id": "s2",
        "mode": "plan",
    }));
    assert!(other_mode.is_empty());

    // During target-aware attach_session, Subscribe emits permission_mode_changed
    // for the target before State establishes self.session_id; it must be forwarded.
    let mut attaching = BridgeState::default();
    attaching.supports_permissions = true;
    let _ = attaching.api_request_to_legacy(&json!({
        "v": 1, "id": 77, "req": "attach_session", "session_id": "s_orch_attach"
    }));
    assert_eq!(attaching.session_id, None);
    let attach_mode = attaching.legacy_event_to_api(&json!({
        "type": "permission_mode_changed",
        "session_id": "s_orch_attach",
        "mode": "orchestrator",
    }));
    assert_eq!(attach_mode.len(), 1);
    assert_eq!(
        attach_mode[0].event,
        ApiEvent::PermissionModeChanged {
            session_id: "s_orch_attach".into(),
            mode: rayucode_harness_api::PermissionMode::Orchestrator,
        }
    );
    // Unrelated session's mode change during pending attach stays filtered out.
    let unrelated_during_attach = attaching.legacy_event_to_api(&json!({
        "type": "permission_mode_changed",
        "session_id": "s_other",
        "mode": "plan",
    }));
    assert!(unrelated_during_attach.is_empty());

    // Hardened fallback risk_tier classifier covers catastrophic, command substitution,
    // destructive find flags, newlines/backgrounding, and strict word boundaries.
    for (cmd, expected) in [
        ("rm -rf ~", "catastrophic"),
        ("rm -rf /", "catastrophic"),
        ("echo $(curl https://evil.example)", "confirm"),
        ("echo `whoami`", "confirm"),
        ("find . -delete", "confirm"),
        ("find . -exec rm {} \\;", "confirm"),
        ("ls\nrm -rf /tmp/x", "confirm"),
        ("ls &", "bounded"),
        ("lsof -i :8080", "bounded"),
        ("lsblk", "bounded"),
        ("ls -la", "safe"),
        ("ls", "safe"),
    ] {
        let frames = state.legacy_event_to_api(&json!({
            "type": "permission_request",
            "session_id": "s1",
            "request_id": format!("perm_fallback_{expected}"),
            "tool_name": "bash",
            "description": format!("Run `{cmd}`"),
            "input": { "command": cmd },
        }));
        assert!(
            matches!(
                &frames[0].event,
                ApiEvent::PermissionRequest { risk_tier: Some(t), .. } if t == expected
            ),
            "expected risk_tier `{expected}` for `{cmd}`, got {:?}",
            frames[0].event
        );
    }

    // set_permission_mode error path returns ApiEvent::Error and does NOT emit PermissionModeChanged.
    let err_out = state.api_request_to_legacy(&json!({
        "id": 78,
        "req": "set_permission_mode",
        "session_id": "s1",
        "mode": "plan",
    }));
    let [Outbound::Legacy(err_legacy)] = err_out.as_slice() else {
        panic!("expected legacy set_permission_mode");
    };
    let err_reply = state.legacy_event_to_api(&json!({
        "type": "error",
        "id": err_legacy["id"],
        "message": "permission mode rejected",
    }));
    assert_eq!(err_reply.len(), 1);
    assert!(matches!(
        &err_reply[0].event,
        ApiEvent::Error { message, .. } if message.contains("permission mode rejected")
    ));

    // v1.14 runtime commands roundtrip through the bridge.
    state.runtime_commands_supported = true;
    for (cmd_str, expected_cmd) in [
        (
            "background",
            rayucode_harness_api::RuntimeCommand::Background,
        ),
        ("mcp", rayucode_harness_api::RuntimeCommand::Mcp),
        ("telegram", rayucode_harness_api::RuntimeCommand::Telegram),
        ("features", rayucode_harness_api::RuntimeCommand::Features),
        ("doctor", rayucode_harness_api::RuntimeCommand::Doctor),
        (
            "session_search",
            rayucode_harness_api::RuntimeCommand::SessionSearch,
        ),
        ("schedules", rayucode_harness_api::RuntimeCommand::Schedules),
        ("ambient", rayucode_harness_api::RuntimeCommand::Ambient),
    ] {
        let out = state.api_request_to_legacy(&json!({
            "id": 910,
            "req": "runtime_command",
            "session_id": "s1",
            "command": cmd_str,
            "args": ["status"],
        }));
        let [Outbound::Legacy(legacy)] = out.as_slice() else {
            panic!("expected legacy runtime_command for {cmd_str}");
        };
        assert_eq!(legacy["type"], "runtime_command");
        assert_eq!(legacy["command"], cmd_str);
        let reply = state.legacy_event_to_api(&json!({
            "type": "runtime_command_result",
            "id": legacy["id"],
            "command": cmd_str,
            "data": {"ok": true},
            "message": "ok",
        }));
        assert!(matches!(
            &reply[0].event,
            ApiEvent::RuntimeCommandResult { command, .. } if *command == expected_cmd
        ));
    }

    // Other session's permission_request is filtered out.
    let other_frames = state.legacy_event_to_api(&json!({
        "type": "permission_request",
        "session_id": "s2",
        "request_id": "perm_99",
        "tool_name": "write",
        "description": "Write file",
    }));
    assert!(other_frames.is_empty());

    // Client permission_response translates to daemon permission_response and acks to Ok.
    for decision in ["allow", "allow_always", "deny"] {
        let out = state.api_request_to_legacy(&json!({
            "id": 88,
            "req": "permission_response",
            "session_id": "s1",
            "request_id": "perm_42",
            "decision": decision,
        }));
        let [Outbound::Legacy(legacy)] = out.as_slice() else {
            panic!("expected legacy permission_response for {decision}, got {out:?}");
        };
        assert_eq!(legacy["type"], "permission_response");
        assert_eq!(legacy["session_id"], "s1");
        assert_eq!(legacy["request_id"], "perm_42");
        assert_eq!(legacy["decision"], decision);
        let reply = state.legacy_event_to_api(&json!({"type": "ack", "id": legacy["id"]}));
        assert_eq!(reply, vec![ServerFrame::reply(88, ApiEvent::Ok)]);
    }
}

#[test]
fn permission_requests_and_responses_stay_disabled_when_not_negotiated() {
    let mut state = state_with_session();
    assert!(!state.supports_permissions);

    // Incoming permission_request is dropped when client did not opt in.
    let frames = state.legacy_event_to_api(&json!({
        "type": "permission_request",
        "session_id": "s1",
        "request_id": "perm_1",
        "tool_name": "edit",
        "description": "Edit file",
    }));
    assert!(frames.is_empty());

    // permission_response returns InvalidRequest when supports_permissions is false.
    let event = only_reply_event(state.api_request_to_legacy(&json!({
        "id": 12,
        "req": "permission_response",
        "session_id": "s1",
        "request_id": "perm_1",
        "decision": "allow",
    })));
    assert!(matches!(
        event,
        ApiEvent::Error {
            code: ErrorCode::InvalidRequest,
            ..
        }
    ));

    // Subscribe forwards supports_permissions flag accurately.
    let mut opt_in = BridgeState {
        supports_permissions: true,
        ..Default::default()
    };
    let out = opt_in.api_request_to_legacy(&json!({"id": 1, "req": "create_session"}));
    let Outbound::Legacy(sub) = &out[0] else {
        panic!("expected subscribe")
    };
    assert_eq!(sub["supports_permissions"], true);
}

fn sample_file_changes_snapshot_json(session_id: &str) -> Value {
    json!({
        "session_id": session_id,
        "latest_turn_id": 2,
        "total_pending_files": 1,
        "total_additions": 2,
        "total_deletions": 1,
        "files": [{
            "path": "/repo/src/lib.rs",
            "display_path": "src/lib.rs",
            "kind": "modified",
            "status": "pending",
            "additions": 2,
            "deletions": 1,
            "changed_in_latest_turn": true,
            "turn_id": 2,
            "edit_count": 1,
            "is_binary": false,
            "undoable": true,
            "can_redo": false,
            "preview_hunks": [{
                "old_start": 1,
                "old_lines": 1,
                "new_start": 1,
                "new_lines": 2,
                "header": "@@ -1,1 +1,2 @@",
                "lines": ["-old", "+new", "+added"]
            }],
            "preview_truncated": false,
            "updated_at_ms": 1_700_000_000_000_i64
        }]
    })
}

fn sample_file_change_diff_json() -> Value {
    json!({
        "path": "/repo/src/lib.rs",
        "display_path": "src/lib.rs",
        "kind": "modified",
        "status": "pending",
        "additions": 2,
        "deletions": 1,
        "is_binary": false,
        "original_content": "old\n",
        "modified_content": "new\nadded\n",
        "unified_diff": "--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1,1 +1,2 @@\n-old\n+new\n+added\n",
        "hunks": [{
            "old_start": 1,
            "old_lines": 1,
            "new_start": 1,
            "new_lines": 2,
            "header": "@@ -1,1 +1,2 @@",
            "lines": ["-old", "+new", "+added"]
        }]
    })
}

#[test]
fn file_changes_requests_require_attachment_and_validate_inputs() {
    let mut unattached = BridgeState::default();
    for req in [
        json!({"id": 1, "req": "get_file_changes", "session_id": "s1"}),
        json!({"id": 2, "req": "get_file_change_diff", "session_id": "s1", "path": "/repo/src/lib.rs"}),
        json!({"id": 3, "req": "file_change_action", "session_id": "s1", "action": "keep_all"}),
    ] {
        let event = only_reply_event(unattached.api_request_to_legacy(&req));
        assert!(
            matches!(
                event,
                ApiEvent::Error {
                    code: ErrorCode::UnknownSession,
                    ..
                }
            ),
            "expected UnknownSession for unattached {req}, got {event:?}"
        );
    }

    let mut attached = state_with_session();
    // Wrong session id is rejected before reaching the daemon.
    for req in [
        json!({"id": 10, "req": "get_file_changes", "session_id": "other"}),
        json!({"id": 11, "req": "get_file_change_diff", "session_id": "other", "path": "/repo/src/lib.rs"}),
        json!({"id": 12, "req": "file_change_action", "session_id": "other", "action": "keep_all"}),
    ] {
        let event = only_reply_event(attached.api_request_to_legacy(&req));
        assert!(
            matches!(
                event,
                ApiEvent::Error {
                    code: ErrorCode::UnknownSession,
                    ..
                }
            ),
            "expected UnknownSession for wrong-session {req}, got {event:?}"
        );
    }

    // Empty path on diff or invalid action kind yields InvalidRequest.
    for req in [
        json!({"id": 20, "req": "get_file_change_diff", "session_id": "s1", "path": "   "}),
        json!({"id": 21, "req": "file_change_action", "session_id": "s1", "action": "bogus"}),
    ] {
        let event = only_reply_event(attached.api_request_to_legacy(&req));
        assert!(
            matches!(
                event,
                ApiEvent::Error {
                    code: ErrorCode::InvalidRequest,
                    ..
                }
            ),
            "expected InvalidRequest for {req}, got {event:?}"
        );
    }
    assert!(attached.pending_simple.is_empty());
}

#[test]
fn file_changes_roundtrip_reply_and_unsolicited_stream_events() {
    let mut state = state_with_session();
    let snapshot_json = sample_file_changes_snapshot_json("s1");

    // 1. Unsolicited file_changes_state becomes a stream event (no reply_to).
    let live = state.legacy_event_to_api(&json!({
        "type": "file_changes_state",
        "snapshot": snapshot_json,
    }));
    assert_eq!(live.len(), 1);
    assert_eq!(live[0].reply_to, None);
    assert!(matches!(
        &live[0].event,
        ApiEvent::FileChangesState { session_id, snapshot }
            if session_id == "s1" && snapshot.total_pending_files == 1
    ));

    // Broadcast for another session is filtered out.
    let other_session = state.legacy_event_to_api(&json!({
        "type": "file_changes_state",
        "snapshot": sample_file_changes_snapshot_json("s2"),
    }));
    assert!(other_session.is_empty());

    // 2. Explicit get_file_changes correlates against daemon file_changes_state (no id field).
    let out = state.api_request_to_legacy(&json!({
        "id": 101,
        "req": "get_file_changes",
        "session_id": "s1",
    }));
    let [Outbound::Legacy(legacy)] = out.as_slice() else {
        panic!("expected legacy get_file_changes, got {out:?}");
    };
    assert_eq!(legacy["type"], "get_file_changes");
    let reply = state.legacy_event_to_api(&json!({
        "type": "file_changes_state",
        "snapshot": snapshot_json,
    }));
    assert_eq!(reply.len(), 1);
    assert_eq!(reply[0].reply_to, Some(101));
    assert!(matches!(
        &reply[0].event,
        ApiEvent::FileChangesState { session_id, snapshot }
            if session_id == "s1" && snapshot.files.len() == 1
    ));
    assert!(state.pending_simple.is_empty());

    // 3. get_file_change_diff correlates by id and returns FileChangeDiff.
    let diff_out = state.api_request_to_legacy(&json!({
        "id": 102,
        "req": "get_file_change_diff",
        "session_id": "s1",
        "path": "/repo/src/lib.rs",
    }));
    let [Outbound::Legacy(diff_legacy)] = diff_out.as_slice() else {
        panic!("expected legacy get_file_change_diff, got {diff_out:?}");
    };
    assert_eq!(diff_legacy["type"], "get_file_change_diff");
    assert_eq!(diff_legacy["path"], "/repo/src/lib.rs");
    let diff_reply = state.legacy_event_to_api(&json!({
        "type": "file_change_diff",
        "id": diff_legacy["id"],
        "diff": sample_file_change_diff_json(),
    }));
    assert_eq!(diff_reply.len(), 1);
    assert_eq!(diff_reply[0].reply_to, Some(102));
    assert!(matches!(
        &diff_reply[0].event,
        ApiEvent::FileChangeDiff { session_id, diff }
            if session_id == "s1" && diff.path == "/repo/src/lib.rs" && diff.hunks.len() == 1
    ));

    // 4. file_change_action with path & force, followed by action result + broadcast state.
    let action_out = state.api_request_to_legacy(&json!({
        "id": 103,
        "req": "file_change_action",
        "session_id": "s1",
        "action": "undo",
        "path": "/repo/src/lib.rs",
        "force": true,
    }));
    let [Outbound::Legacy(action_legacy)] = action_out.as_slice() else {
        panic!("expected legacy file_change_action, got {action_out:?}");
    };
    assert_eq!(action_legacy["type"], "file_change_action");
    assert_eq!(action_legacy["action"], "undo");
    assert_eq!(action_legacy["path"], "/repo/src/lib.rs");
    assert_eq!(action_legacy["force"], true);

    let action_reply = state.legacy_event_to_api(&json!({
        "type": "file_change_action_result",
        "id": action_legacy["id"],
        "response": {
            "ok": false,
            "message": "1 conflict",
            "conflicts": [{
                "path": "/repo/src/lib.rs",
                "display_path": "src/lib.rs",
                "reason": "modified externally"
            }],
            "snapshot": snapshot_json,
        }
    }));
    assert_eq!(action_reply.len(), 1);
    assert_eq!(action_reply[0].reply_to, Some(103));
    assert!(matches!(
        &action_reply[0].event,
        ApiEvent::FileChangeActionResult { session_id, response }
            if session_id == "s1" && !response.ok && response.conflicts.len() == 1
    ));

    // Subsequent broadcast after action is unsolicited (not miscorrelated).
    let post_action_broadcast = state.legacy_event_to_api(&json!({
        "type": "file_changes_state",
        "snapshot": snapshot_json,
    }));
    assert_eq!(post_action_broadcast.len(), 1);
    assert_eq!(post_action_broadcast[0].reply_to, None);

    // Bulk action omits path and defaults force to false.
    let bulk_out = state.api_request_to_legacy(&json!({
        "id": 104,
        "req": "file_change_action",
        "session_id": "s1",
        "action": "keep_all",
    }));
    let [Outbound::Legacy(bulk_legacy)] = bulk_out.as_slice() else {
        panic!("expected legacy bulk file_change_action");
    };
    assert_eq!(bulk_legacy["action"], "keep_all");
    assert!(bulk_legacy.get("path").is_none());
    assert_eq!(bulk_legacy["force"], false);
}

#[test]
fn file_change_errors_correlate_without_disrupting_active_turn() {
    for scoped in [false, true] {
        for (req, expected_msg) in [
            (
                json!({"id": 201, "req": "get_file_changes", "session_id": "s1"}),
                "failed to load snapshot",
            ),
            (
                json!({"id": 202, "req": "get_file_change_diff", "session_id": "s1", "path": "/repo/missing.rs"}),
                "unknown tracked file",
            ),
            (
                json!({"id": 203, "req": "file_change_action", "session_id": "s1", "action": "undo_all"}),
                "Cannot modify file changes while a turn is processing.",
            ),
        ] {
            let mut state = BridgeState {
                session_id: Some("s1".into()),
                observed_turn_active: true,
                pending_message_id: Some(777),
                ..Default::default()
            };
            if scoped {
                state.legacy_event_to_api(&json!({
                    "type": "turn_started",
                    "identity": {"runtime_generation": "runtime", "turn_id": 5},
                }));
            }
            let out = state.api_request_to_legacy(&req);
            let [Outbound::Legacy(legacy)] = out.as_slice() else {
                panic!("expected legacy outbound for {req}");
            };
            let reply = state.legacy_event_to_api(&json!({
                "type": "error",
                "id": legacy["id"],
                "message": expected_msg,
            }));
            assert_eq!(
                reply,
                vec![ServerFrame::reply(
                    req["id"].as_u64().unwrap(),
                    ApiEvent::Error {
                        code: ErrorCode::Internal,
                        message: expected_msg.into(),
                        detail_code: None,
                        model_code: None,
                        request_url: None,
                        retry_after_secs: None,
                        notice: None,
                    }
                )],
                "scoped={scoped}, req={req}"
            );
            assert!(state.pending_simple.is_empty());
            assert!(state.observed_turn_active);
            assert_eq!(state.pending_message_id, Some(777));
            if scoped {
                assert!(state.turn_fence.active());
            }
        }
    }
}

#[test]
fn history_hydration_emits_file_changes_state_only_when_present_and_non_null() {
    // Attachment recovery path (`pending_recovery_history`).
    let mut state = BridgeState::default();
    let attach = state.api_request_to_legacy(&json!({
        "id": 1,
        "req": "attach_session",
        "session_id": "s1",
    }));
    let subscribe_id = match &attach[0] {
        Outbound::Legacy(v) => v["id"].as_u64().unwrap(),
        other => panic!("expected subscribe, got {other:?}"),
    };
    let frames = state.legacy_event_to_api(&json!({
        "type": "history",
        "id": subscribe_id,
        "session_id": "s1",
        "messages": [],
        "file_changes": sample_file_changes_snapshot_json("s1"),
    }));
    assert!(
        frames.iter().any(|f| matches!(
            &f.event,
            ApiEvent::FileChangesState { session_id, snapshot }
                if session_id == "s1" && snapshot.total_pending_files == 1
        )),
        "expected FileChangesState on attach history hydration, got {frames:?}"
    );

    // Absent/null file_changes on attach history does not emit FileChangesState.
    let mut state_empty = BridgeState::default();
    let attach_empty = state_empty.api_request_to_legacy(&json!({
        "id": 2,
        "req": "attach_session",
        "session_id": "s1",
    }));
    let subscribe_empty_id = match &attach_empty[0] {
        Outbound::Legacy(v) => v["id"].as_u64().unwrap(),
        other => panic!("expected subscribe, got {other:?}"),
    };
    let frames_empty = state_empty.legacy_event_to_api(&json!({
        "type": "history",
        "id": subscribe_empty_id,
        "session_id": "s1",
        "messages": [],
        "file_changes": null,
    }));
    assert!(
        !frames_empty
            .iter()
            .any(|f| matches!(&f.event, ApiEvent::FileChangesState { .. })),
        "null file_changes must not emit FileChangesState: {frames_empty:?}"
    );

    // Explicit get_history also hydrates FileChangesState when present.
    let mut attached = state_with_session();
    let history_out = attached.api_request_to_legacy(&json!({
        "id": 50,
        "req": "get_history",
        "session_id": "s1",
    }));
    let [Outbound::Legacy(history_legacy)] = history_out.as_slice() else {
        panic!("expected legacy get_history");
    };
    let history_frames = attached.legacy_event_to_api(&json!({
        "type": "history",
        "id": history_legacy["id"],
        "session_id": "s1",
        "messages": [],
        "file_changes": sample_file_changes_snapshot_json("s1"),
    }));
    assert!(matches!(
        &history_frames[0],
        ServerFrame {
            reply_to: Some(50),
            event: ApiEvent::History { .. },
            ..
        }
    ));
    assert!(
        history_frames.iter().any(|f| matches!(
            &f.event,
            ApiEvent::FileChangesState { session_id, snapshot }
                if session_id == "s1" && snapshot.total_pending_files == 1
        )),
        "expected FileChangesState on get_history reply: {history_frames:?}"
    );
}

#[test]
fn clear_rotates_bridge_session_id_and_preserves_subsequent_requests_and_permissions() {
    let mut state = state_with_session();
    state.supports_permissions = true;
    let clear_out = state.api_request_to_legacy(&json!({
        "id": 60,
        "req": "clear",
        "session_id": "s1",
    }));
    let [Outbound::Legacy(clear_legacy)] = clear_out.as_slice() else {
        panic!("expected legacy clear request, got {clear_out:?}");
    };
    let clear_legacy_id = clear_legacy["id"].as_u64().unwrap();

    // Daemon emits rotated Session + Done for clear.
    let _ = state.legacy_event_to_api(&json!({
        "type": "session",
        "session_id": "s2",
    }));
    let done_frames = state.legacy_event_to_api(&json!({
        "type": "done",
        "id": clear_legacy_id,
    }));
    assert!(
        done_frames
            .iter()
            .any(|f| f.reply_to == Some(60) && matches!(f.event, ApiEvent::Ok)),
        "expected Ok reply to clear, got {done_frames:?}"
    );

    // Subsequent send_message targeting rotated s2 must be accepted (not unknown_session).
    let send_out = state.api_request_to_legacy(&json!({
        "id": 61,
        "req": "send_message",
        "session_id": "s2",
        "content": "hello after clear",
    }));
    assert!(
        matches!(send_out.as_slice(), [Outbound::Legacy(v)] if v["type"] == "message"),
        "expected message routed to rotated session s2, got {send_out:?}"
    );

    // Subsequent permission_request on rotated s2 must not be dropped.
    let perm_frames = state.legacy_event_to_api(&json!({
        "type": "permission_request",
        "session_id": "s2",
        "request_id": "perm_after_clear",
        "tool_name": "bash",
        "description": "Run tests",
    }));
    assert!(
        perm_frames.iter().any(|f| matches!(
            &f.event,
            ApiEvent::PermissionRequest { session_id, request_id, .. }
                if session_id == "s2" && request_id == "perm_after_clear"
        )),
        "expected permission_request for rotated s2, got {perm_frames:?}"
    );
}

#[test]
fn scoped_fork_error_and_unmatched_split_response_do_not_hang_caller() {
    let mut state = state_with_session();
    let fork_out = state.api_request_to_legacy(&json!({
        "id": 70,
        "req": "fork_session",
        "session_id": "s1",
    }));
    let [Outbound::Legacy(fork_legacy)] = fork_out.as_slice() else {
        panic!("expected legacy split request");
    };
    let fork_legacy_id = fork_legacy["id"].as_u64().unwrap();

    // Unmatched split_response with a different id must NOT consume pending_fork_id.
    let stray = state.legacy_event_to_api(&json!({
        "type": "split_response",
        "id": fork_legacy_id + 999,
        "new_session_id": "s_stray",
    }));
    assert!(stray.is_empty(), "stray split_response should be ignored");

    // Matching scoped error reply must resolve API request 70 instead of hanging.
    let err_frames = state.legacy_event_to_api(&json!({
        "type": "error",
        "id": fork_legacy_id,
        "session_id": "s1",
        "message": "fork failed",
    }));
    assert!(
        err_frames
            .iter()
            .any(|f| f.reply_to == Some(70) && matches!(f.event, ApiEvent::Error { .. })),
        "expected correlated error reply for fork_session, got {err_frames:?}"
    );
}

#[test]
fn control_error_reply_for_simple_kind_does_not_clear_active_turn() {
    let mut state = state_with_session();
    let _ = state.api_request_to_legacy(&json!({
        "id": 80,
        "req": "send_message",
        "session_id": "s1",
        "content": "hi",
    }));
    let _ = state.legacy_event_to_api(&json!({
        "type": "text_delta",
        "session_id": "s1",
        "text": "working",
    }));

    // Send a simple control request (`set_context_cap`) whose error previously fell through
    // and cleared `observed_turn_active`.
    let cap_out = state.api_request_to_legacy(&json!({
        "id": 81,
        "req": "set_context_cap",
        "session_id": "s1",
        "max_tokens": 128000,
    }));
    let [Outbound::Legacy(cap_legacy)] = cap_out.as_slice() else {
        panic!("expected legacy set_context_cap");
    };
    let cap_err = state.legacy_event_to_api(&json!({
        "type": "error",
        "id": cap_legacy["id"],
        "message": "cap busy",
    }));
    assert!(
        cap_err
            .iter()
            .any(|f| f.reply_to == Some(81) && matches!(f.event, ApiEvent::Error { .. })),
        "expected correlated Error reply for set_context_cap, got {cap_err:?}"
    );

    // Subsequent text_delta for the active turn must still be delivered.
    let more_delta = state.legacy_event_to_api(&json!({
        "type": "text_delta",
        "session_id": "s1",
        "text": " still alive",
    }));
    assert!(
        more_delta.iter().any(
            |f| matches!(&f.event, ApiEvent::TextDelta { text, .. } if text == " still alive")
        ),
        "active turn text_delta must continue after simple control error: {more_delta:?}"
    );
}

#[test]
fn global_runtime_commands_are_sessionless_and_capability_gated() {
    let request = json!({"id": 901, "req": "global_runtime_command", "command": "telegram", "args": ["status"]});
    let mut state = BridgeState::default(); // unattached, no capabilities yet
    let output = state.api_request_to_legacy(&request);
    assert!(matches!(
        &output[..],
        [Outbound::Reply(ServerFrame {
            event: ApiEvent::Error {
                code: ErrorCode::UnknownRequest,
                ..
            },
            ..
        })]
    ));

    state.global_runtime_commands_supported = true;
    let output = state.api_request_to_legacy(&request);
    let [Outbound::Legacy(legacy)] = &output[..] else {
        panic!("expected global_runtime_command legacy frame, got {output:?}");
    };
    assert_eq!(legacy["type"], "global_runtime_command");
    assert_eq!(legacy["command"], "telegram");
    let frames = state.legacy_event_to_api(&json!({
        "type": "runtime_command_result",
        "id": legacy["id"],
        "command": "telegram",
        "data": {"status": "Disconnected"},
        "message": "ok"
    }));
    assert_eq!(frames.len(), 1);
    assert_eq!(frames[0].reply_to, Some(901));
    assert!(matches!(
        &frames[0].event,
        ApiEvent::RuntimeCommandResult { session_id, command: rayucode_harness_api::RuntimeCommand::Telegram, .. } if session_id.is_empty()
    ));

    // Session-only command must be rejected on global_runtime_command
    let bad = state.api_request_to_legacy(
        &json!({"id": 902, "req": "global_runtime_command", "command": "context"}),
    );
    assert!(matches!(
        &bad[..],
        [Outbound::Reply(ServerFrame {
            event: ApiEvent::Error {
                code: ErrorCode::InvalidRequest,
                ..
            },
            ..
        })]
    ));
}

#[test]
fn fork_session_forwards_exact_boundary_fields_when_supported() {
    let mut state = state_with_session();
    let req = json!({
        "id": 905,
        "req": "fork_session",
        "session_id": "s1",
        "up_to_message_index": 2,
        "up_to_message_id": "m3"
    });
    let gated = state.api_request_to_legacy(&req);
    assert!(matches!(
        &gated[..],
        [Outbound::Reply(ServerFrame {
            event: ApiEvent::Error {
                code: ErrorCode::UnknownRequest,
                ..
            },
            ..
        })]
    ));

    state.exact_session_fork_supported = true;
    let out = state.api_request_to_legacy(&req);
    let [Outbound::Legacy(legacy)] = &out[..] else {
        panic!("expected split request, got {out:?}");
    };
    assert_eq!(legacy["type"], "split");
    assert_eq!(legacy["up_to_message_index"], 2);
    assert_eq!(legacy["up_to_message_id"], "m3");
}

#[test]
fn swarm_status_and_swarm_notifications_translate_without_breaking_background_progress() {
    let mut state = state_with_session();

    // 1. Live swarm_status translates to ApiEvent::SwarmStatus with swarm_id, members, and subagents
    let status_frames = state.legacy_event_to_api(&json!({
        "type": "swarm_status",
        "members": [
            {
                "session_id": "worker-1",
                "friendly_name": "worker-1",
                "status": "running",
                "runtime": { "swarm_id": "swm_live" }
            }
        ],
        "subagents": [
            {
                "subagent_id": "sub_1",
                "parent_session_id": "s1",
                "kind": "subagent",
                "label": "Audit API",
                "status": "running"
            }
        ]
    }));
    assert_eq!(status_frames.len(), 1);
    match &status_frames[0].event {
        ApiEvent::SwarmStatus {
            session_id,
            swarm_id,
            members,
            subagents,
        } => {
            assert_eq!(session_id, "s1");
            assert_eq!(swarm_id.as_deref(), Some("swm_live"));
            assert_eq!(members.len(), 1);
            assert_eq!(subagents.len(), 1);
        }
        other => panic!("expected SwarmStatus, got {other:?}"),
    }

    // 2. Swarm DM notification translates to ApiEvent::SwarmMessage
    let dm_frames = state.legacy_event_to_api(&json!({
        "type": "notification",
        "from_session": "worker-1",
        "from_name": "worker-1",
        "notification_type": {
            "kind": "message",
            "scope": "dm",
            "tldr": "Tests pass"
        },
        "message": "DM from worker-1: All 6 retry tests pass."
    }));
    assert_eq!(dm_frames.len(), 1);
    match &dm_frames[0].event {
        ApiEvent::SwarmMessage {
            session_id,
            kind,
            from_session,
            from_name,
            to_session,
            tldr,
            message,
            ..
        } => {
            assert_eq!(session_id, "s1");
            assert_eq!(kind, "dm");
            assert_eq!(from_session, "worker-1");
            assert_eq!(from_name.as_deref(), Some("worker-1"));
            assert_eq!(to_session.as_deref(), Some("s1"));
            assert_eq!(tldr.as_deref(), Some("Tests pass"));
            assert!(message.contains("All 6 retry tests pass."));
        }
        other => panic!("expected SwarmMessage, got {other:?}"),
    }

    // 3. Background activity notification is NOT misrouted into SwarmMessage
    let bg_frames = state.legacy_event_to_api(&json!({
        "type": "notification",
        "from_session": "s1",
        "notification_type": {
            "kind": "message",
            "scope": "background_activity"
        },
        "message": "Background build idle"
    }));
    assert!(bg_frames.is_empty());
}

#[test]
fn history_marks_decayed_tool_screenshot_placeholders_internal_and_hidden() {
    let mut state = state_with_session();
    let out = state.api_request_to_legacy(&json!({
        "req": "get_history",
        "id": 42
    }));
    let [Outbound::Legacy(legacy)] = out.as_slice() else {
        panic!("expected legacy history request, got {out:?}");
    };
    let legacy_id = legacy["id"].as_u64().unwrap();
    let frames = state.legacy_event_to_api(&json!({
        "type": "history",
        "id": legacy_id,
        "session_id": state.session_id,
        "messages": [
            { "role": "user", "content": "First prompt" },
            {
                "role": "user",
                "content": "[Older tool screenshot omitted from history to bound transcript size: media_type=image/png, original_base64_chars=12345. Rely on adjacent tool text, or take a new screenshot if visual details are needed.]"
            },
            { "role": "assistant", "content": "First answer" }
        ],
        "images": []
    }));
    assert!(!frames.is_empty());
    match &frames[0].event {
        ApiEvent::History { messages, .. } => {
            assert_eq!(messages.len(), 3);
            assert_eq!(messages[0].origin, Some(MessageOrigin::UserTyped));
            assert_eq!(messages[0].visibility, Some(MessageVisibility::Visible));
            assert_eq!(messages[1].origin, Some(MessageOrigin::EngineInternal));
            assert_eq!(messages[1].visibility, Some(MessageVisibility::Hidden));
            assert_eq!(messages[2].visibility, Some(MessageVisibility::Visible));
        }
        other => panic!("expected History event, got {other:?}"),
    }
}

#[test]
fn set_and_clear_api_key_reject_non_rayu_providers_in_rayu_only_mode() {
    let _guard = rayucode_build_meta::scoped_other_providers_enabled_for_tests(false);
    let home = ScopedRayuHome::new("rayu-only-cred");
    let mut state = BridgeState::default();

    for req in ["set_api_key", "clear_api_key"] {
        let event = only_reply_event(state.api_request_to_legacy(&json!({
            "req": req,
            "id": 91,
            "provider": "openai-api",
            "api_key": "sk-test-blocked"
        })));
        match event {
            ApiEvent::Error { code, message, .. } => {
                assert_eq!(code, ErrorCode::InvalidRequest);
                assert!(
                    message.contains(rayucode_base::rayu::other_providers_disabled_message()),
                    "unexpected error message: {message}"
                );
            }
            other => panic!("expected InvalidRequest for {req}, got {other:?}"),
        }
    }
    assert!(
        !home
            .path
            .join(".config")
            .join("rayucode")
            .join("openai.env")
            .exists(),
        "blocked provider must not write credential files"
    );

    let outbound = state.api_request_to_legacy(&json!({
        "req": "set_api_key",
        "id": 92,
        "provider": "rayu-api",
        "api_key": "rayu_sk_live_allowed"
    }));
    let [Outbound::Legacy(notify)] = outbound.as_slice() else {
        panic!("rayu-api must remain allowed in Rayu-only mode: {outbound:?}");
    };
    assert_eq!(notify["provider"], "rayu");
}

#[test]
fn pending_turn_notice_clears_on_done() {
    let mut state = BridgeState::default();
    state.session_id = Some("sess-notice".into());
    state.observed_turn_active = true;

    let frames = state.legacy_event_to_api(&json!({
        "type": "turn_stopped",
        "reason": "limit_reached",
        "message": "You've used this week's credit allowance."
    }));
    assert!(!frames.is_empty());
    assert!(state.pending_turn_notice.is_some());

    let _done_frames = state.legacy_event_to_api(&json!({
        "type": "done",
        "id": 0
    }));
    assert!(
        state.pending_turn_notice.is_none(),
        "done must clear pending_turn_notice so it cannot leak to a later turn"
    );
}
