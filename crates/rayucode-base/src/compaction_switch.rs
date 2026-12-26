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

    /// The earlier model, if the chat does not fit into the current one.
    fn model_that_can_read(&self, all_messages: &[Message]) -> Option<Arc<dyn Provider>> {
        let earlier = self.earlier_model.as_ref()?;
        (self.context_usage_with(all_messages) >= CRITICAL_THRESHOLD)
            .then(|| Arc::clone(&earlier.provider))
    }

    /// Who writes the summary for `/compact`. The current model would only get
    /// a part of a chat that is too long for it.
    pub(super) fn summary_writer(
        &self,
        all_messages: &[Message],
        current: Arc<dyn Provider>,
    ) -> Arc<dyn Provider> {
        self.model_that_can_read(all_messages).unwrap_or(current)
    }

    /// Let the earlier model write the summary if the chat does not fit into
    /// the current one. Returns the name of the model that writes it.
    pub fn start_summary_by_earlier_model(&mut self, all_messages: &[Message]) -> Option<String> {
        let provider = self.model_that_can_read(all_messages)?;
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
