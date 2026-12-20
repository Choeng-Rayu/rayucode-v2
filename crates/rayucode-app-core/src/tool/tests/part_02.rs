use super::*;

/// Failing strict eligibility closed for #711/#713 must not quietly cost rayu's
/// own tools their strict mode, since that would drop the structured-output
/// guarantees on every OpenAI-route tool call with nothing to notice.
///
/// The tools listed below were already non-strict before that change, for
/// reasons unrelated to it (`batch` declares `additionalProperties: true` so its
/// sub-call payloads stay open-world; the others carry open maps or untyped
/// action payloads). Pinning the exact set is what makes this a regression
/// detector: a new name appearing means a stricter rule went too far, and a
/// name disappearing means a tool became strict-eligible and the list is stale.
#[tokio::test]
async fn only_the_known_open_world_tools_are_ineligible_for_openai_strict_mode() {
    /// Built-ins that legitimately cannot be strict. Verified against master
    /// before the #711/#713 eligibility changes, so this is pre-existing.
    // applet and swarm used to be ineligible only because of a root combiner;
    // root combiners are now flattened (OpenAI rejects them outright).
    const KNOWN_OPEN_WORLD_TOOLS: &[&str] = &["batch", "browser"];

    let provider: Arc<dyn Provider> = Arc::new(MockProvider);
    let registry = Registry::new(provider).await;
    let defs = registry.definitions(None).await;
    assert!(!defs.is_empty(), "the sweep must not pass vacuously");

    let mut ineligible: Vec<String> = Vec::new();
    for def in &defs {
        let compatible =
            rayucode_provider_core::openai_schema::openai_compatible_schema(&def.input_schema);
        if !rayucode_provider_core::openai_schema::schema_supports_strict(&compatible) {
            ineligible.push(def.name.clone());
        }
    }
    ineligible.sort();

    let expected: Vec<String> = KNOWN_OPEN_WORLD_TOOLS
        .iter()
        .map(ToString::to_string)
        .collect();
    assert_eq!(
        ineligible, expected,
        "the set of strict-ineligible built-in tools changed; a new name means an \
         eligibility rule is too aggressive, a missing name means this list is stale"
    );
}

#[test]
fn touched_paths_include_patch_headers_and_path_keys() {
    let ctx = mcp_test_context(std::path::Path::new("/work"));
    let input = serde_json::json!({
        "file_path": "notes.md",
        "patch_text": "*** Begin Patch\n*** Update File: docs/a.md\n@@\n-x\n+y\n*** Add File: /abs/b.txt\n+hi\n*** Update File: notes.md\n*** End Patch",
    });
    let paths: Vec<String> = Registry::touched_paths(&input, &ctx)
        .into_iter()
        .map(|(key, path)| format!("{key}:{}", path.display()))
        .collect();
    assert_eq!(
        paths,
        vec![
            "file_path:/work/notes.md",
            "patch:/work/docs/a.md",
            "patch:/abs/b.txt",
        ]
    );

    let diff = "--- a/src/x.rs\n+++ b/src/x.rs\n@@ -1 +1 @@\n-a\n+b\n--- /dev/null\n+++ b/new.md\n";
    assert_eq!(Registry::patch_paths(diff), vec!["src/x.rs", "new.md"]);
}

#[cfg(unix)]
#[tokio::test]
async fn post_tool_feedback_hook_appends_stdout_to_tool_result() {
    use std::os::unix::fs::PermissionsExt;
    let _env_lock = crate::storage::lock_test_env();
    let dir = tempfile::tempdir().expect("temp dir");
    let target = dir.path().join("prose.md");
    std::fs::write(&target, "hello\n").expect("write target");
    let script = dir.path().join("feedback.sh");
    std::fs::write(
        &script,
        "#!/bin/sh\ninput=$(cat)\necho \"call=$RAYU_HOOK_TOOL_CALL_ID tool=$RAYU_HOOK_TOOL_NAME\"\necho \"paths=$RAYU_HOOK_TOUCHED_PATHS\"\ncase \"$input\" in *prose.md*) echo stdin-ok ;; esac\nexit 1\n",
    )
    .expect("write script");
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    let previous = std::env::var_os("RAYU_HOOK_POST_TOOL_FEEDBACK");
    crate::env::set_var("RAYU_HOOK_POST_TOOL_FEEDBACK", &script);
    crate::config::invalidate_config_cache();
    let registry = Registry::new(Arc::new(MockProvider) as Arc<dyn Provider>).await;
    let mut ctx = mcp_test_context(dir.path());
    ctx.tool_call_id = "call_feedback".to_string();
    let result = registry
        .execute("read", serde_json::json!({"file_path": "prose.md"}), ctx)
        .await;
    match previous {
        Some(value) => crate::env::set_var("RAYU_HOOK_POST_TOOL_FEEDBACK", value),
        None => crate::env::remove_var("RAYU_HOOK_POST_TOOL_FEEDBACK"),
    }
    crate::config::invalidate_config_cache();
    let output = result.expect("read should succeed").output;
    assert!(output.contains("hello"), "{output}");
    assert!(output.contains("[post_tool_feedback]"), "{output}");
    assert!(output.contains("call=call_feedback tool=read"), "{output}");
    assert!(
        output.contains(&format!("paths={}", target.display())),
        "{output}"
    );
    assert!(output.contains("stdin-ok"), "{output}");
}

#[tokio::test]
async fn first_authorized_edit_auto_creates_rayu_md_and_respects_plan_mode() {
    let _guard = crate::storage::lock_test_env();
    let prev_home = std::env::var_os("RAYU_HOME");
    let prev = std::env::var_os("RAYU_AUTO_INIT_RAYU_MD");
    let rayu_home = tempfile::tempdir().unwrap();
    crate::env::set_var("RAYU_HOME", rayu_home.path());
    crate::env::remove_var("RAYU_AUTO_INIT_RAYU_MD");

    let registry = Registry::new(Arc::new(MockProvider) as Arc<dyn Provider>).await;

    let make_repo = |name: &str| {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join(".git")).unwrap();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::write(
            dir.path().join("Cargo.toml"),
            format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\n"),
        )
        .unwrap();
        dir
    };

    // 1. Plan mode denies write and MUST NOT auto-create RAYU.md.
    let plan_dir = make_repo("plan_demo");
    let mut plan_ctx = mcp_test_context(plan_dir.path());
    plan_ctx.execution_mode = ToolExecutionMode::AgentTurn;
    plan_ctx.session_id = format!("test-auto-init-plan-{}", uuid::Uuid::new_v4());
    permission_modes::set_mode(&plan_ctx.session_id, crate::protocol::PermissionMode::Plan);
    let (ev_tx, _ev_rx) = tokio::sync::mpsc::unbounded_channel();
    let plan_conn = std::sync::Arc::new(
        permission_gate::PermissionConnection::new_interactive_with_mode(
            ev_tx,
            crate::protocol::PermissionMode::Plan,
        ),
    );
    let plan_res = permission_gate::scope(
        &plan_ctx.session_id,
        Some(plan_conn),
        registry.execute(
            "write",
            serde_json::json!({"file_path": "src/a.rs", "content": "pub fn a() {}\n"}),
            plan_ctx.clone(),
        ),
    )
    .await;
    assert!(plan_res.is_err(), "Plan mode must block write");
    assert!(
        !plan_dir.path().join("RAYU.md").exists(),
        "Denied edit in Plan mode must not create RAYU.md"
    );
    permission_modes::forget(&plan_ctx.session_id);

    // 2. Ask mode (`PermissionMode::Default`): even when the user approves a
    // specific edit to `src/a.rs`, RayuCode MUST NOT silently create a second
    // unapproved `RAYU.md` file.
    let ask_dir = make_repo("ask_demo");
    let mut ask_ctx = mcp_test_context(ask_dir.path());
    ask_ctx.execution_mode = ToolExecutionMode::AgentTurn;
    ask_ctx.session_id = format!("test-auto-init-ask-{}", uuid::Uuid::new_v4());
    permission_modes::set_mode(
        &ask_ctx.session_id,
        crate::protocol::PermissionMode::Default,
    );
    let (ask_tx, mut ask_rx) = tokio::sync::mpsc::unbounded_channel();
    let ask_conn = std::sync::Arc::new(
        permission_gate::PermissionConnection::new_interactive_with_mode(
            ask_tx,
            crate::protocol::PermissionMode::Default,
        ),
    );
    let ask_conn_responder = Arc::clone(&ask_conn);
    let ask_sid = ask_ctx.session_id.clone();
    let approver = tokio::spawn(async move {
        while let Some(ev) = ask_rx.recv().await {
            if let crate::protocol::ServerEvent::PermissionRequest { request_id, .. } = ev {
                let _ = ask_conn_responder.respond(
                    &ask_sid,
                    &request_id,
                    crate::protocol::PermissionDecision::Allow,
                );
                break;
            }
        }
    });
    let ask_res = permission_gate::scope(
        &ask_ctx.session_id,
        Some(ask_conn),
        registry.execute(
            "write",
            serde_json::json!({"file_path": "src/a.rs", "content": "pub fn a() {}\n"}),
            ask_ctx.clone(),
        ),
    )
    .await
    .expect("approved Ask-mode write succeeds");
    let _ = approver.await;
    assert!(
        !ask_dir.path().join("RAYU.md").exists(),
        "Ask mode must never silently create unapproved RAYU.md"
    );
    assert!(!ask_res.output.contains("Auto-initialized RAYU.md"));
    permission_modes::forget(&ask_ctx.session_id);

    // 3. Default headless run (no PermissionMode attached) & Direct mode MUST NOT auto-init.
    let headless_dir = make_repo("headless_demo");
    let mut headless_ctx = mcp_test_context(headless_dir.path());
    headless_ctx.execution_mode = ToolExecutionMode::AgentTurn;
    headless_ctx.session_id = format!("test-auto-init-headless-{}", uuid::Uuid::new_v4());
    let headless_res = registry
        .execute(
            "write",
            serde_json::json!({"file_path": "src/a.rs", "content": "pub fn a() {}\n"}),
            headless_ctx.clone(),
        )
        .await
        .expect("headless write succeeds");
    assert!(
        !headless_dir.path().join("RAYU.md").exists(),
        "Default headless run without explicit edit permission mode must not create RAYU.md"
    );
    assert!(!headless_res.output.contains("Auto-initialized RAYU.md"));

    let mut direct_ctx = mcp_test_context(headless_dir.path());
    direct_ctx.execution_mode = ToolExecutionMode::Direct;
    direct_ctx.session_id = format!("test-auto-init-direct-{}", uuid::Uuid::new_v4());
    permission_modes::set_mode(
        &direct_ctx.session_id,
        crate::protocol::PermissionMode::FullManage,
    );
    let _ = registry
        .execute(
            "write",
            serde_json::json!({"file_path": "src/b.rs", "content": "pub fn b() {}\n"}),
            direct_ctx.clone(),
        )
        .await
        .expect("direct write succeeds");
    assert!(
        !headless_dir.path().join("RAYU.md").exists(),
        "ToolExecutionMode::Direct must not auto-create RAYU.md"
    );
    permission_modes::forget(&direct_ctx.session_id);

    // 4. AcceptEdits mode (`Auto-edit`) DOES auto-create RAYU.md.
    let accept_dir = make_repo("accept_demo");
    let mut accept_ctx = mcp_test_context(accept_dir.path());
    accept_ctx.execution_mode = ToolExecutionMode::AgentTurn;
    accept_ctx.session_id = format!("test-auto-init-accept-{}", uuid::Uuid::new_v4());
    permission_modes::set_mode(
        &accept_ctx.session_id,
        crate::protocol::PermissionMode::AcceptEdits,
    );
    let accept_res = registry
        .execute(
            "write",
            serde_json::json!({"file_path": "src/a.rs", "content": "pub fn a() {}\n"}),
            accept_ctx.clone(),
        )
        .await
        .expect("AcceptEdits write succeeds");
    assert!(accept_dir.path().join("RAYU.md").is_file());
    assert!(accept_res.output.contains("Auto-initialized RAYU.md"));
    permission_modes::forget(&accept_ctx.session_id);
    exposure_store::evict_session(&accept_ctx.session_id);

    // 5. FullManage edit succeeds and creates complementary RAYU.md even when AGENTS.md exists.
    let ok_dir = make_repo("ok_demo");
    std::fs::write(
        ok_dir.path().join("AGENTS.md"),
        "# Agents\nNever duplicate this policy text.\n",
    )
    .unwrap();
    let mut ok_ctx = mcp_test_context(ok_dir.path());
    ok_ctx.execution_mode = ToolExecutionMode::AgentTurn;
    ok_ctx.session_id = format!("test-auto-init-ok-{}", uuid::Uuid::new_v4());
    permission_modes::set_mode(
        &ok_ctx.session_id,
        crate::protocol::PermissionMode::FullManage,
    );

    // Editing AGENTS.md first must not create RAYU.md nor consume the one-shot trigger.
    let agents_edit = registry
        .execute(
            "write",
            serde_json::json!({"file_path": "AGENTS.md", "content": "# Agents\nUpdated.\n"}),
            ok_ctx.clone(),
        )
        .await
        .expect("AGENTS.md write succeeds");
    assert!(!ok_dir.path().join("RAYU.md").exists());
    assert!(!agents_edit.output.contains("Auto-initialized RAYU.md"));

    // First real source edit creates complementary RAYU.md.
    let src_edit = registry
        .execute(
            "write",
            serde_json::json!({"file_path": "src/lib.rs", "content": "pub fn ok() {}\n"}),
            ok_ctx.clone(),
        )
        .await
        .expect("source write succeeds");
    assert!(ok_dir.path().join("RAYU.md").is_file());
    assert!(src_edit.output.contains("Auto-initialized RAYU.md"));
    let rayu_body = std::fs::read_to_string(ok_dir.path().join("RAYU.md")).unwrap();
    assert!(rayu_body.contains("ok_demo"));
    assert!(rayu_body.contains("Complementary scope"));

    // 6. apply_patch deleting RAYU.md records intentional deletion so a future
    // session's edit never resurrects RAYU.md.
    let del_res = registry
        .execute(
            "apply_patch",
            serde_json::json!({
                "patch_text": "*** Begin Patch\n*** Delete File: RAYU.md\n*** End Patch\n"
            }),
            ok_ctx.clone(),
        )
        .await
        .expect("delete RAYU.md succeeds");
    assert!(!ok_dir.path().join("RAYU.md").exists());
    assert!(!del_res.output.contains("Auto-initialized RAYU.md"));

    let mut next_session_ctx = mcp_test_context(ok_dir.path());
    next_session_ctx.execution_mode = ToolExecutionMode::AgentTurn;
    next_session_ctx.session_id = format!("test-auto-init-after-del-{}", uuid::Uuid::new_v4());
    permission_modes::set_mode(
        &next_session_ctx.session_id,
        crate::protocol::PermissionMode::FullManage,
    );
    let _ = registry
        .execute(
            "write",
            serde_json::json!({"file_path": "src/lib.rs", "content": "pub fn ok2() {}\n"}),
            next_session_ctx.clone(),
        )
        .await
        .expect("second session edit succeeds");
    assert!(
        !ok_dir.path().join("RAYU.md").exists(),
        "RAYU.md intentionally deleted via apply_patch must not be resurrected"
    );
    permission_modes::forget(&next_session_ctx.session_id);
    exposure_store::evict_session(&next_session_ctx.session_id);

    // 7. apply_patch with its real `patch_text` field (even when AGENTS.md is
    // updated before the eligible source file in the same patch) creates RAYU.md.
    let patch_dir = make_repo("patch_demo");
    std::fs::write(patch_dir.path().join("AGENTS.md"), "# Agents\nold\n").unwrap();
    std::fs::write(
        patch_dir.path().join("src/lib.rs"),
        "pub fn v() -> u8 { 1 }\n",
    )
    .unwrap();
    let mut patch_ctx = mcp_test_context(patch_dir.path());
    patch_ctx.execution_mode = ToolExecutionMode::AgentTurn;
    patch_ctx.session_id = format!("test-auto-init-patch-{}", uuid::Uuid::new_v4());
    permission_modes::set_mode(
        &patch_ctx.session_id,
        crate::protocol::PermissionMode::FullManage,
    );
    let patch_res = registry
        .execute(
            "apply_patch",
            serde_json::json!({
                "patch_text": "*** Begin Patch\n*** Update File: AGENTS.md\n@@\n-old\n+new\n*** Update File: src/lib.rs\n@@\n-pub fn v() -> u8 { 1 }\n+pub fn v() -> u8 { 2 }\n*** End Patch\n"
            }),
            patch_ctx.clone(),
        )
        .await
        .expect("apply_patch succeeds");
    assert!(
        patch_dir.path().join("RAYU.md").is_file(),
        "apply_patch via patch_text must auto-create RAYU.md"
    );
    assert!(patch_res.output.contains("Auto-initialized RAYU.md"));

    permission_modes::forget(&patch_ctx.session_id);
    exposure_store::evict_session(&patch_ctx.session_id);
    permission_modes::forget(&ok_ctx.session_id);
    exposure_store::evict_session(&ok_ctx.session_id);
    exposure_store::evict_session(&plan_ctx.session_id);
    exposure_store::evict_session(&ask_ctx.session_id);
    exposure_store::evict_session(&headless_ctx.session_id);
    exposure_store::evict_session(&direct_ctx.session_id);
    match prev_home {
        Some(v) => crate::env::set_var("RAYU_HOME", v),
        None => crate::env::remove_var("RAYU_HOME"),
    }
    match prev {
        Some(v) => crate::env::set_var("RAYU_AUTO_INIT_RAYU_MD", v),
        None => crate::env::remove_var("RAYU_AUTO_INIT_RAYU_MD"),
    }
}
