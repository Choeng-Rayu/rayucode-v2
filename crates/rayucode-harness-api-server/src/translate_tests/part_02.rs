use super::*;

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
