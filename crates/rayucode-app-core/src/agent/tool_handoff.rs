use super::*;

pub(super) fn foreground_budget() -> Duration {
    Duration::from_millis(crate::config::config().tools.auto_background_timeout_ms)
}

pub(super) fn automatic_handoff_reason(budget: Duration) -> String {
    format!("automatically after {} seconds", budget.as_secs_f64())
}

pub(super) fn auto_background_allowed(name: &str, input: &serde_json::Value) -> bool {
    // Human decisions belong to the live turn that owns the response channel.
    // Explicit `bash` timeouts also signal caller intent to await the command
    // synchronously in the foreground (e.g. build/test runs).
    name != "ask_user"
        && !crate::tool::ask_user_question::is_question(name)
        && !(name == "bg" && input.get("action").and_then(|value| value.as_str()) == Some("wait"))
        && !(name == "bash" && input.get("timeout").is_some_and(|v| !v.is_null()))
}

/// Name a handed-off task after the call's `intent`, so wait rows read
/// "Waiting for Run parser tests" instead of "Waiting for bash".
pub(super) fn handoff_display_name(input: &serde_json::Value) -> Option<String> {
    let intent = input.get("intent")?.as_str()?;
    let intent = intent.split_whitespace().collect::<Vec<_>>().join(" ");
    (!intent.is_empty()).then(|| crate::util::truncate_str(&intent, 28).to_string())
}

/// SDK callbacks and nonstreaming turns use the same policy as TUI turns.
pub(in crate::agent) async fn execute_with_background(
    registry: Registry,
    name: String,
    input: serde_json::Value,
    ctx: ToolContext,
) -> Result<crate::tool::ToolOutput> {
    execute_with_background_budget(registry, name, input, ctx, foreground_budget()).await
}

struct AbortHandleOnDrop {
    handle: Option<tokio::task::AbortHandle>,
}

impl AbortHandleOnDrop {
    fn new(handle: tokio::task::AbortHandle) -> Self {
        Self {
            handle: Some(handle),
        }
    }

    fn disarm(&mut self) {
        self.handle = None;
    }
}

impl Drop for AbortHandleOnDrop {
    fn drop(&mut self) {
        if let Some(handle) = self.handle.take() {
            handle.abort();
        }
    }
}

async fn execute_with_background_budget(
    registry: Registry,
    name: String,
    input: serde_json::Value,
    ctx: ToolContext,
    budget: Duration,
) -> Result<crate::tool::ToolOutput> {
    if crate::telegram_remote::is_remote(&ctx.session_id)
        || crate::tool::ask_user_question::is_question(&name)
    {
        let shutdown = ctx.graceful_shutdown_signal.clone();
        return tokio::select! {
            biased;
            _ = async { if let Some(signal) = shutdown { signal.notified().await } }, if ctx.graceful_shutdown_signal.is_some() => {
                Err(anyhow::anyhow!("Tool call interrupted"))
            }
            result = registry.execute(&name, input, ctx) => result,
        };
    }
    let auto_background = auto_background_allowed(&name, &input);
    let session_id = ctx.session_id.clone();
    let working_dir = ctx.working_dir.clone();
    let shutdown = ctx.graceful_shutdown_signal.clone();
    let has_shutdown = shutdown.is_some();
    let tool_name = name.clone();
    let display_name = handoff_display_name(&input);
    // Capture task-locals BEFORE `spawn_session` (`tokio::spawn` drops task-locals)
    // so SDK NativeToolCall and non-streaming turns enforce session PermissionMode
    // and pass client terminal metadata to lifecycle hooks.
    let perm_conn = crate::tool::permission_gate::current_connection(&session_id);
    let perm_session_id = session_id.clone();
    let terminal_env = crate::hooks::current_client_terminal_env();
    let mut work = crate::runtime_activity::spawn_session(&session_id, async move {
        crate::hooks::with_optional_client_terminal_env(
            terminal_env,
            crate::tool::permission_gate::scope(&perm_session_id, perm_conn, async move {
                registry.execute(&tool_name, input, ctx).await
            }),
        )
        .await
    })
    .ok_or_else(|| anyhow::anyhow!("Session transfer in progress; tool not accepted"))?;
    let mut abort_guard = AbortHandleOnDrop::new(work.abort_handle());
    tokio::select! {
        biased;
        _ = async { if let Some(signal) = shutdown { signal.notified().await } }, if has_shutdown => {
            Err(anyhow::anyhow!("Tool call interrupted"))
        }
        result = &mut work => {
            abort_guard.disarm();
            result.map_err(|e| anyhow::anyhow!("Tool task panicked: {}", e))?
        }
        _ = tokio::time::sleep(budget), if auto_background && !budget.is_zero() => {
            abort_guard.disarm();
            let info = crate::background::global()
                .adopt_with_options(&name, display_name, &session_id, true, false, work)
                .await;
            if let Some(dir) = working_dir.as_ref() {
                let _ = crate::background::global()
                    .set_working_dir(&info.task_id, dir.display().to_string())
                    .await;
            }
            Ok(crate::tool::ToolOutput::new(format!(
                "Tool '{}' was moved to background {} (task_id: {}).\n\n{}",
                name, automatic_handoff_reason(budget), info.task_id, crate::tool::BACKGROUND_WAIT_GUIDANCE
            )))
        }
    }
}

/// Returns true for an automatic handoff, false for a user/reload signal.
pub(super) async fn wait_for_tool_handoff(
    bg: &InterruptSignal,
    shutdown: &InterruptSignal,
    auto_background: bool,
    budget: Duration,
) -> bool {
    tokio::select! {
        biased;
        _ = shutdown.notified() => false,
        _ = bg.notified() => false,
        _ = tokio::time::sleep(budget), if auto_background && !budget.is_zero() => true,
    }
}

#[cfg(test)]
#[path = "turn_streaming_mpsc_handoff_tests.rs"]
mod handoff_tests;

pub(super) fn reload_interrupted_tool_result(tc: &ToolCall, elapsed_secs: f64) -> (String, bool) {
    if tc.name == "selfdev" {
        return ("Reload initiated. Process restarting...".to_string(), false);
    }

    let action = tc
        .input
        .get("action")
        .and_then(|value| value.as_str())
        .unwrap_or("");
    let is_wait_like =
        (tc.name == "bg" && action == "wait") || (tc.name == "swarm" && action == "await_members");

    if is_wait_like {
        let input = serde_json::to_string(&tc.input).unwrap_or_else(|_| "{}".to_string());
        return (
            format!(
                "[Tool '{}' wait interrupted by server reload after {:.1}s. The underlying operation may still be running. Resume the wait by rerunning the same tool call with input: {}]",
                tc.name, elapsed_secs, input
            ),
            false,
        );
    }

    (
        format!(
            "[Tool '{}' interrupted by server reload after {:.1}s]",
            tc.name, elapsed_secs
        ),
        true,
    )
}

/// Called only after automatic continuations have been exhausted.
pub(super) fn incomplete_turn_stop(stop_reason: Option<&str>) -> Option<ServerEvent> {
    let reason = stop_reason?;
    if Agent::should_continue_after_stop_reason(reason)
        || Agent::is_stranded_tool_use_stop(Some(reason))
    {
        Some(ServerEvent::TurnStopped {
            reason: crate::protocol::TurnStopReason::LimitReached,
            message: format!(
                "The provider stopped with {reason} after automatic continuation attempts were exhausted. Output may be incomplete."
            ),
            provider_stop_reason: Some(reason.to_string()),
            notice: None,
        })
    } else {
        None
    }
}
