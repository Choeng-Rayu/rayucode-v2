use super::*;

#[test]
fn shared_engine_v1_21_wire_shapes_and_legacy_compat() {
    assert!(API_VERSION_MINOR >= 21);
    assert_eq!(SHARED_DAEMON_CAPABILITY, "shared_daemon_v1");
    assert_eq!(MULTI_PRODUCT_SESSIONS_CAPABILITY, "multi_product_sessions");
    assert_eq!(UPGRADE_RUNTIME_CAPABILITY, "upgrade_runtime_v1");

    // Legacy hello omits product and decodes to None.
    let legacy_hello: ClientFrame = serde_json::from_str(
        r#"{"v":1,"id":1,"req":"hello","min_version":1,"max_version":1,"client":"legacy/1"}"#,
    )
    .unwrap();
    assert!(matches!(
        legacy_hello.request,
        ApiRequest::Hello { product: None, .. }
    ));
    assert!(
        serde_json::to_value(&legacy_hello)
            .unwrap()
            .get("product")
            .is_none()
    );

    // Modern hello carries product.
    let product_hello = ClientFrame::new(
        2,
        ApiRequest::Hello {
            min_version: 1,
            max_version: 1,
            client: "desktop/1".into(),
            product: Some("desktop".into()),
            supports_user_response: false,
            supports_user_questions: false,
            supports_permissions: true,
        },
    );
    let hello_wire = serde_json::to_value(&product_hello).unwrap();
    assert_eq!(hello_wire["product"], "desktop");
    assert_eq!(
        serde_json::from_value::<ClientFrame>(hello_wire).unwrap(),
        product_hello
    );

    // UpgradeRuntime request & UpgradeRuntimeResult event roundtrip.
    let upgrade_req = ClientFrame::new(
        3,
        ApiRequest::UpgradeRuntime {
            candidate: "/home/user/.rayu/builds/versions/0.70.0/rayu".into(),
        },
    );
    let upgrade_wire = serde_json::to_value(&upgrade_req).unwrap();
    assert_eq!(upgrade_wire["req"], "upgrade_runtime");
    assert_eq!(
        serde_json::from_value::<ClientFrame>(upgrade_wire).unwrap(),
        upgrade_req
    );

    let upgrade_res = ServerFrame::reply(
        3,
        ApiEvent::UpgradeRuntimeResult {
            status: "upgrading".into(),
            message: "reloading to 0.70.0".into(),
            version: Some("0.70.0".into()),
        },
    );
    let upgrade_res_wire = serde_json::to_value(&upgrade_res).unwrap();
    assert_eq!(upgrade_res_wire["ev"], "upgrade_runtime_result");
    assert_eq!(upgrade_res_wire["status"], "upgrading");
    assert_eq!(upgrade_res_wire["version"], "0.70.0");
    assert_eq!(
        serde_json::from_value::<ServerFrame>(upgrade_res_wire).unwrap(),
        upgrade_res
    );

    // PeerUserMessage event roundtrip + legacy compat without product.
    let legacy_peer: ServerFrame = serde_json::from_str(
        r#"{"v":1,"ev":"peer_user_message","session_id":"s1","content":"hello"}"#,
    )
    .unwrap();
    assert_eq!(
        legacy_peer.event,
        ApiEvent::PeerUserMessage {
            session_id: "s1".into(),
            content: "hello".into(),
            product: None,
        }
    );
    let peer_ev = ServerFrame::event(ApiEvent::PeerUserMessage {
        session_id: "s1".into(),
        content: "hello from vscode".into(),
        product: Some("vscode".into()),
    });
    let peer_wire = serde_json::to_value(&peer_ev).unwrap();
    assert_eq!(peer_wire["ev"], "peer_user_message");
    assert_eq!(peer_wire["product"], "vscode");
    assert_eq!(
        serde_json::from_value::<ServerFrame>(peer_wire).unwrap(),
        peer_ev
    );

    // SessionInfo active_products is omitted when empty and preserved when populated.
    let empty_info: SessionInfo = serde_json::from_value(serde_json::json!({
        "session_id": "s1",
        "status": "idle"
    }))
    .unwrap();
    assert!(empty_info.active_products.is_empty());
    let empty_wire = serde_json::to_value(&empty_info).unwrap();
    assert!(empty_wire.get("active_products").is_none());

    let populated_info = SessionInfo {
        active_products: vec!["desktop".into(), "vscode".into()],
        ..empty_info
    };
    let pop_wire = serde_json::to_value(&populated_info).unwrap();
    assert_eq!(
        pop_wire["active_products"],
        serde_json::json!(["desktop", "vscode"])
    );
    assert_eq!(
        serde_json::from_value::<SessionInfo>(pop_wire).unwrap(),
        populated_info
    );
}

#[test]
fn subagent_default_v1_22_capability_and_mixed_version_compat() {
    assert!(API_VERSION_MINOR >= 22);
    assert_eq!(SUBAGENT_DEFAULT_CAPABILITY, "subagent_default_v1");
    // Existing RuntimeCommand variants are reused for /agent, /agents, and /subagent-model.
    assert_eq!(
        serde_json::to_value(RuntimeCommand::Agents).unwrap(),
        serde_json::json!("agents")
    );
    assert_eq!(
        serde_json::to_value(RuntimeCommand::SubagentModel).unwrap(),
        serde_json::json!("subagent_model")
    );
    // Older daemon RuntimeCommandResult without `decision` or `source` deserializes cleanly.
    let older_daemon_frame: ServerFrame = serde_json::from_str(
        r#"{"v":1,"id":7,"ev":"runtime_command_result","session_id":"sess-1","command":"subagent_model","data":{"subagent_model":"legacy-pin"},"message":"Subagent model: legacy-pin"}"#,
    )
    .unwrap();
    match older_daemon_frame.event {
        ApiEvent::RuntimeCommandResult { command, data, .. } => {
            assert_eq!(command, RuntimeCommand::SubagentModel);
            assert_eq!(data["subagent_model"], "legacy-pin");
            assert!(data.get("decision").is_none());
        }
        other => panic!("expected RuntimeCommandResult, got {other:?}"),
    }
}

#[test]
fn project_init_v1_23_capability_and_mixed_version_compat() {
    assert!(API_VERSION_MINOR >= 23);
    assert_eq!(PROJECT_INIT_CAPABILITY, "project_init_v1");
    assert_eq!(
        serde_json::to_value(RuntimeCommand::Init).unwrap(),
        serde_json::json!("init")
    );
    assert_eq!(
        "init".parse::<RuntimeCommand>().unwrap(),
        RuntimeCommand::Init
    );
    let result_frame: ServerFrame = serde_json::from_str(
        r#"{"v":1,"id":23,"ev":"runtime_command_result","session_id":"ses_init","command":"init","data":{"action":"created","deep":true,"path":"RAYU.md"},"message":"Created RAYU.md (deep)"}"#,
    )
    .unwrap();
    match result_frame.event {
        ApiEvent::RuntimeCommandResult { command, data, .. } => {
            assert_eq!(command, RuntimeCommand::Init);
            assert_eq!(data["action"], "created");
            assert_eq!(data["deep"], true);
        }
        other => panic!("expected RuntimeCommandResult, got {other:?}"),
    }
}

#[test]
fn phone_v1_26_wire_shape() {
    const { assert!(API_VERSION_MINOR >= 26) };
    assert_eq!(PHONE_CAPABILITY, "phone_v1");
    let request = ApiRequest::GlobalRuntimeCommand {
        command: RuntimeCommand::Phone,
        args: vec!["confirm".into(), "4821".into(), "default".into()],
    };
    let wire = serde_json::json!({"req": "global_runtime_command", "command": "phone",
        "args": ["confirm", "4821", "default"]});
    assert_eq!(serde_json::to_value(request).unwrap(), wire);
    assert!(RuntimeCommand::Phone.supports_global_scope());

    let wire = serde_json::json!({
        "on": true,
        "name": "Dara's Mac",
        "port": 47820,
        "addresses": ["192.168.0.7", "100.77.1.2"],
        "code": {"link": "rayucode://pair?v=1", "expires_at_ms": 1_798_360_900_000_u64},
        "asking": {"name": "Galaxy S24", "number": "4821", "expires_at_ms": 1_798_360_990_000_u64},
        "phones": [{"key": "k", "name": "Galaxy S24", "may": "default",
            "added_ms": 1_798_350_000_000_u64, "seen_ms": 1_798_360_000_000_u64, "online": true}],
        "problem": "Port 47820 is used by another program.",
    });
    let status: PhoneStatus = serde_json::from_value(wire.clone()).unwrap();
    assert_eq!(serde_json::to_value(&status).unwrap(), wire);
    assert!(!format!("{status:?}").contains("rayucode://"));
    // What is not there is left out, and what is new is ignored.
    let quiet = serde_json::json!({"on": false, "later": {"a": 1}});
    let quiet: PhoneStatus = serde_json::from_value(quiet).unwrap();
    assert_eq!(quiet, PhoneStatus::default());
    let wire =
        serde_json::json!({"on": false, "name": "", "port": 0, "addresses": [], "phones": []});
    assert_eq!(serde_json::to_value(&quiet).unwrap(), wire);
}

#[test]
fn context_usage_v1_25_wire_shape() {
    const { assert!(API_VERSION_MINOR >= 25) };
    assert_eq!(CONTEXT_USAGE_CAPABILITY, "context_usage_v1");
    assert_eq!(
        "autocompact".parse::<RuntimeCommand>().unwrap(),
        RuntimeCommand::Autocompact
    );
    let compact = |instructions: Option<&str>| ApiRequest::Compact {
        session_id: "ses_1".into(),
        instructions: instructions.map(str::to_string),
    };
    for (request, wire) in [
        (
            compact(None),
            serde_json::json!({"req": "compact", "session_id": "ses_1"}),
        ),
        (
            compact(Some("keep the API schema")),
            serde_json::json!({
                "req": "compact", "session_id": "ses_1", "instructions": "keep the API schema",
            }),
        ),
    ] {
        assert_eq!(serde_json::to_value(&request).unwrap(), wire);
        assert_eq!(serde_json::from_value::<ApiRequest>(wire).unwrap(), request);
    }
}

#[test]
fn compaction_outcome_v1_24_wire_shape() {
    assert!(API_VERSION_MINOR >= 24);
    assert_eq!(COMPACTION_OUTCOME_CAPABILITY, "compaction_outcome_v1");
    let ended = ApiEvent::CompactionEnded {
        session_id: "ses_1".into(),
        succeeded: false,
        trigger: "manual".into(),
        pre_tokens: None,
        post_tokens: None,
        message: "Compaction failed.".into(),
    };
    let wire = serde_json::json!({
        "ev": "compaction_ended",
        "session_id": "ses_1",
        "succeeded": false,
        "trigger": "manual",
        "message": "Compaction failed.",
    });
    assert_eq!(serde_json::to_value(&ended).unwrap(), wire);
    assert_eq!(serde_json::from_value::<ApiEvent>(wire).unwrap(), ended);
}
