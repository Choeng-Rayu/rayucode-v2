//! The `<channel>/rayu` links that start an installed version.
//!
//! A channel is a folder with a link inside: `stable/rayu -> versions/<v>/rayu`.
//! RayuCode Desktop and the VS Code extension share this store. They used to make
//! the channel itself a link to `versions/<v>`, and could not move a channel that
//! was a folder. Publishing `stable/rayu` through their link replaced the program
//! of that version with a link to itself, so nothing could start it any more.

use crate::{binary_name, binary_stem, builds_dir, storage, version_binary_path};
use anyhow::Result;
use std::path::PathBuf;

/// Point `<channel>/rayu` at an installed version.
pub(crate) fn update_channel_symlink(channel: &str, version: &str) -> Result<PathBuf> {
    let target = version_binary_path(version)?;
    if !target.exists() {
        anyhow::bail!("Version binary not found at {:?}", target);
    }
    let channel_dir = builds_dir()?.join(channel);
    #[cfg(unix)]
    if channel_dir.is_symlink() {
        // Removes the link, not the version it points to.
        std::fs::remove_file(&channel_dir)?;
    }
    storage::ensure_dir(&channel_dir)?;

    let link_path = channel_dir.join(binary_name());
    let temp = channel_dir.join(format!(
        ".{}-{}-{}",
        binary_stem(),
        channel,
        std::process::id()
    ));
    crate::platform_support::atomic_symlink_swap(&target, &link_path, &temp)?;

    Ok(link_path)
}

/// Make the channels start the versions that their markers name, and return the
/// channels that had to be changed.
///
/// The apps always move the markers, so an engine they start can finish what an
/// app version with the problem above left half done. Without it, `rayu` breaks
/// once the app cleans up the version that the untouched channel still starts.
/// On Windows a channel holds a copy and the `rayu` command does not use it.
#[cfg(unix)]
pub fn repair_channel_links() -> Result<Vec<&'static str>> {
    let mut repaired = Vec::new();
    for (channel, version) in [
        ("stable", crate::read_stable_version()?),
        ("shared-server", crate::read_shared_server_version()?),
    ] {
        let Some(version) = version else { continue };
        let target = version_binary_path(&version)?;
        let channel_dir = builds_dir()?.join(channel);
        let starts_target = !channel_dir.is_symlink()
            && std::fs::read_link(channel_dir.join(binary_name())).is_ok_and(|link| link == target);
        if starts_target || !target.is_file() {
            continue;
        }
        update_channel_symlink(channel, &version)?;
        repaired.push(channel);
    }
    Ok(repaired)
}

#[cfg(not(unix))]
pub fn repair_channel_links() -> Result<Vec<&'static str>> {
    Ok(Vec::new())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::tests::with_temp_rayu_home;
    use crate::{
        install_binary_at_version, shared_server_version_file, stable_version_file,
        update_shared_server_symlink, update_stable_symlink,
    };
    use std::os::unix::fs::symlink;

    const CHANNELS: [&str; 2] = ["stable", "shared-server"];

    fn install(version: &str) -> PathBuf {
        let source = std::env::current_exe().expect("test program");
        install_binary_at_version(&source, version).expect("install version")
    }

    /// The layout that Desktop and the VS Code extension used to write.
    fn publish_like_old_app(version: &str) {
        let builds = builds_dir().expect("builds dir");
        for channel in CHANNELS {
            symlink(format!("versions/{version}"), builds.join(channel)).expect("channel link");
        }
        set_markers(version);
    }

    fn set_markers(version: &str) {
        for marker in [stable_version_file(), shared_server_version_file()] {
            std::fs::write(marker.expect("marker path"), version).expect("write marker");
        }
    }

    fn assert_channels_start(program: &PathBuf) {
        assert!(!program.is_symlink(), "the program itself must stay a file");
        for channel in CHANNELS {
            let dir = builds_dir().expect("builds dir").join(channel);
            assert!(!dir.is_symlink(), "{channel} must be a folder");
            let link = std::fs::read_link(dir.join(binary_name())).expect("link in the folder");
            assert_eq!(&link, program, "{channel}");
        }
    }

    #[test]
    fn publishing_the_version_the_app_already_uses_keeps_its_program() {
        with_temp_rayu_home(|| {
            let program = install("3.1.0");
            publish_like_old_app("3.1.0");

            update_shared_server_symlink("3.1.0").expect("publish shared-server");
            update_stable_symlink("3.1.0").expect("publish stable");

            assert_channels_start(&program);
        });
    }

    #[test]
    fn a_failed_publish_leaves_the_channel_as_it_was() {
        with_temp_rayu_home(|| {
            install("3.1.0");
            publish_like_old_app("3.1.0");

            update_stable_symlink("9.9.9").expect_err("version is not installed");

            let stable = builds_dir().expect("builds dir").join("stable");
            assert!(stable.join(binary_name()).is_file());
        });
    }

    #[test]
    fn repair_turns_the_app_links_into_folders_once() {
        with_temp_rayu_home(|| {
            let program = install("3.1.0");
            publish_like_old_app("3.1.0");

            assert_eq!(repair_channel_links().expect("repair"), CHANNELS);
            assert_channels_start(&program);
            assert!(repair_channel_links().expect("second repair").is_empty());
        });
    }

    #[test]
    fn repair_moves_a_folder_that_the_app_could_not_update() {
        with_temp_rayu_home(|| {
            install("3.1.0");
            update_shared_server_symlink("3.1.0").expect("publish shared-server");
            update_stable_symlink("3.1.0").expect("publish stable");
            let program = install("3.2.0");
            set_markers("3.2.0");

            assert_eq!(repair_channel_links().expect("repair"), CHANNELS);
            assert_channels_start(&program);
        });
    }

    #[test]
    fn repair_never_points_a_channel_at_a_version_that_cannot_start() {
        with_temp_rayu_home(|| {
            let program = install("3.1.0");
            update_shared_server_symlink("3.1.0").expect("publish shared-server");
            update_stable_symlink("3.1.0").expect("publish stable");
            set_markers("9.9.9");
            assert!(repair_channel_links().expect("not installed").is_empty());

            let broken = version_binary_path("9.9.9").expect("version path");
            std::fs::create_dir_all(broken.parent().expect("folder")).expect("version folder");
            symlink(&broken, &broken).expect("a link to itself");
            assert!(repair_channel_links().expect("cannot start").is_empty());
            assert_channels_start(&program);
        });
    }
}
