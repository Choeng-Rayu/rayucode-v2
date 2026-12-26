//! What fills the context of this chat. See [`crate::context_usage`].

use super::Agent;
use crate::context_usage::{ContextUsage, EarlierChat, Estimate, PartId};
use crate::message::ToolDefinition;
use crate::prompt::{ContextInfo, SplitSystemPrompt};

impl Agent {
    /// What the next request sends, with the size that the provider counted for
    /// the last one. This never asks the provider.
    pub(crate) async fn context_usage(&self) -> ContextUsage {
        let (prompt, info) = self.build_system_prompt_split_with_info(None);
        let current = self.tool_definitions_for_debug().await;
        let tools = self.locked_tools.as_deref().unwrap_or(&current);
        self.context_usage_of(&self.context_estimate(&prompt, &info, tools))
    }

    /// What the AI knows of the messages that were compacted.
    pub(crate) fn earlier_chat(&self) -> EarlierChat {
        EarlierChat::of(&self.session)
    }

    /// Remember what the request that is sent now consists of. Its turn holds
    /// the agent until it is over, and `/context` has to answer before that.
    pub(super) fn note_context_usage(
        &self,
        prompt: &SplitSystemPrompt,
        info: &ContextInfo,
        tools: &[ToolDefinition],
    ) {
        let estimate = self.context_estimate(prompt, info, tools);
        let usage = self.context_usage_of(&estimate);
        crate::context_usage::note_request(&self.session.id, estimate, usage);
    }

    #[cfg(test)]
    pub(crate) fn set_compaction_for_tests(
        &mut self,
        state: crate::session::StoredCompactionState,
    ) {
        self.session.compaction = Some(state);
    }

    #[cfg(test)]
    pub(crate) fn note_context_usage_for_tests(&self) {
        let (prompt, info) = self.build_system_prompt_split_with_info(None);
        self.note_context_usage(&prompt, &info, &[]);
    }

    fn context_estimate(
        &self,
        prompt: &SplitSystemPrompt,
        info: &ContextInfo,
        tools: &[ToolDefinition],
    ) -> Estimate {
        let mut estimate = Estimate::default();
        estimate.add_prompt(prompt, info, self.agents_md_snapshot.0.as_deref());
        estimate.add_tools(tools);
        estimate.add_chat(&self.session);
        estimate
    }

    fn context_usage_of(&self, estimate: &Estimate) -> ContextUsage {
        let compaction = self.registry.compaction();
        let auto_compact = match compaction.try_read() {
            Ok(manager) if self.provider.uses_rayu_compaction() => Some(manager.auto_compact()),
            _ => None,
        };
        estimate.usage(
            self.provider.model(),
            self.provider.context_window() as u64,
            crate::session_telemetry::context_size(&self.session),
            auto_compact,
        )
    }
}

/// The same numbers in the shape that apps before API v1.25 read.
pub(crate) fn token_breakdown(usage: &ContextUsage) -> serde_json::Value {
    let tokens = |id| usage.tokens(id);
    let (built_in, mcp) = (tokens(PartId::BuiltInTools), tokens(PartId::McpTools));
    let (base, skills) = (tokens(PartId::SystemPrompt), tokens(PartId::Skills));
    let instruction_files = tokens(PartId::InstructionFiles);
    serde_json::json!({
        "system": base + skills + instruction_files,
        "system_base": base,
        "instruction_files": instruction_files,
        "skills": skills,
        "tools": built_in + mcp,
        "builtin_tools": built_in,
        "mcp_tools": mcp,
        "memory": tokens(PartId::Memories),
        "files": tokens(PartId::Files),
        "messages": tokens(PartId::Messages) + tokens(PartId::Summary),
        "total_used": usage.used,
        "free": usage.free(),
        "context_window": usage.window,
    })
}
