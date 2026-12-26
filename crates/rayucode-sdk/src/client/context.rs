//! What fills the context of a chat, and when the chat is compacted.

use super::*;
use rayucode_harness_api::RuntimeCommand;

impl RayucodeClient {
    /// Schedule compaction. `ApiEvent::CompactionEnded` tells how it went.
    pub fn compact(&self, session_id: &str) -> Result<String> {
        self.compact_keeping(session_id, None)
    }

    /// Like [`Self::compact`], with what the summary has to keep. Engines
    /// without `CONTEXT_USAGE_CAPABILITY` ignore that.
    pub fn compact_keeping(&self, session_id: &str, keep: Option<&str>) -> Result<String> {
        match self
            .request_ok(ApiRequest::Compact {
                session_id: session_id.to_string(),
                instructions: keep.map(str::to_string),
            })?
            .event
        {
            ApiEvent::Compacted { message, .. } => Ok(message),
            other => Err(unexpected("compacted", &other)),
        }
    }

    /// What fills the context of a chat: the model, its window, the used tokens
    /// and the parts they belong to. Needs `CONTEXT_USAGE_CAPABILITY`.
    pub fn context_usage(&self, session_id: &str) -> Result<serde_json::Value> {
        self.context_command(session_id, RuntimeCommand::Context, "usage")
    }

    /// The size at which chats on the current model are compacted by themselves,
    /// with the same data. With `size`, choose another one first: `300k`, `50%`
    /// or `auto`.
    pub fn auto_compact(&self, session_id: &str, size: Option<&str>) -> Result<serde_json::Value> {
        let size = size.unwrap_or("status");
        self.context_command(session_id, RuntimeCommand::Autocompact, size)
    }

    fn context_command(
        &self,
        session_id: &str,
        command: RuntimeCommand,
        arg: &str,
    ) -> Result<serde_json::Value> {
        let mut answer = self.runtime_command(session_id, command, vec![arg.to_string()])?;
        Ok(answer.data["context_usage"].take())
    }
}
