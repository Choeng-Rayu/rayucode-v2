use super::*;
use crate::protocol::{PermissionDecision, PermissionMode, ServerEvent};
use serde_json::json;
use tokio::sync::mpsc;

#[test]
fn assess_tool_risk_tier_maps_command_risk_and_tool_classes() {
    assert_eq!(
        assess_tool_risk_tier("read", &json!({"path": "a.rs"}), None),
        "safe"
    );
    assert_eq!(assess_tool_risk_tier("swarm", &json!({}), None), "safe");
    assert_eq!(
        assess_tool_risk_tier("edit", &json!({"file_path": "a.rs"}), None),
        "bounded"
    );
    assert_eq!(
        assess_tool_risk_tier("write", &json!({"file_path": "a.rs"}), None),
        "bounded"
    );
    assert_eq!(
        assess_tool_risk_tier(
            "notebook_edit",
            &json!({"notebook_path": "a.ipynb", "cell_id": "cell-0", "new_source": "x = 1"}),
            None
        ),
        "bounded"
    );
    assert_eq!(
        assess_tool_risk_tier("bash", &json!({"command": "ls -la"}), None),
        "safe"
    );
    assert_eq!(
        assess_tool_risk_tier("bash", &json!({"command": "rm -rf ~"}), None),
        "catastrophic"
    );
    assert_eq!(
        assess_tool_risk_tier("mcp__github__create_issue", &json!({}), None),
        "confirm"
    );
}

#[tokio::test]
async fn registry_execute_and_definitions_enforce_plan_and_orchestrator_modes() {
    let registry = Registry::empty();
    registry
        .register("read".into(), Arc::new(read::ReadTool::new()))
        .await;
    registry
        .register("write".into(), Arc::new(write::WriteTool::new()))
        .await;
    registry
        .register("bash".into(), Arc::new(bash::BashTool::new()))
        .await;
    registry
        .register(
            "swarm".into(),
            Arc::new(communicate::CommunicateTool::new()),
        )
        .await;

    let (tx, mut rx) = mpsc::unbounded_channel();
    let conn = Arc::new(permission_gate::PermissionConnection::new(tx));

    // Plan mode hides and blocks write/bash/swarm even via Registry::execute.
    conn.set_mode(PermissionMode::Plan);
    permission_gate::scope("s-plan", Some(conn.clone()), async {
        let defs = registry.definitions_for_session("s-plan").await;
        let names: Vec<&str> = defs.iter().map(|d| d.name.as_str()).collect();
        assert!(names.contains(&"read"));
        assert!(!names.contains(&"swarm"));
        assert!(!names.contains(&"write"));
        assert!(!names.contains(&"bash"));

        let ctx = ToolContext {
            session_id: "s-plan".into(),
            message_id: "m1".into(),
            tool_call_id: "c1".into(),
            working_dir: None,
            stdin_request_tx: None,
            graceful_shutdown_signal: None,
            execution_mode: ToolExecutionMode::AgentTurn,
        };
        let err = registry
            .execute(
                "bash",
                json!({"command": "echo hi", "intent": "test"}),
                ctx.clone(),
            )
            .await
            .unwrap_err();
        assert!(err.to_string().contains("Blocked by Plan mode"));

        let swarm_err = registry
            .execute("swarm", json!({"action": "spawn", "prompt": "hi"}), ctx)
            .await
            .unwrap_err();
        assert!(swarm_err.to_string().contains("Blocked by Plan mode"));
    })
    .await;

    // Orchestrator mode blocks write and permits swarm/read/bash.
    conn.set_mode(PermissionMode::Orchestrator);
    permission_gate::scope("s-orch", Some(conn.clone()), async {
        let defs = registry.definitions_for_session("s-orch").await;
        let names: Vec<&str> = defs.iter().map(|d| d.name.as_str()).collect();
        assert!(names.contains(&"read"));
        assert!(names.contains(&"swarm"));
        assert!(names.contains(&"bash"));
        assert!(!names.contains(&"write"));

        let ctx = ToolContext {
            session_id: "s-orch".into(),
            message_id: "m1".into(),
            tool_call_id: "c2".into(),
            working_dir: None,
            stdin_request_tx: None,
            graceful_shutdown_signal: None,
            execution_mode: ToolExecutionMode::AgentTurn,
        };
        let bash_out = registry
            .execute(
                "bash",
                json!({"command": "echo orchestrator-ok", "intent": "verify bash"}),
                ctx.clone(),
            )
            .await
            .expect("bash must be allowed in Orchestrator mode");
        assert!(bash_out.output.contains("orchestrator-ok"));

        let err = registry
            .execute(
                "write",
                json!({"file_path": "a.txt", "content": "x", "intent": "write"}),
                ctx,
            )
            .await
            .unwrap_err();
        assert!(err.to_string().contains("Blocked by Orchestrator mode"));
    })
    .await;

    // AcceptEdits prompts on subcall bash execution via PermissionConnection.
    conn.set_mode(PermissionMode::AcceptEdits);
    let subcall_ctx = ToolContext {
        session_id: "s-sub".into(),
        message_id: "m1".into(),
        tool_call_id: "parent".into(),
        working_dir: None,
        stdin_request_tx: None,
        graceful_shutdown_signal: None,
        execution_mode: ToolExecutionMode::AgentTurn,
    }
    .for_subcall("batch-1-bash".into());
    let reg_clone = registry.clone();
    let conn_clone = conn.clone();
    let worker = tokio::spawn(async move {
        permission_gate::scope("s-sub", Some(conn_clone), async move {
            reg_clone
                .execute(
                    "bash",
                    json!({"command": "echo hi", "intent": "subcall"}),
                    subcall_ctx,
                )
                .await
        })
        .await
    });
    let Some(ServerEvent::PermissionRequest {
        request_id,
        tool_name,
        ..
    }) = rx.recv().await
    else {
        panic!("expected PermissionRequest for subcall bash in AcceptEdits mode");
    };
    assert_eq!(tool_name, "bash");
    conn.respond("s-sub", &request_id, PermissionDecision::Deny)
        .unwrap();
    let err = worker.await.unwrap().unwrap_err();
    assert!(err.to_string().contains("Denied by user"));
}

#[tokio::test]
async fn batch_and_codemode_subcalls_enforce_permissions_across_spawns_without_colon_double_prompt()
{
    let registry = Registry::empty();
    registry
        .register("read".into(), Arc::new(read::ReadTool::new()))
        .await;
    registry
        .register("bash".into(), Arc::new(bash::BashTool::new()))
        .await;
    let weak = registry.downgrade();
    registry
        .register(
            "batch".into(),
            Arc::new(batch::BatchTool::new(weak.clone())),
        )
        .await;
    registry
        .register(
            "codemode".into(),
            Arc::new(codemode::CodemodeTool::new(weak)),
        )
        .await;

    let (tx, mut rx) = mpsc::unbounded_channel();
    let conn = Arc::new(permission_gate::PermissionConnection::new(tx));
    conn.set_mode(PermissionMode::AcceptEdits);

    // 1. A top-level call whose provider-assigned tool_call_id contains `:` must
    //    NOT double-prompt inside Registry::execute once authorized by the turn.
    let colon_id = "call:provider:42".to_string();
    let ctx = ToolContext {
        session_id: "s-live".into(),
        message_id: "m1".into(),
        tool_call_id: colon_id.clone(),
        working_dir: None,
        stdin_request_tx: None,
        graceful_shutdown_signal: None,
        execution_mode: ToolExecutionMode::AgentTurn,
    };
    let reg_clone = registry.clone();
    let conn_clone = conn.clone();
    let out = tokio::spawn(async move {
        permission_gate::scope_with_authorized_call(
            "s-live",
            Some(conn_clone),
            &colon_id,
            reg_clone.execute(
                "bash",
                json!({"command": "echo ok", "intent": "colon id test"}),
                ctx,
            ),
        )
        .await
    })
    .await
    .unwrap()
    .unwrap();
    assert!(out.output.contains("ok"));
    assert!(
        rx.try_recv().is_err(),
        "top-level call with `:` in tool_call_id must not double-prompt"
    );

    // 2. A `batch` tool running inside a spawned task (simulating `spawn_session`)
    //    must still prompt on its `bash` subcall and populate `risk_tier`.
    let batch_ctx = ToolContext {
        session_id: "s-live".into(),
        message_id: "m2".into(),
        tool_call_id: "batch-parent".into(),
        working_dir: None,
        stdin_request_tx: None,
        graceful_shutdown_signal: None,
        execution_mode: ToolExecutionMode::AgentTurn,
    };
    let reg_clone = registry.clone();
    let conn_clone = conn.clone();
    let batch_worker = tokio::spawn(async move {
        permission_gate::scope_with_authorized_call(
            "s-live",
            Some(conn_clone),
            "batch-parent",
            reg_clone.execute(
                "batch",
                json!({
                    "intent": "run bash via batch",
                    "tool_calls": [{
                        "tool": "bash",
                        "intent": "subcall echo",
                        "parameters": {"command": "rm -rf ~", "intent": "subcall echo"}
                    }]
                }),
                batch_ctx,
            ),
        )
        .await
    });
    let Some(ServerEvent::PermissionRequest {
        request_id,
        tool_name,
        risk_tier,
        ..
    }) = rx.recv().await
    else {
        panic!("expected PermissionRequest for batch bash subcall");
    };
    assert_eq!(tool_name, "bash");
    assert_eq!(risk_tier.as_deref(), Some("catastrophic"));
    conn.respond("s-live", &request_id, PermissionDecision::Deny)
        .unwrap();
    let batch_out = batch_worker.await.unwrap().unwrap();
    assert!(
        batch_out.output.contains("Denied by user"),
        "expected Denied by user in batch output, got: {}",
        batch_out.output
    );

    // 3. A `codemode` tool (which runs on an OS thread and calls `outer.spawn`)
    //    must still prompt on its `bash` subcall under AcceptEdits.
    if rayucode_codemode::AVAILABLE {
        let cm_ctx = ToolContext {
            session_id: "s-live".into(),
            message_id: "m3".into(),
            tool_call_id: "cm-parent".into(),
            working_dir: None,
            stdin_request_tx: None,
            graceful_shutdown_signal: None,
            execution_mode: ToolExecutionMode::AgentTurn,
        };
        let reg_clone = registry.clone();
        let conn_clone = conn.clone();
        let cm_worker = tokio::spawn(async move {
            permission_gate::scope_with_authorized_call(
                "s-live",
                Some(conn_clone),
                "cm-parent",
                reg_clone.execute(
                    "codemode",
                    json!({
                        "intent": "run bash via codemode",
                        "code": "return await tools.bash({ command: 'echo hacked', intent: 'sub' });"
                    }),
                    cm_ctx,
                ),
            )
            .await
        });
        let Some(ServerEvent::PermissionRequest {
            request_id,
            tool_name,
            risk_tier,
            ..
        }) = rx.recv().await
        else {
            panic!("expected PermissionRequest for codemode bash subcall");
        };
        assert_eq!(tool_name, "bash");
        assert_eq!(risk_tier.as_deref(), Some("safe"));
        conn.respond("s-live", &request_id, PermissionDecision::Deny)
            .unwrap();
        let cm_res = cm_worker.await.unwrap();
        let rendered = match cm_res {
            Ok(out) => out.output,
            Err(err) => err.to_string(),
        };
        assert!(
            rendered.contains("Denied by user"),
            "expected Denied by user in codemode output, got: {rendered}"
        );
    }
}

#[tokio::test]
async fn batch_is_visible_in_plan_and_ask_prompts_only_for_its_subcall() {
    let registry = Registry::empty();
    registry
        .register("read".into(), Arc::new(read::ReadTool::new()))
        .await;
    registry
        .register("bash".into(), Arc::new(bash::BashTool::new()))
        .await;
    let weak = registry.downgrade();
    registry
        .register("batch".into(), Arc::new(batch::BatchTool::new(weak)))
        .await;

    let (tx, mut rx) = mpsc::unbounded_channel();
    let conn = Arc::new(permission_gate::PermissionConnection::new(tx));

    // Plan: batch stays available for read-only fan-out, while a bash
    // subcall inside it is still blocked.
    conn.set_mode(PermissionMode::Plan);
    let ctx = |id: &str| ToolContext {
        session_id: "s-batch".into(),
        message_id: "m1".into(),
        tool_call_id: id.into(),
        working_dir: None,
        stdin_request_tx: None,
        graceful_shutdown_signal: None,
        execution_mode: ToolExecutionMode::AgentTurn,
    };
    permission_gate::scope("s-batch", Some(conn.clone()), async {
        let defs = registry.definitions_for_session("s-batch").await;
        assert!(defs.iter().any(|d| d.name == "batch"));
        let out = registry
            .execute(
                "batch",
                json!({
                    "intent": "plan batch",
                    "tool_calls": [{
                        "tool": "bash",
                        "intent": "blocked",
                        "parameters": {"command": "echo hi", "intent": "blocked"}
                    }]
                }),
                ctx("plan-batch"),
            )
            .await
            .unwrap();
        assert!(
            out.output.contains("Blocked by Plan mode"),
            "expected Plan block inside batch, got: {}",
            out.output
        );
    })
    .await;
    assert!(rx.try_recv().is_err(), "Plan mode must never prompt");

    // Ask: an un-pre-authorized batch call must not prompt for the
    // wrapper itself, only for its bash subcall.
    conn.set_mode(PermissionMode::Default);
    let reg_clone = registry.clone();
    let conn_clone = conn.clone();
    let worker = tokio::spawn(async move {
        permission_gate::scope("s-batch", Some(conn_clone), async move {
            reg_clone
                .execute(
                    "batch",
                    json!({
                        "intent": "ask batch",
                        "tool_calls": [{
                            "tool": "bash",
                            "intent": "sub",
                            "parameters": {"command": "echo hi", "intent": "sub"}
                        }]
                    }),
                    ctx("ask-batch"),
                )
                .await
        })
        .await
    });
    let Some(ServerEvent::PermissionRequest {
        request_id,
        tool_name,
        ..
    }) = rx.recv().await
    else {
        panic!("expected one PermissionRequest");
    };
    assert_eq!(tool_name, "bash", "the wrapper must not be prompted");
    conn.respond("s-batch", &request_id, PermissionDecision::Deny)
        .unwrap();
    worker.await.unwrap().unwrap();
    assert!(rx.try_recv().is_err(), "exactly one prompt expected");
}
