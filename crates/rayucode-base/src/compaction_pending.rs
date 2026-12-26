//! The life of one background summary: it is started, then its result is
//! adopted, or it fails and the reason is kept for the user.

use super::*;

/// A summary that takes longer is given up, so that a stuck request cannot
/// leave a chat "compacting" forever.
const SUMMARY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10 * 60);
pub(super) const CONVERSATION_CHANGED: &str =
    "the conversation changed while it was being summarized";

/// How many of the first messages of a chat the AI only knows from the summary.
/// `covers_up_to_turn` is no help here. Older versions saved just the size of the
/// last batch in it, and a transferred chat has the number of its parent.
pub fn summarized_messages(state: &crate::session::StoredCompactionState) -> usize {
    state.compacted_count
}

/// Before this message, the AI has only the summary, or shortened results. Tools
/// must not count on it knowing what they have shown there.
pub fn incomplete_before(state: &crate::session::StoredCompactionState) -> usize {
    summarized_messages(state).max(state.shortened_before.unwrap_or(0))
}

/// Estimated size of the summary that the AI gets in place of those messages.
pub fn summary_tokens(state: &crate::session::StoredCompactionState) -> usize {
    match state.openai_encrypted_content {
        Some(_) => OPENAI_COMPACTION_TOKEN_COST,
        None => crate::util::estimate_tokens(&state.summary_text),
    }
}

impl CompactionManager {
    /// Summarize the first `cutoff` active messages in the background. Returns
    /// `false` when the runtime takes no new work, e.g. because it is restarting.
    pub(super) fn start_summary(
        &mut self,
        active: &[Message],
        cutoff: usize,
        provider: Arc<dyn Provider>,
        trigger: &'static str,
        focus: Option<String>,
    ) -> bool {
        let focus = self.with_standing_focus(focus);
        // Snapshot messages to summarize (must clone for the async task)
        let messages = active[..cutoff].to_vec();
        let count = messages.len();
        let existing_summary = self.active_summary.clone();
        self.pending_task = crate::runtime_activity::spawn(async move {
            let start = Instant::now();
            let summary = generate_compaction_artifact(
                provider,
                messages,
                existing_summary,
                focus.as_deref(),
            );
            let result = match tokio::time::timeout(SUMMARY_TIMEOUT, summary).await {
                Ok(result) => result,
                Err(_) => Err(anyhow::anyhow!(
                    "the summary was not ready after {} minutes",
                    SUMMARY_TIMEOUT.as_secs() / 60
                )),
            };
            crate::logging::info(&format!(
                "Compaction ({trigger}) {} after {:.2}s ({count} messages)",
                if result.is_ok() { "finished" } else { "failed" },
                start.elapsed().as_secs_f64(),
            ));
            // Only a hint: the task counts as finished a moment later.
            crate::bus::Bus::global().publish(crate::bus::BusEvent::CompactionFinished);
            result
        });
        let started = self.pending_task.is_some();
        self.pending_cutoff = if started { count } else { 0 };
        self.pending_shortened_before = self.compacted_count + Self::shortened_before_in(active);
        self.pending_trigger = started.then(|| trigger.to_string());
        started
    }

    /// Whether there is nothing left to wait for.
    pub fn summary_is_ready(&self) -> bool {
        self.pending_task
            .as_ref()
            .is_none_or(|task| task.is_finished())
    }

    /// Use a new summary of the oldest `cutoff` active messages from now on.
    /// Its counts cover everything summarized so far, not only this batch.
    pub(super) fn adopt_summary(
        &mut self,
        text: String,
        openai_encrypted_content: Option<String>,
        cutoff: usize,
        total_messages: usize,
    ) {
        let earlier = self
            .active_summary
            .as_ref()
            .map_or(0, |summary| summary.original_turn_count);
        self.compacted_count = self.compacted_count.saturating_add(cutoff);
        if total_messages > 0 {
            self.compacted_count = self.compacted_count.min(total_messages);
        }
        self.active_summary = Some(Summary {
            text,
            openai_encrypted_content,
            covers_up_to_turn: self.compacted_count,
            original_turn_count: earlier.saturating_add(cutoff),
        });
        self.observed_input_tokens = None;
        self.last_failure = None;
        self.automatic_failure_reported = false;
    }

    /// Give up the pending summary and keep the reason for whoever reports it.
    pub(super) fn fail_pending(&mut self, reason: &str) {
        self.pending_cutoff = 0;
        let trigger = self
            .pending_trigger
            .take()
            .unwrap_or_else(|| self.mode_trigger_label().to_string());
        if trigger != "manual" && std::mem::replace(&mut self.automatic_failure_reported, true) {
            return;
        }
        self.last_failure = Some(CompactionFailure {
            trigger,
            reason: reason.to_string(),
        });
    }

    /// Stop a running summary because the messages it covers were rewritten.
    pub fn abandon_pending(&mut self) {
        if let Some(task) = self.pending_task.take() {
            task.abort();
            self.fail_pending(CONVERSATION_CHANGED);
        }
    }

    /// Why the last summary was not used, once.
    pub fn take_compaction_failure(&mut self) -> Option<CompactionFailure> {
        self.last_failure.take()
    }
}

#[cfg(test)]
#[path = "compaction_pending_tests.rs"]
mod tests;
