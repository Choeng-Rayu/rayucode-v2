//! Going back in a chat: everything after a message is dropped.

use super::Session;

impl Session {
    /// Keep only the first `len` messages.
    pub fn truncate_messages(&mut self, len: usize) {
        if len >= self.messages.len() {
            return;
        }
        self.messages.truncate(len);
        // This summary also covers dropped messages. The ones before them are
        // still here, so the AI gets them back. With the summary it would not
        // even get the next message, which takes the place of a dropped one.
        if let Some(compaction) = &self.compaction
            && compaction.compacted_count > len
        {
            self.compaction = None;
        }
        self.keep_new_messages_complete();
        self.mark_memory_profile_dirty();
        self.mark_messages_full_dirty();
    }

    /// The chat has become shorter than it was at its last compaction. New
    /// messages take the places of the dropped ones. Their results must not be
    /// shortened like those that the compaction has kept.
    pub fn keep_new_messages_complete(&mut self) {
        let len = self.messages.len();
        if let Some(compaction) = &mut self.compaction {
            compaction.shortened_before = compaction.shortened_before.map(|before| before.min(len));
        }
    }
}
