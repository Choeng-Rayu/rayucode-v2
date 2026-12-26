//! A chat can move to a model that is too small for it. That model cannot read
//! the chat to summarize it, but the one the chat came from can. Without its
//! summary the older messages would only be dropped.

use super::*;

pub(super) struct EarlierModel {
    provider: Arc<dyn Provider>,
    window: usize,
}

impl CompactionManager {
    /// The chat has moved from `earlier` to the current model. Nothing is
    /// written yet, so looking through the models costs nothing.
    pub fn remember_earlier_model(&mut self, earlier: Arc<dyn Provider>) {
        let left = EarlierModel {
            window: earlier.context_window(),
            provider: earlier,
        };
        let biggest = match self.earlier_model.take() {
            Some(known) if known.window >= left.window => known,
            _ => left,
        };
        self.earlier_model = (biggest.window > self.model_token_budget).then_some(biggest);
    }

    /// Let the earlier model write the summary if the chat does not fit into
    /// the current one. Returns the name of the model that writes it.
    pub fn start_summary_by_earlier_model(&mut self, all_messages: &[Message]) -> Option<String> {
        let provider = Arc::clone(&self.earlier_model.as_ref()?.provider);
        if self.context_usage_with(all_messages) < CRITICAL_THRESHOLD {
            return None;
        }
        let name = provider.model();
        // It was already writing one when the chat moved to the smaller model.
        if self.pending_task.is_some() {
            return Some(name);
        }
        let active = self.active_messages(all_messages);
        let recent = active.len().saturating_sub(RECENT_TURNS_TO_KEEP);
        let cutoff = safe_compaction_cutoff(active, recent);
        (cutoff > 0 && self.start_summary(active, cutoff, provider, "model_switch", None))
            .then_some(name)
    }

    /// The current model can take the chat, or the summary for it was written.
    pub fn forget_earlier_model(&mut self) {
        self.earlier_model = None;
    }

    /// The user does not want to wait. The next message starts it again.
    pub fn stop_summary_by_earlier_model(&mut self) {
        if let Some(task) = self.pending_task.take() {
            task.abort();
            self.pending_cutoff = 0;
            self.pending_trigger = None;
        }
    }
}

#[cfg(test)]
#[path = "compaction_switch_tests.rs"]
mod tests;
