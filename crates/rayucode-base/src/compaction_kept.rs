//! The messages that a compaction keeps word for word.
//!
//! Their long tool results are often bigger than everything else in the chat. By
//! then the AI has worked with them, so only their beginning and end are sent
//! from then on. The newest ones stay complete: they are what it works with now.
//! Nothing is removed from the chat itself.

use super::*;

/// Longer results are shortened to about this many characters.
const MAX_RESULT_CHARS: usize = 4_000;

/// The end of an output often says how it went, the beginning what it is.
const HEAD_CHARS: usize = 2_600;
const TAIL_CHARS: usize = 1_100;

fn is_long(result: &str) -> bool {
    result.len() > MAX_RESULT_CHARS
}

fn shorten(result: &str) -> String {
    let head = crate::util::truncate_str(result, HEAD_CHARS);
    let mut tail_start = result.len() - TAIL_CHARS;
    while !result.is_char_boundary(tail_start) {
        tail_start += 1;
    }
    let left_out = crate::util::format_number(tail_start - head.len());
    format!(
        "{head}\n\n[... {left_out} characters left out when this chat was compacted. Run the tool again if you need them ...]\n\n{}",
        &result[tail_start..]
    )
}

fn shorten_results(content: &mut [ContentBlock]) {
    for block in content {
        if let ContentBlock::ToolResult { content, .. } = block
            && is_long(content)
        {
            *content = shorten(content);
        }
    }
}

/// Characters of a message as it is sent after a compaction that was made when
/// the chat had `shortened_before` messages, without the newest ones.
pub fn sent_char_count(index: usize, content: &[ContentBlock], shortened_before: usize) -> usize {
    if index >= shortened_before {
        return content_char_count(content);
    }
    content
        .iter()
        .map(|block| match block {
            ContentBlock::ToolResult { content: text, .. } if is_long(text) => shorten(text).len(),
            _ => content_char_count(std::slice::from_ref(block)),
        })
        .sum()
}

/// Results before this message are shortened by a compaction that is made now.
/// The AI may not have seen the results of its last calls yet, and there can be
/// many of them. So everything from those calls on stays complete.
pub(crate) fn shortened_before<'a>(
    contents: impl DoubleEndedIterator<Item = &'a [ContentBlock]> + ExactSizeIterator,
) -> usize {
    let messages = contents.len();
    let calls = |content: &[ContentBlock]| {
        content
            .iter()
            .any(|block| matches!(block, ContentBlock::ToolUse { .. }))
    };
    contents
        .enumerate()
        .rev()
        .find_map(|(index, content)| calls(content).then_some(index))
        .unwrap_or(messages)
}

fn contents(
    messages: &[Message],
) -> impl DoubleEndedIterator<Item = &[ContentBlock]> + ExactSizeIterator {
    messages.iter().map(|message| message.content.as_slice())
}

impl CompactionManager {
    pub(super) fn shortened_before_in(messages: &[Message]) -> usize {
        shortened_before(contents(messages))
    }

    /// Characters that a compaction of the oldest `cutoff` active messages takes
    /// out of the requests: those messages, and the long results after them.
    pub(super) fn chars_to_free(&self, active: &[Message], cutoff: usize) -> usize {
        let shortened = Self::shortened_before_in(active);
        contents(active)
            .enumerate()
            .map(|(index, content)| {
                let now =
                    sent_char_count(self.compacted_count + index, content, self.shortened_before);
                match index < cutoff {
                    true => now,
                    false => now.saturating_sub(sent_char_count(index, content, shortened)),
                }
            })
            .sum()
    }

    /// The same as [`crate::session::Session::keep_new_messages_complete`], for
    /// a chat that is open.
    pub(super) fn keep_new_messages_complete(&mut self, messages: usize) {
        self.shortened_before = self.shortened_before.min(messages);
    }

    /// The messages after the summary, as they are sent.
    pub(super) fn kept_messages(&self, all_messages: &[Message]) -> Vec<Message> {
        let mut kept = self.active_messages(all_messages).to_vec();
        let long = self.shortened_before.saturating_sub(self.compacted_count);
        for message in kept.iter_mut().take(long) {
            shorten_results(&mut message.content);
        }
        kept
    }

    /// Characters of the messages after the summary, as they are sent.
    pub(super) fn count_kept_chars<'a>(
        &self,
        contents: impl Iterator<Item = &'a [ContentBlock]>,
    ) -> usize {
        contents
            .enumerate()
            .skip(self.compacted_count)
            .map(|(index, content)| sent_char_count(index, content, self.shortened_before))
            .sum()
    }

    pub(super) fn recount_kept_chars(&mut self, all_messages: &[Message]) {
        let chars = self.count_kept_chars(all_messages.iter().map(|m| m.content.as_slice()));
        self.active_chars.set_exact(chars);
    }
}

#[cfg(test)]
#[path = "compaction_kept_tests.rs"]
mod tests;
