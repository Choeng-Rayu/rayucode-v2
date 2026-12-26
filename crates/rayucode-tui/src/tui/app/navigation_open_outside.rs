//! Opening a clicked path that the Right Side Panel cannot show as text.
//!
//! The AI chooses the paths in a chat, so a click must never start a program.
//! Pictures, documents and media go to the app that displays them. Folders,
//! archives, programs and unknown files are only shown in the file manager.

use crate::tui::app::{App, helpers};
use std::io;
use std::path::{Path, PathBuf};

#[cfg(target_os = "macos")]
const FILE_MANAGER: &str = "Finder";
#[cfg(windows)]
const FILE_MANAGER: &str = "File Explorer";
#[cfg(not(any(target_os = "macos", windows)))]
const FILE_MANAGER: &str = "the file manager";

/// Whether the usual app for `path` only displays it. Office files that can run
/// macros by themselves (`.docm`, `.xlsm`) are not on the list.
pub(super) fn has_viewer(path: &Path) -> bool {
    const ENDINGS: &[&str] = &[
        "png", "jpg", "jpeg", "gif", "webp", "bmp", "tif", "tiff", "heic", "heif", "avif", "ico",
        "icns", "pdf", "epub", "rtf", "doc", "docx", "odt", "xls", "xlsx", "ods", "ppt", "pptx",
        "odp", "mp3", "wav", "m4a", "aac", "flac", "ogg", "opus", "mp4", "m4v", "mov", "webm",
        "mkv", "avi",
    ];
    path.extension()
        .and_then(|ending| ending.to_str())
        .is_some_and(|ending| {
            ENDINGS
                .iter()
                .any(|known| ending.eq_ignore_ascii_case(known))
        })
}

/// `path` as other programs understand it. On Windows, `canonicalize` returns
/// `\\?\C:\...`, which Explorer and `start` do not open.
fn for_other_programs(path: &Path) -> PathBuf {
    let Some(text) = path.to_str() else {
        return path.to_path_buf();
    };
    if let Some(share) = text.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{share}"));
    }
    PathBuf::from(text.strip_prefix(r"\\?\").unwrap_or(text))
}

/// Shows a file or folder in the file manager. This never starts it, not even
/// when it is a program.
fn show_in_file_manager(path: &Path) -> io::Result<()> {
    if crate::auth::browser_suppressed(false) {
        return Err(io::Error::other(
            "opening files/URLs is suppressed (NO_BROWSER/RAYU_NO_BROWSER or test harness)",
        ));
    }
    #[cfg(any(target_os = "macos", windows))]
    {
        use std::process::{Command, Stdio};
        #[cfg(target_os = "macos")]
        let mut command = Command::new("/usr/bin/open");
        #[cfg(target_os = "macos")]
        command.arg("-R").arg(path);
        #[cfg(windows)]
        let mut command = Command::new("explorer.exe");
        #[cfg(windows)]
        std::os::windows::process::CommandExt::raw_arg(
            &mut command,
            format!("/select,\"{}\"", path.display()),
        );
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        crate::platform::reap_detached(crate::platform::spawn_detached(&mut command)?);
        Ok(())
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let folder = if path.is_dir() {
            path
        } else {
            path.parent().unwrap_or(path)
        };
        open::that_detached(folder)
    }
}

impl App {
    /// Opens `path` in its viewer, or shows it in the file manager. `path` has to
    /// be canonical, so that a symbolic link cannot hide what it points to.
    pub(super) fn open_outside(&mut self, path: &Path) -> bool {
        let path = for_other_programs(path);
        let name = path
            .file_name()
            .map_or_else(|| path.to_string_lossy(), |name| name.to_string_lossy());
        let result = if path.is_file() && has_viewer(&path) {
            helpers::open_path_or_url_detached(&path).map(|()| format!("Opened {name}"))
        } else {
            show_in_file_manager(&path).map(|()| format!("Showed {name} in {FILE_MANAGER}"))
        };
        let notice = result.unwrap_or_else(|error| format!("Could not open {name}: {error}"));
        self.set_status_notice(notice);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_files_that_are_displayed_have_a_viewer() {
        for name in ["logo.png", "Report.PDF", "clip.mp4", "data.xlsx", "a b.jpg"] {
            assert!(has_viewer(Path::new(name)), "{name}");
        }
        for name in [
            "Evil.app",
            "run.command",
            "setup.exe",
            "install.bat",
            "app.zip",
            "disk.dmg",
            "macro.docm",
            "tool",
            "pdf",
        ] {
            assert!(!has_viewer(Path::new(name)), "{name}");
        }
    }

    #[test]
    fn windows_paths_lose_the_prefix_other_programs_do_not_know() {
        for (canonical, plain) in [
            (r"\\?\C:\work\logo.png", r"C:\work\logo.png"),
            (r"\\?\UNC\server\share\a.pdf", r"\\server\share\a.pdf"),
            ("/work/logo.png", "/work/logo.png"),
        ] {
            assert_eq!(for_other_programs(Path::new(canonical)), Path::new(plain));
        }
    }
}
