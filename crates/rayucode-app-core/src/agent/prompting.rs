use super::Agent;
use crate::logging;
use crate::message::{Message, ToolDefinition};
use crate::prompt::SplitSystemPrompt;
use crate::protocol::PermissionMode;
use crate::tool::permission_gate;

const PLAN_MODE_PROMPT: &str = include_str!("plan_mode_prompt.md");
const ORCHESTRATOR_MODE_PROMPT: &str = include_str!("orchestrator_mode_prompt.md");
const ORCHESTRATOR_TURN_REINFORCEMENT: &str = "<system-reminder>\nOrchestrator Mode is active: delegate workspace edits, active skills, and multi-file work to swarm workers via `swarm` (`action: \"spawn\"`). `bash` is enabled on the main agent for direct shell commands and verification, not for bypassing file-edit delegation. Do not return manual DIY steps to the user.\n</system-reminder>";

/// Apply permission-mode instructions (Plan / Orchestrator / Ask / Auto-edit /
/// Full Manage) to a `SplitSystemPrompt`, keeping static and dynamic segments
/// cache-stable. Shared by daemon `Agent` turns and local CLI turns.
pub fn apply_permission_mode_to_split_prompt(mode: PermissionMode, prompt: &mut SplitSystemPrompt) {
    let mut system = match mode {
        PermissionMode::Plan => PLAN_MODE_PROMPT.trim().to_owned(),
        PermissionMode::Orchestrator => ORCHESTRATOR_MODE_PROMPT.trim().to_owned(),
        other => format!(
            "## Active permission mode\n\nThe engine reports {} for this request. Follow the current mode and tool permissions.",
            permission_gate::mode_label(other),
        ),
    };
    if !prompt.static_part.is_empty() {
        system.push_str("\n\n");
        system.push_str(&prompt.static_part);
    }
    prompt.static_part = system;
    if mode == PermissionMode::Orchestrator {
        if !prompt.dynamic_part.is_empty() {
            prompt.dynamic_part.push_str("\n\n");
        }
        prompt
            .dynamic_part
            .push_str(ORCHESTRATOR_TURN_REINFORCEMENT);
    }
}

impl Agent {
    pub(crate) fn active_skill(&self) -> Option<&str> {
        self.active_skill.as_deref()
    }

    pub(crate) fn runtime_agent_model_overrides(&self) -> serde_json::Value {
        serde_json::json!(self.session.current_agent_model_overrides())
    }

    pub(crate) async fn runtime_context_snapshot(&self) -> serde_json::Value {
        let (prompt, context_info) = self.build_system_prompt_split_with_info(None);
        let current_tools = self.tool_definitions_for_debug().await;
        let effective_tools = self.locked_tools.as_ref().unwrap_or(&current_tools);
        let system_tokens = prompt.estimated_tokens();
        let instruction_files_tokens =
            (context_info.project_agents_md_chars + context_info.global_agents_md_chars) / 4;
        let skills_tokens = context_info.skills_chars / 4;
        let system_base_tokens = system_tokens
            .saturating_sub(instruction_files_tokens)
            .saturating_sub(skills_tokens);

        let tools_tokens = ToolDefinition::aggregate_prompt_token_estimate(effective_tools);
        let mcp_defs: Vec<ToolDefinition> = effective_tools
            .iter()
            .filter(|def| def.name.starts_with("mcp__"))
            .cloned()
            .collect();
        let mcp_tools_tokens = if mcp_defs.is_empty() {
            0
        } else {
            ToolDefinition::aggregate_prompt_token_estimate(&mcp_defs)
        };
        let builtin_tools_tokens = tools_tokens.saturating_sub(mcp_tools_tokens);

        // The AI gets a summary in place of the messages that were compacted.
        let compaction = self.session.compaction.as_ref();
        let summarized = compaction.map_or(0, crate::compaction::summarized_messages);
        let sent = self.session.messages.get(summarized..).unwrap_or(&[]);
        let mut memory_tokens: usize = 0;
        let mut files_tokens: usize = 0;
        let mut messages_tokens = compaction.map_or(0, crate::compaction::summary_tokens);
        let mut file_tool_call_ids: std::collections::HashSet<&str> =
            std::collections::HashSet::new();
        for msg in &self.session.messages {
            for block in &msg.content {
                if let crate::message::ContentBlock::ToolUse { id, name, .. } = block
                    && matches!(
                        name.as_str(),
                        "read" | "read_file" | "glob" | "grep" | "agentgrep" | "ls" | "list_files"
                    )
                {
                    file_tool_call_ids.insert(id.as_str());
                }
            }
        }
        for msg in sent {
            for block in &msg.content {
                match block {
                    crate::message::ContentBlock::Text { text, .. } => {
                        let est = crate::util::estimate_tokens(text);
                        if text.contains("<memory>")
                            || text.contains("<auto-memory")
                            || text.contains("## Relevant Memory")
                            || text.contains("# Relevant Memory")
                        {
                            memory_tokens += est;
                        } else {
                            messages_tokens += est;
                        }
                    }
                    crate::message::ContentBlock::ToolUse { name, input, .. } => {
                        let est = crate::util::estimate_tokens(name)
                            + crate::util::estimate_tokens(&input.to_string());
                        messages_tokens += est;
                    }
                    crate::message::ContentBlock::ToolResult {
                        tool_use_id,
                        content,
                        ..
                    } => {
                        let est = crate::util::estimate_tokens(content);
                        if file_tool_call_ids.contains(tool_use_id.as_str()) {
                            files_tokens += est;
                        } else {
                            messages_tokens += est;
                        }
                    }
                    crate::message::ContentBlock::Image { .. } => {
                        files_tokens += 1_000;
                    }
                    _ => {}
                }
            }
        }

        let context_window = self.provider_context_window();
        let total_used =
            system_tokens + tools_tokens + memory_tokens + files_tokens + messages_tokens;
        let free_tokens = context_window.saturating_sub(total_used);

        let mut context = self.debug_context().await;
        context["messages"] = serde_json::json!(self.session.visible_conversation_messages());
        context["context_window"] = serde_json::json!(context_window);
        context["token_breakdown"] = serde_json::json!({
            "system": system_tokens,
            "system_base": system_base_tokens,
            "instruction_files": instruction_files_tokens,
            "skills": skills_tokens,
            "tools": tools_tokens,
            "builtin_tools": builtin_tools_tokens,
            "mcp_tools": mcp_tools_tokens,
            "memory": memory_tokens,
            "files": files_tokens,
            "messages": messages_tokens,
            "total_used": total_used,
            "free": free_tokens,
            "context_window": context_window,
        });
        context
    }

    /// Explicitly prepare/freeze the same tool surface used by provider turns.
    /// Unlike `debug_context`, this may update the tool cache. It never calls a provider.
    pub async fn prepare_debug_context(&mut self) -> serde_json::Value {
        let prepared_tools = self.tool_definitions().await;
        let mut context = self.debug_context().await;
        context["prepared_tools"] = serde_json::json!(prepared_tools);
        context
    }

    /// Inspect the next request's static context without inference, prewarming,
    /// or locking a new tool snapshot. Pending memory is deliberately not consumed.
    pub async fn debug_context(&self) -> serde_json::Value {
        let prompt = self.build_system_prompt_split(None);
        let current_tools = self.tool_definitions_for_debug().await;
        let effective_tools = self.locked_tools.as_ref().unwrap_or(&current_tools);
        let locked_tool_names = self.locked_tools.as_ref().map(|tools| {
            tools
                .iter()
                .map(|tool| tool.name.as_str())
                .collect::<Vec<_>>()
        });
        serde_json::json!({
            "session_id": self.session.id,
            "working_dir": self.session.working_dir,
            "mode": if self.is_desktop_selfdev() { "desktop" }
                else if self.session.is_canary { "cli" } else { "regular" },
            "is_canary": self.session.is_canary,
            "system_prompt": {
                "static": prompt.static_part,
                "dynamic": prompt.dynamic_part,
                "pending_memory_included": false,
            },
            "tools_locked": self.locked_tools.is_some(),
            "locked_tool_names": locked_tool_names,
            "effective_tools": effective_tools,
            "current_tools": current_tools,
        })
    }

    pub(super) fn log_prompt_prefix_accounting(
        &self,
        split: &crate::prompt::SplitSystemPrompt,
        tools: &[ToolDefinition],
        context_info: &crate::prompt::ContextInfo,
    ) {
        let system_tokens = split.estimated_tokens();
        let instructions_chars =
            context_info.project_agents_md_chars + context_info.global_agents_md_chars;
        let instructions_tokens = instructions_chars / 4;
        let skills_chars = context_info.skills_chars;
        let skills_tokens = skills_chars / 4;
        let base_tokens = system_tokens
            .saturating_sub(instructions_tokens)
            .saturating_sub(skills_tokens);
        let tool_tokens = ToolDefinition::aggregate_prompt_token_estimate(tools);
        let prefix_tokens = system_tokens + tool_tokens;
        logging::info(&format!(
            "Prompt prefix estimate: total={} tokens (system={} base={} instructions={} instructions_chars={} skills={} skills_chars={} tools={})",
            prefix_tokens,
            system_tokens,
            base_tokens,
            instructions_tokens,
            instructions_chars,
            skills_tokens,
            skills_chars,
            tool_tokens
        ));
    }

    pub(super) async fn build_memory_prompt_for_turn_shared(
        &self,
        messages: std::sync::Arc<[Message]>,
        _memory_event_tx: Option<crate::memory::MemoryEventSink>,
    ) -> Option<crate::memory::PendingMemory> {
        if !self.memory_enabled {
            return None;
        }

        let session_id = &self.session.id;
        let fresh_user_turn = crate::message::ends_with_fresh_user_turn(&messages);
        let mut pending = if fresh_user_turn {
            crate::memory::take_pending_memory_for_project(
                session_id,
                self.session.working_dir.as_deref(),
            )
        } else {
            None
        };

        // Zero-network, project-only local BM25 recall on fresh user turns
        // (including turn 1) under a strict non-blocking latency budget.
        if pending.is_none()
            && fresh_user_turn
            && crate::memory::local_auto_recall_enabled()
            && let Some(ref working_dir) = self.session.working_dir
            && let Some(query) = crate::memory::latest_fresh_user_query(&messages)
        {
            let manager = crate::memory::MemoryManager::new().with_project_dir(working_dir);
            pending = manager
                .recall_project_local_bounded(session_id, &query)
                .await;
        }

        if fresh_user_turn {
            crate::memory_agent::update_context_sync_with_dir(
                session_id,
                messages,
                self.session.working_dir.clone(),
            );
        }

        pending
    }

    #[cfg(test)]
    pub(super) fn build_memory_prompt_nonblocking_shared(
        &self,
        messages: std::sync::Arc<[Message]>,
        _memory_event_tx: Option<crate::memory::MemoryEventSink>,
    ) -> Option<crate::memory::PendingMemory> {
        if !self.memory_enabled {
            return None;
        }

        let session_id = &self.session.id;

        let fresh_user_turn = crate::message::ends_with_fresh_user_turn(&messages);
        let mut pending = if fresh_user_turn {
            crate::memory::take_pending_memory_for_project(
                session_id,
                self.session.working_dir.as_deref(),
            )
        } else {
            None
        };

        if pending.is_none()
            && fresh_user_turn
            && crate::memory::local_auto_recall_enabled()
            && let Some(ref working_dir) = self.session.working_dir
            && let Some(query) = crate::memory::latest_fresh_user_query(&messages)
        {
            let manager = crate::memory::MemoryManager::new().with_project_dir(working_dir);
            pending = manager.recall_project_local_cached_only(session_id, &query);
        }

        // Use the persistent memory-agent pipeline as the single source of truth.
        // Running both this and the legacy MemoryManager background retrieval path
        // can prepare overlapping pending prompts for the same turn, which makes
        // memory injection feel overly aggressive.
        // Relevance results are consumed only at the start of a fresh user turn.
        // Enqueuing again after every tool result runs the local embedding model
        // for each provider continuation without creating an additional injection
        // opportunity. One update per user turn keeps memory current while avoiding
        // redundant 512-token inference during tool-heavy agent loops.
        if fresh_user_turn {
            crate::memory_agent::update_context_sync_with_dir(
                session_id,
                messages,
                self.session.working_dir.clone(),
            );
        }

        pending
    }

    /// Build split system prompt for better caching
    /// Returns static (cacheable) and dynamic (not cached) parts separately
    pub(super) fn build_system_prompt_split(
        &self,
        memory_prompt: Option<&str>,
    ) -> crate::prompt::SplitSystemPrompt {
        self.build_system_prompt_split_with_info(memory_prompt).0
    }

    pub(super) async fn provider_request_context(
        &mut self,
    ) -> (
        Vec<ToolDefinition>,
        SplitSystemPrompt,
        Option<PermissionMode>,
        crate::prompt::ContextInfo,
    ) {
        // The effort can change while a turn runs.
        self.sync_session_reasoning_effort();
        let (tools, mode) = self.tool_definitions_with_mode().await;
        let (mut prompt, info) = self.build_system_prompt_split_with_info(None);
        if let Some(mode) =
            mode.filter(|mode| permission_gate::should_report_mode(self.session_id(), *mode))
        {
            // The split prompt fallback sends dynamic context as a conversation
            // message. Keep permission guidance in the provider's system field.
            apply_permission_mode_to_split_prompt(mode, &mut prompt);
        }
        (tools, prompt, mode, info)
    }

    /// Build split system prompt along with its component `ContextInfo` metrics.
    pub(super) fn build_system_prompt_split_with_info(
        &self,
        memory_prompt: Option<&str>,
    ) -> (crate::prompt::SplitSystemPrompt, crate::prompt::ContextInfo) {
        if let Some(ref override_prompt) = self.session.system_prompt {
            let info = crate::prompt::ContextInfo {
                system_prompt_chars: override_prompt.len(),
                total_chars: override_prompt.len(),
                ..crate::prompt::ContextInfo::default()
            };
            return (
                crate::prompt::SplitSystemPrompt {
                    static_part: override_prompt.clone(),
                    dynamic_part: String::new(),
                },
                info,
            );
        }

        // The active skill prompt is announced once in the transcript when the
        // skill is activated (see `announce_active_skill`). Keeping it out of
        // the system prompt means switching skills never invalidates the cache.
        let skill_prompt: Option<String> = None;

        // Frozen per session so skill installs never rewrite the cached
        // system prefix. Later installs are announced in the transcript.
        let available_skills = &self.prompt_skills_snapshot;

        let working_dir = self
            .session
            .working_dir
            .as_ref()
            .map(std::path::PathBuf::from);

        crate::prompt::build_system_prompt_split_with_snapshots(
            skill_prompt.as_deref(),
            available_skills,
            self.session.is_canary,
            memory_prompt,
            working_dir.as_deref(),
            self.agents_md_snapshot.clone(),
            &self.prompt_guidance_snapshot,
        )
    }

    /// Non-blocking memory prompt - takes pending result and spawns check for next turn
    #[cfg(test)]
    pub(super) fn build_memory_prompt_nonblocking(
        &self,
        messages: &[Message],
        _memory_event_tx: Option<crate::memory::MemoryEventSink>,
    ) -> Option<crate::memory::PendingMemory> {
        self.build_memory_prompt_nonblocking_shared(messages.to_vec().into(), _memory_event_tx)
    }
}

#[cfg(test)]
#[path = "context_report_tests.rs"]
mod context_report_tests;
