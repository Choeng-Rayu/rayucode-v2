//! Carries the tool settings of open chats over to the next version of the
//! engine.
//!
//! Apps register their own tools, and limits on the built-in ones, for each
//! chat. The engine keeps those settings in memory only, so an upgrade used to
//! be refused for as long as any app had a chat open.
use anyhow::{Context, Result};
use std::path::{Path, PathBuf};

/// Tells the new version where the settings are.
const FILE_ENV: &str = "RAYU_UPGRADE_TOOL_SETTINGS";

/// The settings on their way to the new version. Dropping it takes them back:
/// this process is still running, so there is no new version.
pub(super) struct Handover(Option<PathBuf>);

impl Handover {
    /// A failure to write refuses the upgrade. Continuing without the settings
    /// would lift limits that an app has set.
    pub(super) fn write(request_id: &str, is_open: impl Fn(&str) -> bool) -> Result<Self> {
        let settings = crate::tool::sdk::settings_to_hand_over(is_open);
        if settings.is_empty() {
            return Ok(Self(None));
        }
        let path = super::durable_state::state_path("upgrade-tool-settings", request_id);
        crate::storage::write_json_secret(&path, &settings)
            .context("could not keep the tool settings of the open chats")?;
        Ok(Self(Some(path)))
    }

    pub(super) fn announce_to(&self, command: &mut std::process::Command) {
        match &self.0 {
            Some(path) => command.env(FILE_ENV, path),
            None => command.env_remove(FILE_ENV),
        };
    }
}

impl Drop for Handover {
    fn drop(&mut self) {
        if let Some(path) = &self.0 {
            remove(path);
        }
    }
}

/// Continue with what the version before this one has left. Runs once at start,
/// before the first connection.
pub(super) fn take_over() {
    let Some(path) = std::env::var_os(FILE_ENV).map(PathBuf::from) else {
        return;
    };
    crate::env::remove_var(FILE_ENV);
    match crate::storage::read_json(&path) {
        Ok(settings) => crate::tool::sdk::take_over(settings),
        Err(error) => crate::logging::error(&format!(
            "The tool settings of the open chats did not survive the upgrade: {error:#}"
        )),
    }
    remove(&path);
}

fn remove(path: &Path) {
    if let Err(error) = std::fs::remove_file(path)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        crate::logging::warn(&format!("Could not remove {}: {error}", path.display()));
    }
}

#[cfg(test)]
#[path = "upgrade_handover_tests.rs"]
mod tests;
