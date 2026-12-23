use anyhow::Result;
use std::path::Path;

/// Windows refuses to start a program without a trusted signature while Smart
/// App Control is on. Switching to such a version would leave no working rayu.
#[cfg(windows)]
pub(super) fn ensure_windows_allows(binary: &Path) -> Result<()> {
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    let started = Command::new(binary)
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .status();
    match started {
        Ok(_) => Ok(()),
        Err(error) => app_control_result(&error),
    }
}

#[cfg(not(windows))]
pub(super) fn ensure_windows_allows(_binary: &Path) -> Result<()> {
    Ok(())
}

/// The first sentence is what the one-line update notices show.
#[cfg(any(windows, test))]
fn app_control_result(error: &std::io::Error) -> Result<()> {
    const ERROR_SYSTEM_INTEGRITY_POLICY_VIOLATION: i32 = 4551;
    if error.raw_os_error() != Some(ERROR_SYSTEM_INTEGRITY_POLICY_VIOLATION) {
        return Ok(());
    }
    anyhow::bail!(
        "Windows blocked the update: turn off Smart App Control. \
         This version of rayu keeps working.\n\
         Windows Security > App & browser control > Smart App Control settings > Off\n\
         Windows then stops protecting all apps, and older Windows 11 versions cannot turn it on again.\n\
         After that, run: rayu update"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use rayucode_update_core::summarize_update_error;

    #[test]
    fn an_update_that_windows_blocks_is_refused_with_the_steps() {
        let error = app_control_result(&std::io::Error::from_raw_os_error(4551))
            .expect_err("Smart App Control must stop the switch to the new version");
        let text = format!("{error:#}");
        assert!(text.contains("Smart App Control settings > Off"));
        assert!(text.contains("keeps working"));
        assert_eq!(
            summarize_update_error(&text),
            "Windows blocked the update: turn off Smart App Control"
        );

        // Other start problems are not about signatures and never stop an update.
        assert!(app_control_result(&std::io::Error::from_raw_os_error(2)).is_ok());
    }
}
