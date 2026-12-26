//! What the system prompt of a chat consists of.

use super::{Estimate, PartId};
use crate::prompt::{ContextInfo, SplitSystemPrompt};

impl Estimate {
    /// The prompt as it is sent. `instruction_files` is the text that
    /// [`crate::prompt::load_agents_md_files_from_dir`] added to it.
    pub fn add_prompt(
        &mut self,
        prompt: &SplitSystemPrompt,
        info: &ContextInfo,
        instruction_files: Option<&str>,
    ) {
        let mut rest = prompt.static_part.len() + prompt.dynamic_part.len();
        let mut add = |part, name: String, chars: usize| {
            let chars = chars.min(rest);
            rest -= chars;
            self.add(part, name, chars);
        };
        for (name, chars) in instruction_file_sizes(instruction_files.unwrap_or("")) {
            add(PartId::InstructionFiles, name, chars);
        }
        for (name, chars) in skill_sizes(&prompt.static_part, info.skills_chars) {
            add(PartId::Skills, name, chars);
        }
        add(PartId::Memories, "Memories".into(), info.memory_chars);
        for (name, chars) in [
            ("Your additions", info.prompt_overlay_chars),
            ("Preferred tools", info.preferred_tools_chars),
            ("Work on Rayu itself", info.selfdev_chars),
        ] {
            add(PartId::SystemPrompt, name.into(), chars);
        }
        self.add(PartId::SystemPrompt, "Rayu's instructions", rest);
    }
}

/// Name and size of each instruction file in the text they were joined to.
fn instruction_file_sizes(content: &str) -> Vec<(String, usize)> {
    let mut files: Vec<(String, usize)> = Vec::new();
    // A note about their order comes first. It counts as part of the first one.
    let mut before = 0;
    for line in content.split_inclusive('\n') {
        let name = ["# Project Instructions (", "# Global Instructions ("]
            .iter()
            .find_map(|start| line.trim_end().strip_prefix(start)?.strip_suffix(')'));
        if let Some(name) = name {
            files.push((name.to_string(), std::mem::take(&mut before)));
        }
        match files.last_mut() {
            Some((_, size)) => *size += line.len(),
            None => before += line.len(),
        }
    }
    files
}

/// Name and size of each skill in the list that the AI gets.
fn skill_sizes(prompt: &str, chars: usize) -> Vec<(String, usize)> {
    let Some(start) = prompt.find("# Available Skills\n").filter(|_| chars > 0) else {
        return Vec::new();
    };
    let list = prompt[start..].get(..chars).unwrap_or(&prompt[start..]);
    let mut skills: Vec<_> = list
        .split_inclusive('\n')
        .filter_map(|line| {
            let name = line.strip_prefix("- `/")?.split_once('`')?.0.trim();
            Some((name.to_string(), line.len()))
        })
        .collect();
    let named: usize = skills.iter().map(|(_, size)| size).sum();
    skills.push(("Introduction".into(), chars.saturating_sub(named)));
    skills
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::prompt::SkillInfo;

    #[test]
    fn every_file_and_skill_is_found_in_a_real_prompt() {
        let _lock = crate::storage::lock_test_env();
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("AGENTS.md"), "a".repeat(4_000)).unwrap();
        std::fs::write(dir.path().join("RAYU.md"), "r".repeat(2_000)).unwrap();
        let skill = |name: &str, description: &str| SkillInfo {
            name: name.into(),
            description: description.into(),
            is_project_local: false,
        };
        let files = crate::prompt::load_agents_md_files_from_dir(Some(dir.path()));
        let (prompt, info) = crate::prompt::build_system_prompt_split_with_snapshots(
            None,
            &[
                skill("pdf", "Read and write PDF files"),
                skill("docx", "Word"),
            ],
            false,
            Some("remember this"),
            Some(dir.path()),
            files.clone(),
            &crate::prompt::load_prompt_guidance_snapshot(Some(dir.path())),
        );
        let mut estimate = Estimate::default();
        estimate.add_prompt(&prompt, &info, files.0.as_deref());
        let usage = estimate.usage("model".into(), 200_000, None, None);

        let names = |id| {
            let part = usage.parts.iter().find(|part| part.id == id).unwrap();
            let names: Vec<_> = part.items.iter().map(|item| item.name.as_str()).collect();
            names
        };
        assert_eq!(
            names(PartId::InstructionFiles)[..2],
            ["AGENTS.md", "RAYU.md"]
        );
        assert!(names(PartId::Skills).contains(&"pdf"));
        assert!(names(PartId::Skills).contains(&"docx"));
        assert!(usage.tokens(PartId::InstructionFiles) >= 1_500);
        assert_eq!(usage.tokens(PartId::Memories), 3);
        assert_eq!(names(PartId::SystemPrompt)[0], "Rayu's instructions");
        let chars = prompt.static_part.len() + prompt.dynamic_part.len();
        assert_eq!(usage.used, (chars as f64 / 4.0).round() as u64);
    }

    #[test]
    fn a_prompt_without_files_or_skills_is_only_instructions() {
        let prompt = SplitSystemPrompt {
            static_part: "x".repeat(400),
            dynamic_part: String::new(),
        };
        let mut estimate = Estimate::default();
        estimate.add_prompt(&prompt, &ContextInfo::default(), None);
        let usage = estimate.usage("model".into(), 1_000, None, None);
        assert_eq!(usage.parts.len(), 1);
        assert_eq!(usage.tokens(PartId::SystemPrompt), 100);
    }
}
