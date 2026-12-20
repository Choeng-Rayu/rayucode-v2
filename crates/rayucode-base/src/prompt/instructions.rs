use super::{ContextInfo, INSTRUCTION_PRECEDENCE_NOTE, same_canonical_path};
use std::path::{Path, PathBuf};

pub(super) struct LoadedInstructionFiles {
    pub(super) contents: Vec<String>,
    pub(super) info: ContextInfo,
    pub(super) supplied_names: Vec<String>,
    pub(super) loaded_paths: Vec<PathBuf>,
    pub(super) project_trimmed_texts: std::collections::HashSet<String>,
}

pub(super) fn collect_instruction_files_from_dirs(
    project_dir: &Path,
    global_agents_md: Option<&Path>,
    global_rayu_md: Option<&Path>,
) -> LoadedInstructionFiles {
    let mut contents = vec![];
    let mut info = ContextInfo::default();
    let mut supplied_names = Vec::new();
    let mut loaded_paths: Vec<PathBuf> = Vec::new();
    let mut project_trimmed_texts: std::collections::HashSet<String> =
        std::collections::HashSet::new();

    // Helper to load a non-empty file if it exists, returning (formatted_content, trimmed, raw_size)
    let load_file = |path: &Path, label: &str| -> Option<(String, String, usize)> {
        if path.exists() {
            let content = match std::fs::read_to_string(path) {
                Ok(content) => content,
                Err(err) => {
                    crate::logging::debug(&format!(
                        "Failed to read instruction file {}: {err}",
                        path.display()
                    ));
                    return None;
                }
            };
            let trimmed = content.trim();
            if trimmed.is_empty() {
                return None;
            }
            let raw_size = content.len();
            let formatted = format!("# {}\n\n{}", label, trimmed);
            Some((formatted, trimmed.to_string(), raw_size))
        } else {
            None
        }
    };

    let is_duplicate_path = |candidate: &Path, seen: &[PathBuf]| -> bool {
        seen.iter()
            .any(|existing| same_canonical_path(existing, candidate))
    };

    for (rel, label) in [
        ("AGENTS.md", "Project Instructions (AGENTS.md)"),
        ("CLAUDE.md", "Project Instructions (CLAUDE.md)"),
        ("RAYU.md", "Project Instructions (RAYU.md)"),
        (".rayu/RAYU.md", "Project Instructions (.rayu/RAYU.md)"),
        ("RAYU.local.md", "Project Instructions (RAYU.local.md)"),
    ] {
        let candidate = project_dir.join(rel);
        if is_duplicate_path(&candidate, &loaded_paths) {
            continue;
        }
        let Some((content, trimmed, size)) = load_file(&candidate, label) else {
            continue;
        };
        // Content-level dedup matches Claude Code's `unseen-files.ts`: if a
        // project file duplicates an already-loaded project instruction file's
        // trimmed text (for example a copied CLAUDE.md/AGENTS.md pair), keep
        // only the first occurrence.
        if !project_trimmed_texts.insert(trimmed) {
            loaded_paths.push(candidate);
            continue;
        }
        info.has_project_agents_md = true;
        info.project_agents_md_chars += size;
        loaded_paths.push(candidate);
        supplied_names.push(rel.to_string());
        contents.push(content);
    }

    if let Some(global_agents_md) = global_agents_md
        && !is_duplicate_path(global_agents_md, &loaded_paths)
        && let Some((content, _trimmed, size)) =
            load_file(global_agents_md, "Global Instructions (~/AGENTS.md)")
    {
        info.has_global_agents_md = true;
        info.global_agents_md_chars += size;
        loaded_paths.push(global_agents_md.to_path_buf());
        supplied_names.push("~/AGENTS.md".to_string());
        contents.push(content);
    }

    if let Some(global_rayu_md) = global_rayu_md
        && !is_duplicate_path(global_rayu_md, &loaded_paths)
        && let Some((content, _trimmed, size)) =
            load_file(global_rayu_md, "Global Instructions (~/.rayu/RAYU.md)")
    {
        info.has_global_agents_md = true;
        info.global_agents_md_chars += size;
        loaded_paths.push(global_rayu_md.to_path_buf());
        supplied_names.push("~/.rayu/RAYU.md".to_string());
        contents.push(content);
    }

    LoadedInstructionFiles {
        contents,
        info,
        supplied_names,
        loaded_paths,
        project_trimmed_texts,
    }
}

pub(super) fn load_instruction_files_from_dirs(
    project_dir: &Path,
    global_agents_md: Option<&Path>,
    global_rayu_md: Option<&Path>,
) -> (Option<String>, ContextInfo) {
    let mut loaded =
        collect_instruction_files_from_dirs(project_dir, global_agents_md, global_rayu_md);

    if loaded.contents.is_empty() {
        (None, loaded.info)
    } else if loaded.contents.len() == 1 {
        (Some(loaded.contents.remove(0)), loaded.info)
    } else {
        // Several files loaded: state how they combine so conflicts resolve
        // predictably. Load order is unchanged (project before global, and
        // within a scope AGENTS.md, CLAUDE.md, RAYU.md, .rayu/RAYU.md, RAYU.local.md).
        loaded
            .contents
            .insert(0, INSTRUCTION_PRECEDENCE_NOTE.to_string());
        (Some(loaded.contents.join("\n\n")), loaded.info)
    }
}

/// Load optional prompt overlay markdown from ~/.rayu/ and ./.rayu/
pub(super) fn load_prompt_overlay_files_from_dir(
    working_dir: Option<&Path>,
) -> (Option<String>, usize) {
    let mut contents = vec![];
    let mut total_chars = 0usize;

    let load_file = |path: &Path, label: &str| -> Option<(String, usize)> {
        if path.exists() {
            match std::fs::read_to_string(path) {
                Ok(content) => {
                    let raw_size = content.len();
                    let formatted = format!("# {}\n\n{}", label, content.trim());
                    Some((formatted, raw_size))
                }
                Err(err) => {
                    crate::logging::debug(&format!(
                        "Failed to read prompt overlay {}: {err}",
                        path.display()
                    ));
                    None
                }
            }
        } else {
            None
        }
    };

    let project_dir = working_dir.unwrap_or(Path::new("."));
    let project_overlay = project_dir.join(".rayu").join("prompt-overlay.md");
    let project_trusted = crate::config::Config::is_project_prompts_trusted(project_dir);
    let mut loaded_project = false;
    if project_trusted {
        if let Some((content, size)) = load_file(
            &project_overlay,
            "Project Prompt Overlay (.rayu/prompt-overlay.md)",
        ) {
            total_chars += size;
            contents.push(content);
            loaded_project = true;
        }
    } else if project_overlay.exists() {
        crate::logging::info(&format!(
            "Skipping untrusted project prompt overlay at {} (trust workspace in [security] config to enable)",
            project_overlay.display()
        ));
    }

    if let Ok(global_overlay) = crate::storage::rayu_dir().map(|dir| dir.join("prompt-overlay.md"))
        && !(loaded_project && same_canonical_path(&project_overlay, &global_overlay))
        && let Some((content, size)) = load_file(
            &global_overlay,
            "Global Prompt Overlay (~/.rayu/prompt-overlay.md)",
        )
    {
        total_chars += size;
        contents.push(content);
    }

    if contents.is_empty() {
        (None, 0)
    } else {
        (Some(contents.join("\n\n")), total_chars)
    }
}

/// Load optional preferred-tool guidance from ~/.rayu/ and ./.rayu/
pub(super) fn load_preferred_tools_files_from_dir(
    working_dir: Option<&Path>,
) -> (Option<String>, usize) {
    let mut contents = vec![];
    let mut total_chars = 0usize;

    let load_file = |path: &Path, label: &str| -> Option<(String, usize)> {
        if path.exists() {
            match std::fs::read_to_string(path) {
                Ok(content) => {
                    let raw_size = content.len();
                    let formatted = format!("# {}\n\n{}", label, content.trim());
                    Some((formatted, raw_size))
                }
                Err(err) => {
                    crate::logging::debug(&format!(
                        "Failed to read prompt overlay {}: {err}",
                        path.display()
                    ));
                    None
                }
            }
        } else {
            None
        }
    };

    let project_dir = working_dir.unwrap_or(Path::new("."));
    let project_preferred_tools = project_dir.join(".rayu").join("preferred-tools.md");
    let project_trusted = crate::config::Config::is_project_prompts_trusted(project_dir);
    let mut loaded_project = false;
    if project_trusted {
        if let Some((content, size)) = load_file(
            &project_preferred_tools,
            "Project Preferred Tools (.rayu/preferred-tools.md)",
        ) {
            total_chars += size;
            contents.push(content);
            loaded_project = true;
        }
    } else if project_preferred_tools.exists() {
        crate::logging::info(&format!(
            "Skipping untrusted project preferred-tools override at {} (trust workspace in [security] config to enable)",
            project_preferred_tools.display()
        ));
    }

    if let Ok(global_preferred_tools) =
        crate::storage::rayu_dir().map(|dir| dir.join("preferred-tools.md"))
        && !(loaded_project
            && same_canonical_path(&project_preferred_tools, &global_preferred_tools))
        && let Some((content, size)) = load_file(
            &global_preferred_tools,
            "Global Preferred Tools (~/.rayu/preferred-tools.md)",
        )
    {
        total_chars += size;
        contents.push(content);
    }

    if contents.is_empty() {
        (None, 0)
    } else {
        (Some(contents.join("\n\n")), total_chars)
    }
}
