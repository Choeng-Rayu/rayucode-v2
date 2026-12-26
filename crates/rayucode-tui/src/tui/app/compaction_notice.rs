//! What a remote client shows while the server compacts its chat, and after.

use super::{App, DisplayMessage};
use crate::compaction::{CompactionEvent, CompactionFailure};
use crate::tui::TuiState;
use std::time::Instant;

/// Compaction of the chat this client shows, as reported by the server.
#[derive(Default)]
pub(in crate::tui::app) struct RemoteCompaction {
    pub(in crate::tui::app) mode: Option<crate::config::CompactionMode>,
    /// Set while the server writes a summary whose end it is going to report.
    pub(in crate::tui::app) running_since: Option<Instant>,
    /// Context size since the last compaction, until the next usage report.
    pub(in crate::tui::app) context_tokens: Option<u64>,
    /// The next answer is for `/context all`.
    pub(in crate::tui::app) show_all_of_context: bool,
    /// The engine was asked about the context and has not answered yet.
    pub(in crate::tui::app) asked_for_context: bool,
}

impl RemoteCompaction {
    /// Another chat is shown from now on.
    pub(in crate::tui::app) fn forget_chat(&mut self) {
        self.running_since = None;
        self.context_tokens = None;
    }

    pub(in crate::tui::app) fn progress_notice(&self) -> Option<String> {
        self.running_since
            .map(|since| App::format_compaction_progress_notice(since.elapsed()))
    }

    /// Counts as activity, so the progress line keeps moving on an idle screen.
    pub(in crate::tui::app) fn activity(&self) -> Option<Instant> {
        self.running_since.map(|_| Instant::now())
    }
}

impl App {
    /// The server started to compact the chat, or said why it cannot.
    pub(in crate::tui::app) fn handle_compact_result(
        &mut self,
        message: String,
        started: bool,
        outcome_follows: bool,
    ) {
        self.push_display_message(DisplayMessage::system(message));
        if !started {
            self.set_status_notice("Cannot compact");
        } else if outcome_follows {
            // Leave the status line to the progress notice.
            self.status_notice = None;
            self.remote_compaction.running_since = Some(Instant::now());
        } else {
            self.set_status_notice("Compacting context");
        }
    }

    /// A connected client shows the whole transcript and cannot see what is
    /// left of it on the server. The report says how much smaller it got.
    pub(in crate::tui::app) fn note_remote_compaction(&mut self, event: &CompactionEvent) {
        self.remote_compaction.running_since = None;
        self.remote_compaction.context_tokens = match (event.pre_tokens, event.post_tokens) {
            (Some(pre), Some(post)) if self.is_remote => {
                let shown = self
                    .current_stream_context_tokens()
                    .unwrap_or_else(|| self.context_info().estimated_tokens() as u64);
                Some(shown.saturating_sub(pre.saturating_sub(post)).max(post))
            }
            _ => None,
        };
    }

    /// A summary was not used, so the AI still has the whole conversation.
    pub(in crate::tui::app) fn handle_compaction_failure(&mut self, failure: CompactionFailure) {
        self.remote_compaction.running_since = None;
        self.set_status_notice("Compaction failed");
        let next = if failure.trigger == "manual" {
            "Use /compact to try again."
        } else {
            "Rayu tries again on its own."
        };
        self.push_display_message(DisplayMessage::system(format!(
            "⚠ Compaction failed ({}): {}.\nNothing was changed: the AI still has the whole conversation. {next}",
            Self::format_compaction_strategy_label(&failure.trigger),
            failure.reason.trim_end_matches('.'),
        )));
    }

    /// Whatever the old connection was doing cannot be followed any more.
    pub(in crate::tui::app) fn forget_remote_activity(&mut self) {
        self.last_stream_activity = None;
        self.remote_resume_activity = None;
        self.remote_compaction.running_since = None;
    }
}

#[cfg(test)]
#[path = "compaction_notice_tests.rs"]
mod tests;
