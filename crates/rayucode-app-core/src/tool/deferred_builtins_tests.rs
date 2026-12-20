use super::*;
use crate::message::{Message, StreamEvent};
use crate::provider::{EventStream, Provider};
use crate::tool::Registry;
use async_trait::async_trait;
use serde_json::json;
use std::collections::HashSet;
use std::sync::Arc;

struct DummyProvider;

#[async_trait]
impl Provider for DummyProvider {
    async fn complete(
        &self,
        _messages: &[Message],
        _tools: &[ToolDefinition],
        _system: &str,
        _resume_session_id: Option<&str>,
    ) -> anyhow::Result<EventStream> {
        let s = futures::stream::iter(Vec::<anyhow::Result<StreamEvent>>::new());
        Ok(Box::pin(s))
    }

    fn name(&self) -> &str {
        "dummy"
    }

    fn model(&self) -> String {
        "dummy-model".to_string()
    }

    fn set_model(&self, _model: &str) -> anyhow::Result<()> {
        Ok(())
    }

    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(Self)
    }
}

fn test_ctx(session_id: &str) -> ToolContext {
    ToolContext {
        session_id: session_id.to_string(),
        message_id: "msg-1".to_string(),
        tool_call_id: "call-1".to_string(),
        working_dir: None,
        stdin_request_tx: None,
        graceful_shutdown_signal: None,
        execution_mode: crate::tool::ToolExecutionMode::AgentTurn,
    }
}

#[tokio::test]
async fn disabled_mode_strips_tool_search_and_keeps_all_builtins_eager() {
    let registry = Registry::new(Arc::new(DummyProvider)).await;
    let mut defs = registry.definitions(None).await;
    let total_before = defs.len();
    assert!(defs.iter().any(|d| d.name == TOOL_SEARCH_NAME));
    assert!(defs.iter().any(|d| d.name == "browser"));
    assert!(defs.iter().any(|d| d.name == "gmail"));

    apply_deferred_builtin_exposure(&mut defs, false, false, None, None);

    assert!(!defs.iter().any(|d| d.name == TOOL_SEARCH_NAME));
    assert_eq!(defs.len(), total_before - 1);
    assert!(defs.iter().all(|d| !d.defer_loading));
}

#[tokio::test]
async fn enabled_non_native_mode_keeps_core_coding_eager_and_slashes_schema_tokens() {
    let registry = Registry::new(Arc::new(DummyProvider)).await;
    let full = registry.definitions(None).await;
    let mut eager_baseline = full.clone();
    apply_deferred_builtin_exposure(&mut eager_baseline, false, false, None, None);

    let mut deferred = full;
    apply_deferred_builtin_exposure(&mut deferred, true, false, None, None);

    let full_tokens =
        rayucode_message_types::ToolDefinition::aggregate_prompt_token_estimate(&eager_baseline);
    let deferred_tokens =
        rayucode_message_types::ToolDefinition::aggregate_prompt_token_estimate(&deferred);

    assert!(
        deferred_tokens < full_tokens / 2,
        "expected deferred built-ins ({deferred_tokens} tok) to cut >50% vs eager ({full_tokens} tok)"
    );
    for core in [
        "read",
        "edit",
        "apply_patch",
        "write",
        "agentgrep",
        "bash",
        "batch",
        "memory",
        "tool_search",
    ] {
        assert!(
            deferred.iter().any(|d| d.name == core && !d.defer_loading),
            "missing eager core tool {core}"
        );
    }
    for specialized in [
        "browser",
        "gmail",
        "calendar",
        "session_search",
        "todo",
        "swarm",
        "notebook_edit",
    ] {
        assert!(
            !deferred.iter().any(|d| d.name == specialized),
            "specialized tool {specialized} should be withheld on non-native providers"
        );
    }
}

#[tokio::test]
async fn enabled_native_mode_marks_specialized_tools_defer_loading() {
    let registry = Registry::new(Arc::new(DummyProvider)).await;
    let mut defs = registry.definitions(None).await;
    apply_deferred_builtin_exposure(&mut defs, true, true, None, None);

    assert!(defs.iter().any(|d| d.name == "read" && !d.defer_loading));
    assert!(
        defs.iter()
            .any(|d| d.name == TOOL_SEARCH_NAME && !d.defer_loading)
    );
    assert!(defs.iter().any(|d| d.name == "browser" && d.defer_loading));
    assert!(defs.iter().any(|d| d.name == "gmail" && d.defer_loading));
    assert!(defs.iter().any(|d| d.name == "todo" && d.defer_loading));
}

#[tokio::test]
async fn explicit_allowlist_stays_eager_and_never_leaves_zero_eager_tools() {
    let registry = Registry::new(Arc::new(DummyProvider)).await;
    let mut defs = registry.definitions(None).await;
    let allowed: HashSet<String> = ["read", "browser", "tool_search"]
        .into_iter()
        .map(String::from)
        .collect();
    apply_deferred_builtin_exposure(&mut defs, true, false, Some(&allowed), None);
    assert!(defs.iter().any(|d| d.name == "browser"));
    assert!(defs.iter().any(|d| d.name == "read"));

    // If only tool_search + non-core tools were left without any eager non-search tool,
    // keep definitions intact rather than sending only tool_search.
    let mut non_core_only: Vec<ToolDefinition> = registry
        .definitions(None)
        .await
        .into_iter()
        .filter(|d| d.name == TOOL_SEARCH_NAME || d.name == "browser")
        .collect();
    apply_deferred_builtin_exposure(&mut non_core_only, true, false, None, None);
    assert!(non_core_only.iter().any(|d| d.name == "browser"));
    assert!(!non_core_only.iter().any(|d| d.name == TOOL_SEARCH_NAME));
}

#[tokio::test]
async fn tool_search_discovers_inspects_calls_and_enforces_policies_and_permissions() {
    let registry = Registry::new(Arc::new(DummyProvider)).await;
    let session_id = "test-deferred-tool-search";
    let disabled: HashSet<String> = ["gmail".to_string()].into_iter().collect();
    let _policy_guard = crate::tool::register_session_tool_policy(session_id, None, disabled);

    let tool = ToolSearchTool::new(registry.downgrade());

    // 1. Search hides disabled tools (`gmail`) and finds enabled specialized tools (`todo`).
    let gmail_out = tool
        .execute(
            json!({"action": "search", "query": "gmail"}),
            test_ctx(session_id),
        )
        .await
        .expect("search should succeed");
    assert!(
        !gmail_out.output.contains("\"gmail\""),
        "disabled tool must not appear in search results"
    );

    let todo_out = tool
        .execute(
            json!({"action": "search", "query": "todo"}),
            test_ctx(session_id),
        )
        .await
        .expect("search for todo should succeed");
    assert!(todo_out.output.contains("\"todo\""));
    assert!(todo_out.output.contains("input_schema"));
    assert!(
        todo_out
            .metadata
            .as_ref()
            .and_then(|m| m.get("tool_references"))
            .and_then(|v| v.as_array())
            .is_some_and(|arr| arr.iter().any(|name| name == "todo")),
        "search should attach native tool_references for matching deferred tools"
    );

    // 2. Inspect returns full schema for requested deferred tool names.
    let inspect_out = tool
        .execute(
            json!({"action": "inspect", "names": ["calendar", "gmail"]}),
            test_ctx(session_id),
        )
        .await
        .expect("inspect should succeed");
    let parsed: Value = serde_json::from_str(&inspect_out.output).expect("valid json");
    assert_eq!(parsed["tools"].as_array().unwrap().len(), 1);
    assert_eq!(parsed["tools"][0]["name"], "calendar");
    assert_eq!(parsed["not_found"], json!(["gmail"]));

    // 3. Call rejects self-recursion and enforces disabled_tools policy.
    let self_err = tool
        .execute(
            json!({"action": "call", "name": "tool_search", "arguments": {"action": "search"}}),
            test_ctx(session_id),
        )
        .await
        .expect_err("self-recursion must be rejected");
    assert!(self_err.to_string().contains("recursively"));

    let disabled_err = tool
        .execute(
            json!({"action": "call", "name": "gmail", "arguments": {}}),
            test_ctx(session_id),
        )
        .await
        .expect_err("disabled tool call must be rejected");
    assert!(disabled_err.to_string().contains("disabled"));

    // 4. Call executes authorized deferred tool (`conversation_search`) cleanly.
    let call_out = tool
        .execute(
            json!({
                "action": "call",
                "name": "conversation_search",
                "arguments": {"query": "anything"}
            }),
            test_ctx(session_id),
        )
        .await
        .expect("authorized deferred tool call should succeed");
    assert!(!call_out.output.is_empty());

    // 5. Permission mode (`Plan`) is enforced on deferred calls (`notebook_edit` denied).
    let plan_err = crate::tool::permission_gate::scope_detached_with_mode(
        session_id,
        Some(crate::protocol::PermissionMode::Plan),
        tool.execute(
            json!({
                "action": "call",
                "name": "notebook_edit",
                "arguments": {"notebook_path": "demo.ipynb", "cell_index": 0, "new_source": "x"}
            }),
            test_ctx(session_id),
        ),
    )
    .await
    .expect_err("Plan mode must block edit deferred tools called through tool_search");
    assert!(
        plan_err.to_string().to_ascii_lowercase().contains("plan")
            || plan_err
                .to_string()
                .to_ascii_lowercase()
                .contains("permission")
            || plan_err
                .to_string()
                .to_ascii_lowercase()
                .contains("blocked")
            || plan_err
                .to_string()
                .to_ascii_lowercase()
                .contains("not allowed"),
        "unexpected plan denial error: {plan_err}"
    );
}

#[tokio::test]
async fn coding_profile_with_deferred_builtins_allows_tool_search_and_slashes_tokens() {
    let registry = Registry::new(Arc::new(DummyProvider)).await;
    let coding_eager_cfg = crate::config::ToolConfig {
        profile: "coding".to_string(),
        deferred_builtins: false,
        ..Default::default()
    };
    let coding_def_cfg = crate::config::ToolConfig {
        profile: "coding".to_string(),
        deferred_builtins: true,
        ..Default::default()
    };

    let eager_allowed = coding_eager_cfg.allowed_tools();
    assert!(
        !eager_allowed
            .as_ref()
            .is_some_and(|s| s.contains(TOOL_SEARCH_NAME)),
        "coding profile without deferred_builtins must not add tool_search"
    );
    let def_allowed = coding_def_cfg.allowed_tools();
    assert!(
        def_allowed
            .as_ref()
            .is_some_and(|s| s.contains(TOOL_SEARCH_NAME)),
        "coding profile with deferred_builtins=true must allow tool_search"
    );

    let mut eager_defs = registry.definitions(eager_allowed.as_ref()).await;
    apply_deferred_builtin_exposure(&mut eager_defs, false, false, None, None);

    let mut deferred_defs = registry.definitions(def_allowed.as_ref()).await;
    apply_deferred_builtin_exposure(&mut deferred_defs, true, false, None, None);

    let eager_tok =
        rayucode_message_types::ToolDefinition::aggregate_prompt_token_estimate(&eager_defs);
    let deferred_tok =
        rayucode_message_types::ToolDefinition::aggregate_prompt_token_estimate(&deferred_defs);
    assert!(
        deferred_tok < eager_tok / 2,
        "expected coding+deferred ({deferred_tok} tok) to save >50% vs coding+eager ({eager_tok} tok)"
    );
    assert!(deferred_defs.iter().any(|d| d.name == TOOL_SEARCH_NAME));
    assert!(!deferred_defs.iter().any(|d| d.name == "todo"));
    assert!(!deferred_defs.iter().any(|d| d.name == "swarm"));

    // Inside coding profile, tool_search finds allowed coding deferred tools (`todo`)
    // while still refusing non-coding tools (`gmail`, `browser`).
    let session_id = "test-coding-profile-deferred";
    let _guard = crate::tool::register_session_tool_policy(session_id, def_allowed, HashSet::new());
    let tool = ToolSearchTool::new(registry.downgrade());
    let todo_out = tool
        .execute(
            json!({"action": "search", "query": "todo"}),
            test_ctx(session_id),
        )
        .await
        .expect("search todo under coding profile");
    assert!(todo_out.output.contains("\"todo\""));
    let browser_out = tool
        .execute(
            json!({"action": "search", "query": "browser"}),
            test_ctx(session_id),
        )
        .await
        .expect("search browser under coding profile");
    assert!(!browser_out.output.contains("\"browser\""));
}
