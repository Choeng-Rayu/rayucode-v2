use super::*;
use serde_json::json;

#[test]
fn tool_classification_covers_all_four_classes() {
    for name in [
        "read",
        "read_file",
        "glob",
        "grep",
        "search_files",
        "ls",
        "list_files",
        "read_excel",
        "browser_snapshot",
        "list_templates",
        "memory",
        "todo",
        "todo_write",
        "codesearch",
        "session_search",
        "conversation_search",
    ] {
        assert_eq!(
            classify_tool(name),
            ToolPermissionClass::ReadOnly,
            "expected ReadOnly for {name}"
        );
    }

    for name in [
        "edit",
        "write",
        "patch",
        "apply_patch",
        "notebook_edit",
        "NotebookEdit",
        "write_excel",
        "create_powerpoint",
        "save_template",
    ] {
        assert_eq!(
            classify_tool(name),
            ToolPermissionClass::Edit,
            "expected Edit for {name}"
        );
    }

    for name in ["skill_manage", "mcp_search", "integration_tools"] {
        assert_eq!(
            classify_tool(name),
            ToolPermissionClass::ReadOnly,
            "expected ReadOnly for {name}"
        );
    }

    for name in [
        "subagent",
        "swarm",
        "task",
        "plan",
        "plan_status",
        "ask_user_question",
        "batch",
        "codemode",
        "bg",
    ] {
        assert_eq!(
            classify_tool(name),
            ToolPermissionClass::Coordinate,
            "expected Coordinate for {name}"
        );
    }

    for name in [
        "bash",
        "shell",
        "run_command",
        "browser_navigate",
        "browser_click",
        "browser_type",
        "mcp__github__create_issue",
        "mcp_call",
        "mcp",
        "schedule",
    ] {
        assert_eq!(
            classify_tool(name),
            ToolPermissionClass::Command,
            "expected Command for {name}"
        );
    }
}

#[tokio::test]
async fn plan_mode_hides_and_blocks_edit_and_command_tools() {
    let (tx, _rx) = mpsc::unbounded_channel();
    let conn = Arc::new(PermissionConnection::new(tx));
    conn.set_mode(PermissionMode::Plan);

    assert!(!is_tool_hidden_for_mode(PermissionMode::Plan, "read"));
    assert!(!is_tool_hidden_for_mode(PermissionMode::Plan, "read_excel"));
    assert!(!is_tool_hidden_for_mode(
        PermissionMode::Plan,
        "exit_plan_mode"
    ));
    assert!(is_tool_hidden_for_mode(PermissionMode::Plan, "swarm"));
    assert!(is_tool_hidden_for_mode(PermissionMode::Plan, "subagent"));
    assert!(is_tool_hidden_for_mode(PermissionMode::Plan, "task"));
    assert!(is_tool_hidden_for_mode(PermissionMode::Plan, "edit"));
    assert!(is_tool_hidden_for_mode(PermissionMode::Plan, "write"));
    assert!(is_tool_hidden_for_mode(PermissionMode::Plan, "write_excel"));
    assert!(is_tool_hidden_for_mode(
        PermissionMode::Plan,
        "create_powerpoint"
    ));
    assert!(is_tool_hidden_for_mode(PermissionMode::Plan, "bash"));
    assert!(is_tool_hidden_for_mode(
        PermissionMode::Plan,
        "browser_navigate"
    ));

    scope("s1", Some(conn.clone()), async {
        assert!(
            authorize("s1", "read", &json!({"path": "a.rs"}))
                .await
                .is_ok()
        );
        assert!(
            authorize("s1", "read_excel", &json!({"file_path": "a.xlsx"}))
                .await
                .is_ok()
        );
        assert!(
            authorize("s1", "exit_plan_mode", &json!({"plan": "steps"}))
                .await
                .is_ok()
        );
        for blocked in [
            "edit",
            "write",
            "bash",
            "write_excel",
            "create_powerpoint",
            "swarm",
            "subagent",
            "task",
        ] {
            let err = authorize("s1", blocked, &json!({})).await.unwrap_err();
            assert!(
                err.to_string().contains("Blocked by Plan mode (read-only)"),
                "unexpected error for {blocked}: {err}"
            );
        }
    })
    .await;
}

#[tokio::test]
async fn orchestrator_mode_hides_direct_edits_and_allows_coordination_and_bash() {
    let (tx, mut rx) = mpsc::unbounded_channel();
    let conn = Arc::new(PermissionConnection::new(tx));
    conn.set_mode(PermissionMode::Orchestrator);

    for visible in [
        "read",
        "swarm",
        "subagent",
        "task",
        "bash",
        "shell",
        "shell_exec",
        "run_command",
        "Bash",
        "functions.bash",
        "functions.shell_exec",
    ] {
        assert!(
            !is_tool_hidden_for_mode(PermissionMode::Orchestrator, visible),
            "expected {visible} to be visible in Orchestrator mode"
        );
    }
    for hidden in [
        "edit",
        "write",
        "apply_patch",
        "notebook_edit",
        "browser",
        "browser_click",
        "open",
        "mcp",
        "mcp__github__create_issue",
    ] {
        assert!(
            is_tool_hidden_for_mode(PermissionMode::Orchestrator, hidden),
            "expected {hidden} to remain hidden in Orchestrator mode"
        );
    }

    scope("s1", Some(conn.clone()), async {
        assert!(authorize("s1", "read", &json!({})).await.is_ok());
        assert!(authorize("s1", "swarm", &json!({})).await.is_ok());
        assert!(authorize("s1", "subagent", &json!({})).await.is_ok());
        for allowed_shell in [
            "bash",
            "shell",
            "shell_exec",
            "run_command",
            "Bash",
            "functions.bash",
        ] {
            assert!(
                authorize("s1", allowed_shell, &json!({"command": "echo ok"}))
                    .await
                    .is_ok(),
                "expected {allowed_shell} to be allowed in Orchestrator mode"
            );
        }
        for blocked in ["edit", "write", "apply_patch", "browser_click", "mcp"] {
            let err = authorize("s1", blocked, &json!({})).await.unwrap_err();
            assert!(
                err.to_string().contains("Blocked by Orchestrator mode"),
                "unexpected error for {blocked}: {err}"
            );
        }
    })
    .await;
    assert!(
        rx.try_recv().is_err(),
        "Orchestrator mode must not emit interactive prompts for allowed bash calls"
    );

    let mut local_tools = vec![
        ToolDefinition::new("read", "read", json!({})),
        ToolDefinition::new("edit", "edit", json!({})),
        ToolDefinition::new("write", "write", json!({})),
        ToolDefinition::new("bash", "bash", json!({})),
        ToolDefinition::new("browser", "browser", json!({})),
        ToolDefinition::new("swarm", "swarm", json!({})),
    ];
    prepare_local_tools_for_mode(PermissionMode::Orchestrator, &mut local_tools);
    let local_names: Vec<&str> = local_tools.iter().map(|t| t.name.as_str()).collect();
    assert!(local_names.contains(&"read"));
    assert!(local_names.contains(&"bash"));
    assert!(local_names.contains(&"swarm"));
    assert!(!local_names.contains(&"edit"));
    assert!(!local_names.contains(&"write"));
    assert!(!local_names.contains(&"browser"));
}

#[tokio::test]
async fn ask_mode_emits_permission_request_and_remembers_allow_always() {
    let (tx, mut rx) = mpsc::unbounded_channel();
    let conn = Arc::new(PermissionConnection::new(tx));
    assert_eq!(conn.mode(), PermissionMode::Default);

    // ReadOnly & Coordinate run immediately without prompting.
    scope("s1", Some(conn.clone()), async {
        authorize("s1", "read", &json!({"path": "Cargo.toml"}))
            .await
            .unwrap();
        authorize("s1", "swarm", &json!({})).await.unwrap();
    })
    .await;
    assert!(rx.try_recv().is_err());

    // Edit prompts and succeeds on Allow (does not cache).
    let worker = {
        let conn = conn.clone();
        tokio::spawn(async move {
            scope("s1", Some(conn), async {
                authorize("s1", "edit", &json!({"file_path": "src/lib.rs"})).await
            })
            .await
        })
    };
    let Some(ServerEvent::PermissionRequest {
        session_id,
        request_id,
        tool_name,
        ..
    }) = rx.recv().await
    else {
        panic!("expected PermissionRequest for edit");
    };
    assert_eq!(session_id, "s1");
    assert_eq!(tool_name, "edit");
    conn.respond("s1", &request_id, PermissionDecision::Allow)
        .unwrap();
    worker.await.unwrap().unwrap();

    // Second Edit prompts again, AllowAlways caches it for the session.
    let worker2 = {
        let conn = conn.clone();
        tokio::spawn(async move {
            scope("s1", Some(conn), async {
                authorize("s1", "edit", &json!({"file_path": "src/main.rs"})).await
            })
            .await
        })
    };
    let Some(ServerEvent::PermissionRequest { request_id, .. }) = rx.recv().await else {
        panic!("expected second PermissionRequest for edit");
    };
    conn.respond("s1", &request_id, PermissionDecision::AllowAlways)
        .unwrap();
    worker2.await.unwrap().unwrap();

    // Third Edit succeeds immediately with zero prompts on s1.
    scope("s1", Some(conn.clone()), async {
        authorize("s1", "edit", &json!({"file_path": "src/other.rs"})).await
    })
    .await
    .unwrap();
    assert!(rx.try_recv().is_err());

    // AllowAlways on s1 does not leak to a different session s2.
    let other_session_worker = {
        let conn = conn.clone();
        tokio::spawn(async move {
            scope("s2", Some(conn), async {
                authorize("s2", "edit", &json!({"file_path": "src/s2.rs"})).await
            })
            .await
        })
    };
    let Some(ServerEvent::PermissionRequest {
        session_id: s2_id,
        request_id: s2_req_id,
        ..
    }) = rx.recv().await
    else {
        panic!("expected PermissionRequest for edit on session s2");
    };
    assert_eq!(s2_id, "s2");
    conn.respond("s2", &s2_req_id, PermissionDecision::Allow)
        .unwrap();
    other_session_worker.await.unwrap().unwrap();

    // Deny returns an error and does not cache.
    let worker3 = {
        let conn = conn.clone();
        tokio::spawn(async move {
            scope("s1", Some(conn), async {
                authorize("s1", "bash", &json!({"command": "rm -rf /tmp/foo"})).await
            })
            .await
        })
    };
    let Some(ServerEvent::PermissionRequest { request_id, .. }) = rx.recv().await else {
        panic!("expected PermissionRequest for bash");
    };
    conn.respond("s1", &request_id, PermissionDecision::Deny)
        .unwrap();
    let err = worker3.await.unwrap().unwrap_err();
    assert!(err.to_string().contains("Denied by user"));
}

#[tokio::test]
async fn accept_edits_auto_allows_writes_but_prompts_for_bash() {
    let (tx, mut rx) = mpsc::unbounded_channel();
    let conn = Arc::new(PermissionConnection::new(tx));
    conn.set_mode(PermissionMode::AcceptEdits);

    // Edit tools run without prompting.
    scope("s1", Some(conn.clone()), async {
        authorize("s1", "write", &json!({"file_path": "a.txt"}))
            .await
            .unwrap();
        authorize("s1", "edit", &json!({"file_path": "a.txt"}))
            .await
            .unwrap();
        authorize("s1", "write_excel", &json!({"file_path": "a.xlsx"}))
            .await
            .unwrap();
        authorize("s1", "create_powerpoint", &json!({"title": "Deck"}))
            .await
            .unwrap();
    })
    .await;
    assert!(rx.try_recv().is_err());

    // Bash prompts for approval.
    let worker = {
        let conn = conn.clone();
        tokio::spawn(async move {
            scope("s1", Some(conn), async {
                authorize("s1", "bash", &json!({"command": "cargo test"})).await
            })
            .await
        })
    };
    let Some(ServerEvent::PermissionRequest {
        request_id,
        tool_name,
        description,
        ..
    }) = rx.recv().await
    else {
        panic!("expected PermissionRequest for bash in accept_edits mode");
    };
    assert_eq!(tool_name, "bash");
    assert!(description.contains("cargo test"));
    conn.respond("s1", &request_id, PermissionDecision::Allow)
        .unwrap();
    worker.await.unwrap().unwrap();
}

#[tokio::test]
async fn full_manage_auto_allows_all_non_interactive_tools() {
    let (tx, mut rx) = mpsc::unbounded_channel();
    let conn = Arc::new(PermissionConnection::new(tx));
    conn.set_mode(PermissionMode::FullManage);

    scope("s1", Some(conn.clone()), async {
        for tool in [
            "read",
            "edit",
            "write",
            "bash",
            "write_excel",
            "create_powerpoint",
            "browser_navigate",
            "swarm",
        ] {
            authorize("s1", tool, &json!({})).await.unwrap();
        }
    })
    .await;
    assert!(rx.try_recv().is_err());
}

#[tokio::test]
async fn disconnect_denies_pending_permission_without_hang() {
    const SESSION_ID: &str = "s1-disconnect-attention";
    let (tx, mut rx) = mpsc::unbounded_channel();
    let conn = Arc::new(PermissionConnection::new(tx));

    let worker = {
        let conn = conn.clone();
        tokio::spawn(async move {
            scope(SESSION_ID, Some(conn), async {
                authorize(SESSION_ID, "bash", &json!({"command": "echo hi"})).await
            })
            .await
        })
    };

    let Some(ServerEvent::PermissionRequest { request_id, .. }) = rx.recv().await else {
        panic!("expected PermissionRequest");
    };
    let attention = crate::server::attention_registry::primary_for_session(SESSION_ID)
        .expect("permission prompt must register attention");
    assert_eq!(
        attention.kind,
        crate::protocol::AgentAttentionKind::Permission
    );
    assert_eq!(attention.request_id.as_deref(), Some(request_id.as_str()));
    conn.close();

    let result = tokio::time::timeout(std::time::Duration::from_secs(2), worker)
        .await
        .expect("disconnect must unblock pending permission without hanging")
        .unwrap();
    assert!(result.unwrap_err().to_string().contains("Denied by user"));
    assert!(
        crate::server::attention_registry::primary_for_session(SESSION_ID).is_none(),
        "disconnect must clear permission attention via RAII drop"
    );
    assert!(
        conn.respond(SESSION_ID, &request_id, PermissionDecision::Allow)
            .is_err()
    );
}

#[tokio::test]
async fn non_interactive_client_stays_non_blocking_while_enforcing_plan_mode() {
    let (tx, mut rx) = mpsc::unbounded_channel();
    let conn = Arc::new(PermissionConnection::new_non_interactive(tx));

    // Legacy client never blocks by default.
    scope("s1", Some(conn.clone()), async {
        authorize("s1", "edit", &json!({})).await.unwrap();
        authorize("s1", "bash", &json!({})).await.unwrap();
    })
    .await;
    assert!(rx.try_recv().is_err());

    // Switching to Plan still blocks Edit & Command without hanging.
    conn.set_mode(PermissionMode::Plan);
    scope("s1", Some(conn.clone()), async {
        assert!(authorize("s1", "read", &json!({})).await.is_ok());
        assert!(authorize("s1", "edit", &json!({})).await.is_err());
        assert!(authorize("s1", "bash", &json!({})).await.is_err());
    })
    .await;
    assert!(rx.try_recv().is_err());
}

fn sid(prefix: &str) -> String {
    crate::id::new_id(prefix)
}

#[tokio::test]
async fn session_mode_set_by_one_client_applies_to_another() {
    let session = sid("gate-shared");
    let (tx_a, _rx_a) = mpsc::unbounded_channel();
    let (tx_b, _rx_b) = mpsc::unbounded_channel();
    let desktop = Arc::new(PermissionConnection::new(tx_a));
    let vscode = Arc::new(PermissionConnection::new(tx_b));

    assert!(apply_mode_change(&desktop, &session, PermissionMode::Plan));
    scope(&session, Some(vscode.clone()), async {
        let err = authorize(&session, "write", &json!({})).await.unwrap_err();
        assert!(err.to_string().contains("Blocked by Plan mode"));
    })
    .await;

    // A legacy TUI socket keeps its own mode and is not restricted.
    let (tx_c, _rx_c) = mpsc::unbounded_channel();
    let tui = Arc::new(PermissionConnection::new_non_interactive(tx_c));
    assert!(!apply_mode_change(
        &tui,
        &session,
        PermissionMode::FullManage
    ));
    assert_eq!(
        super::super::permission_modes::mode(&session),
        Some(PermissionMode::Plan)
    );
    scope(&session, Some(tui), async {
        authorize(&session, "write", &json!({})).await.unwrap();
    })
    .await;
}

#[tokio::test]
async fn plan_coordinator_worker_is_blocked_without_a_client() {
    let coordinator = sid("gate-plan-coord");
    let worker = sid("gate-plan-worker");
    super::super::permission_modes::set_mode(&coordinator, PermissionMode::Plan);
    super::super::permission_modes::inherit_for_worker(&coordinator, &worker);

    scope_detached(&worker, async {
        let err = validate_mode_allows(&worker, "write").unwrap_err();
        assert!(err.to_string().contains("Blocked by Plan mode"));
        assert!(authorize(&worker, "read", &json!({})).await.is_ok());
    })
    .await;
}

#[tokio::test]
async fn orchestrator_worker_can_edit_without_prompting() {
    let coordinator = sid("gate-orch-coord");
    let worker = sid("gate-orch-worker");
    super::super::permission_modes::set_mode(&coordinator, PermissionMode::Orchestrator);
    super::super::permission_modes::inherit_for_worker(&coordinator, &worker);

    scope_detached(&worker, async {
        authorize(&worker, "write", &json!({})).await.unwrap();
        authorize(&worker, "bash", &json!({"command": "ls"}))
            .await
            .unwrap();
    })
    .await;
}

#[tokio::test]
async fn ask_worker_routes_approval_to_coordinator_client() {
    let coordinator = sid("gate-ask-coord");
    let worker = sid("session_otter");
    super::super::permission_modes::set_mode(&coordinator, PermissionMode::Default);
    super::super::permission_modes::inherit_for_worker(&coordinator, &worker);

    // Nobody attached yet: fail closed instead of running unreviewed.
    let denied = scope_detached(&worker, async {
        authorize(&worker, "bash", &json!({"command": "ls"})).await
    })
    .await
    .unwrap_err();
    assert!(
        denied.to_string().contains("no attached client"),
        "{denied}"
    );

    let (tx, mut rx) = mpsc::unbounded_channel();
    let desktop = Arc::new(PermissionConnection::new(tx));
    super::super::permission_modes::register_prompter(&coordinator, &desktop);

    let worker_for_task = worker.clone();
    let pending = tokio::spawn(async move {
        scope_detached(&worker_for_task, async {
            authorize(&worker_for_task, "bash", &json!({"command": "cargo test"})).await
        })
        .await
    });
    let Some(ServerEvent::PermissionRequest {
        session_id,
        request_id,
        description,
        origin_session_id,
        ..
    }) = rx.recv().await
    else {
        panic!("expected routed PermissionRequest");
    };
    assert_eq!(session_id, coordinator, "prompt shows on the coordinator");
    assert!(description.starts_with("Worker "), "{description}");
    assert_eq!(origin_session_id.as_deref(), Some(worker.as_str()));
    let waits = crate::wait_registry::current(&worker);
    assert!(
        waits.is_some(),
        "it waits, the watchdog must not call it stuck"
    );
    desktop
        .respond(&coordinator, &request_id, PermissionDecision::Allow)
        .unwrap();
    pending.await.unwrap().unwrap();
    assert!(crate::wait_registry::current(&worker).is_none());
}

#[tokio::test]
async fn observed_default_mode_detached_turn_fails_closed_without_client() {
    let session = sid("gate-observed-default");
    super::super::permission_modes::observe_effective_mode(&session, PermissionMode::Default);

    let err = scope_detached(&session, async {
        authorize(&session, "bash", &json!({"command": "echo hi"})).await
    })
    .await
    .unwrap_err();
    assert!(
        err.to_string().contains("no attached client"),
        "observed Default mode must not fail open in detached turns: {err}"
    );
}

#[tokio::test]
async fn plan_mode_notice_records_entry_for_the_exit_notice() {
    let session = sid("gate-plan-notice");
    let (tx, _rx) = mpsc::unbounded_channel();
    let conn = Arc::new(PermissionConnection::new(tx));
    conn.set_mode(PermissionMode::Plan);

    scope(&session, Some(conn.clone()), async {
        assert!(
            take_mode_notice(&session).is_none(),
            "Plan guidance belongs in the provider request"
        );
        assert!(take_mode_notice(&session).is_none());

        conn.set_mode(PermissionMode::Default);
        let notice = take_mode_notice(&session).expect("leaving Plan emits an exit notice");
        assert!(notice.contains("Permission mode is now Ask"));
        assert!(take_mode_notice(&session).is_none());
    })
    .await;
}

#[tokio::test]
async fn orchestrator_mode_notice_records_entry_for_exit_and_blocks_point_to_swarm_spawn() {
    let session = sid("gate-orch-notice");
    let (tx, _rx) = mpsc::unbounded_channel();
    let conn = Arc::new(PermissionConnection::new(tx));
    conn.set_mode(PermissionMode::Orchestrator);

    scope(&session, Some(conn.clone()), async {
        assert!(
            take_mode_notice(&session).is_none(),
            "Orchestrator guidance belongs in the provider system prompt"
        );
        let err = authorize(&session, "edit", &json!({})).await.unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("Blocked by Orchestrator mode"), "{msg}");
        assert!(msg.contains("swarm") && msg.contains("spawn"), "{msg}");

        conn.set_mode(PermissionMode::FullManage);
        let notice = take_mode_notice(&session).expect("leaving Orchestrator emits an exit notice");
        assert!(notice.contains("Permission mode is now Full Manage"));
        assert!(take_mode_notice(&session).is_none());
    })
    .await;
}

#[tokio::test]
async fn configure_interactive_honors_optional_default_mode_and_tool_transition_emits_event() {
    let session = sid("gate-cli-default-and-transition");
    let (tx, mut rx) = mpsc::unbounded_channel();
    let conn = Arc::new(PermissionConnection::new_non_interactive(tx));
    conn.configure_interactive(true, Some(PermissionMode::FullManage));
    assert_eq!(conn.mode_for(&session), PermissionMode::FullManage);

    // Omitting default_mode still defaults interactive connections to Default (Ask).
    let (tx2, _rx2) = mpsc::unbounded_channel();
    let desktop_conn = Arc::new(PermissionConnection::new_non_interactive(tx2));
    desktop_conn.configure_interactive(true, None);
    assert_eq!(desktop_conn.mode_for(&session), PermissionMode::Default);

    // Verify transition_mode_from_tool updates mode, invalidates tools, emits event, and runs hook.
    let hook_seen = Arc::new(Mutex::new(None::<(String, PermissionMode)>));
    let hook_seen_clone = Arc::clone(&hook_seen);
    conn.set_mode_transition_hook(Arc::new(move |sid, mode| {
        let hook_seen = Arc::clone(&hook_seen_clone);
        Box::pin(async move {
            *hook_seen.lock().unwrap() = Some((sid, mode));
        })
    }));

    conn.set_mode(PermissionMode::Plan);
    let _ = take_tools_invalidated(&session);

    scope(&session, Some(conn.clone()), async {
        transition_mode_from_tool(&session, PermissionMode::Orchestrator)
            .await
            .unwrap();
        assert_eq!(current_mode(&session), Some(PermissionMode::Orchestrator));
        assert!(take_tools_invalidated(&session));
    })
    .await;

    let event = rx.try_recv().expect("expected PermissionModeChanged event");
    assert!(matches!(
        event,
        ServerEvent::PermissionModeChanged {
            session_id,
            mode: PermissionMode::Orchestrator,
        } if session_id == session
    ));
    assert_eq!(
        *hook_seen.lock().unwrap(),
        Some((session, PermissionMode::Orchestrator))
    );
}

#[test]
fn fork_for_new_session_resets_mode_to_connection_default_without_leaking_prior_session() {
    let session_a = sid("gate-fork-session-a");
    let session_b = sid("gate-fork-session-b");
    let (tx_a, _rx_a) = mpsc::unbounded_channel();
    let conn_a = PermissionConnection::new_non_interactive(tx_a);
    conn_a.configure_interactive(true, Some(PermissionMode::FullManage));
    conn_a.set_mode(PermissionMode::Plan);
    assert_eq!(conn_a.mode_for(&session_a), PermissionMode::Plan);

    let (tx_b, _rx_b) = mpsc::unbounded_channel();
    let conn_b = conn_a.fork_for_new_session(tx_b);
    assert_eq!(
        conn_b.mode_for(&session_b),
        PermissionMode::FullManage,
        "forked CLI connection must reset to its FullManage default instead of leaking Session A's Plan mode"
    );

    let (tx_c, _rx_c) = mpsc::unbounded_channel();
    let desktop_conn = PermissionConnection::new_non_interactive(tx_c);
    desktop_conn.configure_interactive(true, None);
    desktop_conn.set_mode(PermissionMode::Orchestrator);
    let (tx_d, _rx_d) = mpsc::unbounded_channel();
    let desktop_fork = desktop_conn.fork_for_new_session(tx_d);
    assert_eq!(
        desktop_fork.mode_for(&sid("gate-fork-desktop-b")),
        PermissionMode::Default,
        "forked desktop connection must reset to Default instead of leaking Orchestrator mode"
    );
}
