//! Going back in a chat: everything after a message is dropped.

use super::Session;

impl Session {
    /// Keep only the first `len` messages.
    pub fn truncate_messages(&mut self, len: usize) {
        if len >= self.messages.len() {
            return;
        }
        self.messages.truncate(len);
        // New messages take the places of the dropped ones. Their results must
        // not be shortened like those that a compaction has kept.
        if let Some(compaction) = &mut self.compaction {
            compaction.shortened_before = compaction.shortened_before.map(|before| before.min(len));
        }
        self.mark_memory_profile_dirty();
        self.mark_messages_full_dirty();
    }
}
