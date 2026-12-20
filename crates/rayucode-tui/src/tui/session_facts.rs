//! Centralized session "facts" formatting.
//!
//! Several surfaces (info widgets, the overscroll status line, and the compact
//! right-side fact stack) all want to show the same handful of facts: the model,
//! reasoning effort, context usage, the working directory, the provider, and so
//! on. Historically each surface formatted these independently, which led to
//! duplication and inconsistency (raw vs pretty model ids).
//!
//! This module is the single source of truth for compact fact formatting
//! (`pretty_model`, `dir_label`, and related helpers).

/// Render `claude-opus-4-8` as `Opus 4.8`, `gpt-5.5` as `GPT-5.5`, etc. Single
/// source of truth for the human-friendly model name across every compact UI
/// surface. The redundant `Claude ` family prefix is dropped: the provider
/// fact already says Claude/Anthropic, so the model reads as `Fable 5` or
/// `Sonnet 4.5` rather than `Claude Fable 5`.
pub(crate) fn pretty_model(model: &str) -> String {
    let pretty = crate::tui::app::helpers::model_names::pretty_model_display_name(model);
    match pretty.strip_prefix("Claude ") {
        Some(rest) if !rest.trim().is_empty() => rest.to_string(),
        _ => pretty,
    }
}

use std::path::PathBuf;
#[cfg(windows)]
use std::path::{Component, Path, Prefix};

pub(crate) fn home_directory() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|home| !home.is_empty())
        .map(PathBuf::from)
        .or_else(dirs::home_dir)
}

fn normalize_display_path(path: &str) -> String {
    let path = path.trim();
    #[cfg(windows)]
    let normalized = path.replace('\\', "/");
    #[cfg(not(windows))]
    let normalized = path.to_string();

    if normalized.is_empty() {
        return "/".to_string();
    }

    let trimmed = normalized.trim_end_matches('/');
    #[cfg(windows)]
    if trimmed.len() < normalized.len() && is_drive_root(&normalized) {
        return format!("{trimmed}/");
    }
    if trimmed.is_empty() {
        "/".to_string()
    } else {
        trimmed.to_string()
    }
}

#[cfg(windows)]
fn is_drive_root(path: &str) -> bool {
    let mut components = Path::new(path).components();
    matches!(
        components.next(),
        Some(Component::Prefix(prefix)) if matches!(prefix.kind(), Prefix::Disk(_))
    ) && matches!(components.next(), Some(Component::RootDir))
        && components.next().is_none()
}

fn home_relative_label(display: &str) -> Option<String> {
    let home = home_directory()?;
    let home = normalize_display_path(&home.to_string_lossy());
    if home == "/" {
        return None;
    }
    if display == home {
        return Some("~".to_string());
    }
    let rest = display.strip_prefix(&home)?;
    let rest = if home.ends_with('/') {
        rest
    } else {
        rest.strip_prefix('/')?
    };
    if rest.is_empty() {
        Some("~".to_string())
    } else {
        Some(format!("~/{rest}"))
    }
}

#[cfg(windows)]
fn windows_root(display: &str) -> Option<(&str, bool)> {
    let mut components = Path::new(display).components();
    let Component::Prefix(prefix) = components.next()? else {
        return None;
    };
    let is_drive = match prefix.kind() {
        Prefix::Disk(_) => {
            if !matches!(components.next(), Some(Component::RootDir)) {
                return None;
            }
            true
        }
        Prefix::UNC(_, _) => false,
        _ => return None,
    };
    Some((display.get(..prefix.as_os_str().len())?, is_drive))
}

/// Home-relative directory label, e.g. `/home/me/rayu` -> `~/rayu` and
/// `C:\Users\me\rayu` -> `~/rayu`. Does not shorten intermediate path segments.
pub(crate) fn dir_label(path: &str) -> String {
    let display = normalize_display_path(path);
    home_relative_label(&display).unwrap_or(display)
}

/// Compact home-relative directory label that elides intermediate segments,
/// e.g. `/home/me/a/b/c` -> `…/b/c` and `~/a/b/c` -> `~/…/c`. Used where space
/// is tight (status line, overscroll, compact fact stack).
pub(crate) fn dir_label_short(path: &str) -> Option<String> {
    if path.trim().trim_end_matches('/').is_empty() {
        return None;
    }
    let display = dir_label(path);
    #[cfg(windows)]
    if let Some(root) = windows_root(&display) {
        let (root, is_drive) = root;
        let tail = display[root.len()..].trim_start_matches('/');
        if tail.is_empty() {
            return Some(if is_drive {
                format!("{root}/")
            } else {
                root.to_string()
            });
        }
        let segs: Vec<&str> = tail.split('/').filter(|s| !s.is_empty()).collect();
        let short = if segs.len() <= 2 {
            format!("{root}/{}", segs.join("/"))
        } else {
            format!("{root}/…/{}/{}", segs[segs.len() - 2], segs[segs.len() - 1])
        };
        return Some(short);
    }
    let segs: Vec<&str> = display.split('/').filter(|s| !s.is_empty()).collect();
    let short = if display.starts_with('~') {
        if segs.len() <= 2 {
            display.clone()
        } else {
            format!("~/…/{}", segs[segs.len() - 1])
        }
    } else if display.starts_with('/') && segs.len() <= 2 {
        format!("/{}", segs.join("/"))
    } else if !display.starts_with('/') && segs.len() <= 2 {
        display.clone()
    } else {
        format!("…/{}/{}", segs[segs.len() - 2], segs[segs.len() - 1])
    };
    Some(short)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pretty_model_drops_redundant_claude_prefix() {
        assert_eq!(pretty_model("claude-opus-4-8"), "Opus 4.8");
        assert_eq!(pretty_model("claude-sonnet-4-5"), "Sonnet 4.5");
        assert_eq!(pretty_model("claude-fable-5"), "Fable 5");
        // Non-Claude ids are untouched.
        assert_eq!(pretty_model("gpt-5.5"), "GPT-5.5");
        assert_eq!(pretty_model("gemini-2.5-pro"), "Gemini 2.5 Pro");
    }

    #[test]
    fn dir_label_is_home_relative() {
        // Avoid depending on the real HOME by checking the non-home branch and
        // the trailing-slash normalization.
        assert_eq!(dir_label("/var/log/"), "/var/log");
        assert_eq!(dir_label("/"), "/");
        assert_eq!(dir_label("   "), "/");
    }

    #[test]
    fn dir_label_short_elides_middle_segments() {
        assert_eq!(dir_label_short("/a/b"), Some("/a/b".to_string()));
        assert_eq!(dir_label_short("/a/b/c/d"), Some("…/c/d".to_string()));
        assert_eq!(dir_label_short(""), None);
    }

    #[cfg(windows)]
    #[test]
    fn windows_dir_labels_preserve_drive_and_unc_roots() {
        assert_eq!(dir_label("Q:\\"), "Q:/");
        assert_eq!(dir_label_short("Q:\\"), Some("Q:/".to_string()));
        assert_eq!(dir_label("Q:\\workspace\\app\\"), "Q:/workspace/app");
        assert_eq!(
            dir_label_short("Q:\\workspace\\app"),
            Some("Q:/workspace/app".to_string())
        );
        assert_eq!(
            dir_label_short("Q:\\workspace\\deep\\app"),
            Some("Q:/…/deep/app".to_string())
        );
        assert_eq!(
            dir_label("\\\\rayu-label-server\\share\\"),
            "//rayu-label-server/share"
        );
        assert_eq!(
            dir_label_short("\\\\rayu-label-server\\share"),
            Some("//rayu-label-server/share".to_string())
        );
        assert_eq!(
            dir_label("\\\\rayu-label-server\\share\\team\\repo\\"),
            "//rayu-label-server/share/team/repo"
        );
        assert_eq!(
            dir_label_short("\\\\rayu-label-server\\share\\team\\repo\\nested"),
            Some("//rayu-label-server/share/…/repo/nested".to_string())
        );
    }

    #[cfg(not(windows))]
    #[test]
    fn unix_dir_labels_preserve_backslash_literals() {
        assert_eq!(dir_label("/var/log\\app/"), "/var/log\\app");
        assert_eq!(
            dir_label_short("/var/log\\app"),
            Some("/var/log\\app".to_string())
        );
        assert_eq!(dir_label("/a//b/"), "/a//b");
        assert_eq!(dir_label("Q:foo"), "Q:foo");
    }

    #[cfg(windows)]
    #[test]
    fn windows_dir_labels_use_native_home_boundaries_and_compaction() {
        let home = home_directory().expect("native home directory");
        let home_text = home.to_string_lossy();
        assert_eq!(dir_label(&home_text), "~");
        assert_eq!(dir_label_short(&home_text), Some("~".to_string()));

        let sub = home.join("rayucode");
        assert_eq!(dir_label(&sub.to_string_lossy()), "~/rayucode");
        assert_eq!(
            dir_label_short(&sub.to_string_lossy()),
            Some("~/rayucode".to_string())
        );

        let trimmed = home_text.trim_end_matches(['\\', '/']);
        let mixed = format!("{trimmed}/one\\two");
        assert_eq!(dir_label(&mixed), "~/one/two");
        assert_eq!(dir_label_short(&mixed), Some("~/…/two".to_string()));

        let sibling = format!("{trimmed}2\\rayucode");
        let expected = sibling.replace('\\', "/");
        assert_eq!(dir_label(&sibling), expected);
        assert!(!dir_label_short(&sibling).unwrap().starts_with('~'));
    }
}
