use super::*;

impl Agent {
    /// Run turns until no more tool calls
    /// Maximum number of context-limit compaction retries before giving up.
    pub(super) const MAX_CONTEXT_LIMIT_RETRIES: u32 = 5;
    pub(super) const MAX_INCOMPLETE_CONTINUATION_ATTEMPTS: u32 = 3;
    /// Retries allowed when the provider returns an empty response right after
    /// tool results. This is a transient provider hiccup, not a signal that the
    /// task is finished, so a single retry is too few: one empty response
    /// observed once in 43 turns silently ended a 20-hour benchmark run with the
    /// task half-done. The counter is per turn-loop, so a genuinely finished
    /// agent still exits promptly.
    pub(crate) const MAX_EMPTY_POST_TOOL_CONTINUATION_ATTEMPTS: u32 = 5;
    pub(super) const SEQUENTIAL_TOOL_ROUNDS_BEFORE_BATCH_NUDGE: u32 = 3;
    pub(super) const BATCH_NUDGE: &str = "<system-reminder>Several tool calls have been made one at a time. If the next independent operations can run concurrently, emit them together in one response or use the batch tool instead of making more sequential calls. Keep sequential calls when one result is required to decide the next operation.</system-reminder>";
    pub(super) const TOOL_CALLS_BEFORE_TODO_NUDGE: usize = 20;
    pub(super) const TODO_NUDGE: &str = "<system-reminder>Many tool calls have been made but this session has no todos. Use the todo tool to plan and track this task, e.g. {\"phases\":[{\"phase\":1,\"lanes\":[{\"lane\":\"main\",\"items\":[{\"name\":\"...\",\"status\":\"pending\",\"priority\":\"high\",\"confidence\":\"plausible\"}]}]}]}.</system-reminder>";
    pub(super) const REPEATED_FAILURE_THRESHOLD: u32 = 3;
    pub(super) const REPEATED_FAILURE_NUDGE: &str = "<system-reminder>The exact same tool call has failed 3 times in a row. Stop retrying it verbatim. Inspect the error output and relevant files or state, diagnose the root cause, and try a different approach.</system-reminder>";
    pub(super) const MAX_PARALLEL_READ_WAVE: usize = 8;

    pub(super) fn should_inject_todo_nudge(
        todo_nudge_sent: bool,
        turn_tool_calls: usize,
        todo_tool_available: bool,
        todos_empty: bool,
    ) -> bool {
        !todo_nudge_sent
            && turn_tool_calls > Self::TOOL_CALLS_BEFORE_TODO_NUDGE
            && todo_tool_available
            && todos_empty
    }

    pub(super) fn update_sequential_tool_rounds(
        current: u32,
        tool_count: usize,
        used_batch: bool,
    ) -> u32 {
        if tool_count == 1 && !used_batch {
            current.saturating_add(1)
        } else {
            0
        }
    }

    pub(super) fn should_inject_batch_nudge(pending: bool, batch_available: bool) -> bool {
        pending && batch_available
    }

    /// Strict whitelist of side-effect-free read/search tools that can safely
    /// run concurrently in a parallel wave within a single assistant turn.
    pub(super) fn is_parallel_safe_read_only_tool(name: &str) -> bool {
        let unqualified = name.strip_prefix("functions.").unwrap_or(name);
        let canonical = crate::tool::Registry::resolve_tool_name(unqualified);
        matches!(
            canonical,
            "read"
                | "read_file"
                | "agentgrep"
                | "glob"
                | "grep"
                | "search_files"
                | "ls"
                | "list_files"
                | "webfetch"
                | "websearch"
                | "session_search"
                | "conversation_search"
                | "rayu_docs"
                | "codesearch"
        )
    }
}

/// Detects repeated identical failing tool calls so the turn loop can break
/// stuck retry cycles with a targeted diagnostic `<system-reminder>`.
#[derive(Default)]
pub(super) struct RepeatedFailureTracker {
    last_signature: Option<String>,
    consecutive: u32,
}

impl RepeatedFailureTracker {
    pub(super) fn record_failure(&mut self, name: &str, input: &serde_json::Value) -> bool {
        let sig = format!("{name}:{input}");
        if self.last_signature.as_deref() == Some(sig.as_str()) {
            self.consecutive = self.consecutive.saturating_add(1);
        } else {
            self.last_signature = Some(sig);
            self.consecutive = 1;
        }
        self.consecutive >= Agent::REPEATED_FAILURE_THRESHOLD
    }

    pub(super) fn record_success(&mut self) {
        self.last_signature = None;
        self.consecutive = 0;
    }

    pub(super) fn reset(&mut self) {
        self.last_signature = None;
        self.consecutive = 0;
    }
}

impl Agent {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn assemble_turn_request_suffix(
        &mut self,
        messages: &[Message],
        memory_pending: Option<&crate::memory::PendingMemory>,
        tools: &[ToolDefinition],
        event_tx: &mpsc::UnboundedSender<ServerEvent>,
        batch_nudge_pending: &mut bool,
        sequential_single_tool_rounds: &mut u32,
        todo_nudge_sent: &mut bool,
        turn_tool_calls: usize,
        stuck_loop_nudge_pending: &mut bool,
        repeated_failures: &mut RepeatedFailureTracker,
    ) -> (Vec<Message>, Vec<Message>, Vec<Message>) {
        let mut cache_signature_messages = if crate::config::config().features.message_timestamps {
            Message::with_timestamps(messages)
        } else {
            messages.to_vec()
        };
        let mut ephemeral_signature_messages = Vec::new();
        let mut messages_with_memory: Vec<Message> = messages.to_vec();
        if let Some(memory) = memory_pending {
            let memory_count = memory.count.max(1);
            let computed_age_ms = memory.computed_at.elapsed().as_millis() as u64;
            crate::memory::record_injected_prompt(&memory.prompt, memory_count, computed_age_ms);
            self.record_memory_injection_in_session(memory);
            if let Err(err) = event_tx.send(ServerEvent::MemoryInjected {
                count: memory_count,
                prompt: memory.prompt.clone(),
                display_prompt: memory.display_prompt.clone(),
                prompt_chars: memory.prompt.chars().count(),
                computed_age_ms,
            }) {
                logging::debug(&format!("MemoryInjected event receiver closed: {err}"));
            }
            let (memory_msg, persisted) = self.prepare_memory_injection_message(memory);
            if !persisted {
                ephemeral_signature_messages.push(memory_msg.clone());
            } else {
                cache_signature_messages.push(memory_msg.clone());
            }
            messages_with_memory.push(memory_msg);
        }
        if Self::should_inject_batch_nudge(
            *batch_nudge_pending,
            tools.iter().any(|tool| tool.name == "batch"),
        ) {
            let nudge = Message::user(Self::BATCH_NUDGE);
            ephemeral_signature_messages.push(nudge.clone());
            messages_with_memory.push(nudge);
            *batch_nudge_pending = false;
            *sequential_single_tool_rounds = 0;
        }
        if Self::should_inject_todo_nudge(
            *todo_nudge_sent,
            turn_tool_calls,
            tools.iter().any(|tool| tool.name == "todo"),
            crate::todo::load_todos(&self.session.id)
                .map(|t| t.is_empty())
                .unwrap_or(false),
        ) {
            let nudge = Message::user(Self::TODO_NUDGE);
            ephemeral_signature_messages.push(nudge.clone());
            messages_with_memory.push(nudge);
            *todo_nudge_sent = true;
        }
        if *stuck_loop_nudge_pending {
            let nudge = Message::user(Self::REPEATED_FAILURE_NUDGE);
            ephemeral_signature_messages.push(nudge.clone());
            messages_with_memory.push(nudge);
            *stuck_loop_nudge_pending = false;
            repeated_failures.reset();
        }
        (
            cache_signature_messages,
            ephemeral_signature_messages,
            messages_with_memory,
        )
    }
}
