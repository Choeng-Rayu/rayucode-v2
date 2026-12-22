//! Decides when to show the "Trust this folder?" screen and saves the answer.

use anyhow::Result;
use std::io::IsTerminal;
use std::path::{Path, PathBuf};

use crate::config::Config;
use crate::folder_trust::{FolderTrustAnswer, FolderTrustPrompt, ask};

use super::args::Args;

/// For scripts that drive the TUI and cannot answer.
const TRUST_ENV: &str = "RAYU_TRUST_FOLDER";

/// Project files that start a program or replace instructions by themselves.
const ACTIVE_FILES: [&str; 7] = [
    ".mcp.json",
    ".rayu/mcp.json",
    ".claude/mcp.json",
    ".rayu/system-prompt.md",
    ".rayu/swarm-prompt.md",
    ".rayu/prompt-overlay.md",
    ".rayu/preferred-tools.md",
];

/// Returns `Ok(false)` when the user chose to exit.
pub(crate) fn ensure_folder_trusted(args: &Args) -> Result<bool> {
    let interactive = std::io::stdin().is_terminal() && std::io::stdout().is_terminal();
    let continues_earlier_launch = args.fresh_spawn
        || args.resume.is_some()
        || args.onboarding_sim
        || std::env::var_os("RAYU_RESUMING").is_some();
    // The folder is on another machine, where this check does not apply.
    let remote = args.remote_working_dir.is_some() || std::env::var_os("RAYU_SSH_REMOTE").is_some();
    let skipped_by_env = std::env::var(TRUST_ENV).is_ok_and(|value| value == "1");
    if !interactive || continues_earlier_launch || remote || skipped_by_env {
        return Ok(true);
    }

    let cwd = std::env::current_dir()?;
    if Config::is_project_prompts_trusted(&cwd) {
        return Ok(true);
    }
    let prompt = FolderTrustPrompt {
        path: cwd.display().to_string(),
        session_only: is_home_or_above(&cwd, dirs::home_dir()),
        active_files: active_files(&cwd),
    };
    // The launch gate may still be asking the terminal for its colors on another
    // thread. Finish that first, or it can swallow the user's first key.
    crate::tui::theme_detect::init_theme_mode();
    if ask(&prompt)? == FolderTrustAnswer::Exit {
        return Ok(false);
    }
    if !prompt.session_only
        && let Err(err) = Config::trust_workspace(&cwd)
    {
        crate::logging::warn(&format!("Could not save folder trust: {err}"));
        super::output::stderr_info(format!(
            "Could not save your answer, so Rayu will ask again next time: {err}"
        ));
    }
    Ok(true)
}

/// Saving one of these would trust every project on the machine.
fn is_home_or_above(folder: &Path, home: Option<PathBuf>) -> bool {
    let canonical = |path: &Path| std::fs::canonicalize(path).unwrap_or_else(|_| path.into());
    let folder = canonical(folder);
    folder.parent().is_none() || home.is_some_and(|home| canonical(&home).starts_with(&folder))
}

fn active_files(folder: &Path) -> Vec<String> {
    ACTIVE_FILES
        .iter()
        .filter(|file| folder.join(file).is_file())
        .map(|file| file.to_string())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn home_and_its_parents_are_never_saved_but_projects_are() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        let project = home.join("app");
        std::fs::create_dir_all(&project).unwrap();
        assert!(is_home_or_above(&home, Some(home.clone())));
        assert!(is_home_or_above(root.path(), Some(home.clone())));
        assert!(is_home_or_above(Path::new("/"), None));
        assert!(!is_home_or_above(&project, Some(home)));
    }

    #[test]
    fn lists_only_files_that_act_by_themselves() {
        let project = tempfile::tempdir().unwrap();
        std::fs::write(project.path().join("README.md"), "hi").unwrap();
        assert!(active_files(project.path()).is_empty());
        std::fs::create_dir(project.path().join(".rayu")).unwrap();
        std::fs::write(project.path().join(".mcp.json"), "{}").unwrap();
        std::fs::write(project.path().join(".rayu/system-prompt.md"), "x").unwrap();
        assert_eq!(
            active_files(project.path()),
            [".mcp.json", ".rayu/system-prompt.md"]
        );
    }
}
