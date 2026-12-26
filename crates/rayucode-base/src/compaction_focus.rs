//! What a summary has to keep. The user can say it once with `/compact <what>`,
//! or for every compaction under a "Compact instructions" heading in an
//! instruction file such as AGENTS.md.

use super::CompactionManager;

/// Longer wishes would take the room of the conversation itself.
const MAX_FOCUS_CHARS: usize = 4_000;

/// The end of the summary request that tells the AI what to keep.
pub(super) fn request(focus: Option<&str>) -> String {
    let Some(focus) = focus.map(str::trim).filter(|focus| !focus.is_empty()) else {
        return String::new();
    };
    format!(
        "\n\nThe user asked for this summary to follow these instructions. What they ask to keep must be in the summary with all its details, in addition to the sections above:\n<compact_instructions>\n{}\n</compact_instructions>",
        crate::util::truncate_str(focus, MAX_FOCUS_CHARS)
    )
}

/// The text under a "Compact instructions" heading.
pub fn standing_focus(instructions: &str) -> Option<String> {
    let level = |line: &str| {
        let hashes = line.bytes().take_while(|byte| *byte == b'#').count();
        ((1..=6).contains(&hashes) && line[hashes..].starts_with(' ')).then_some(hashes)
    };
    let mut lines = instructions.lines();
    let heading = lines.find_map(|line| {
        let level = level(line)?;
        let title = line[level..]
            .trim()
            .trim_end_matches(':')
            .to_ascii_lowercase();
        matches!(
            title.as_str(),
            "compact instructions" | "compaction instructions"
        )
        .then_some(level)
    })?;
    let text = lines
        .take_while(|line| level(line).is_none_or(|next| next > heading))
        .collect::<Vec<_>>()
        .join("\n");
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_string())
}

impl CompactionManager {
    /// Set what every summary of this chat has to keep.
    pub fn set_standing_focus(&mut self, focus: Option<String>) {
        self.standing_focus = focus;
    }

    pub(super) fn with_standing_focus(&self, once: Option<String>) -> Option<String> {
        let wishes: Vec<_> = [self.standing_focus.clone(), once]
            .into_iter()
            .flatten()
            .filter(|focus| !focus.trim().is_empty())
            .collect();
        (!wishes.is_empty()).then(|| wishes.join("\n\n"))
    }
}

#[cfg(test)]
#[path = "compaction_focus_tests.rs"]
mod tests;
