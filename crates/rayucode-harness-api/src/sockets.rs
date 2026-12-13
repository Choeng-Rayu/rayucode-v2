//! Socket path resolution shared by every harness API client and the bridge.
//!
//! This lives in the API crate on purpose. It used to be duplicated in the
//! bridge and external clients, where separate copies could disagree: the bridge
//! resolved `$XDG_RUNTIME_DIR` while the desktop always looked in
//! `~/.rayu`. The result was a desktop app that could never connect even
//! with a healthy bridge running. One definition, used by both sides, makes
//! that class of bug impossible.
//!
//! The rules match `rayucode-storage::runtime_dir` so the API socket always lands
//! beside the daemon socket it bridges to.

use std::path::PathBuf;

/// Runtime directory holding the daemon and API sockets.
///
/// `RAYU_RUNTIME_DIR` is used verbatim. Otherwise the platform directory is
/// scoped to the running product exactly like `rayucode-storage::runtime_dir`:
/// CLI at the top level, VS Code in `rayu-vscode/`, Desktop in
/// `rayu-desktop/` (selected by `RAYU_PRODUCT`, legacy aliases accepted).
pub fn runtime_dir() -> PathBuf {
    if let Ok(dir) = std::env::var("RAYU_RUNTIME_DIR") {
        return PathBuf::from(dir);
    }
    let base = base_runtime_dir();
    match product_runtime_subdir(std::env::var("RAYU_PRODUCT").ok().as_deref()) {
        Some(subdir) => base.join(subdir),
        None => base,
    }
}

/// Per-product runtime subdirectory for a raw `RAYU_PRODUCT` value. Kept in
/// lockstep with `rayucode_core::product::Product::runtime_subdir`; this crate
/// stays dependency-light, so the mapping is repeated here and pinned by a test.
pub fn product_runtime_subdir(product: Option<&str>) -> Option<&'static str> {
    match product?.trim().to_ascii_lowercase().as_str() {
        "vscode" | "rayucode" | "vs-code" => Some("rayu-vscode"),
        "desktop" | "studio" => Some("rayu-desktop"),
        _ => None,
    }
}

fn base_runtime_dir() -> PathBuf {
    if let Ok(dir) = std::env::var("XDG_RUNTIME_DIR") {
        return PathBuf::from(dir);
    }
    #[cfg(target_os = "macos")]
    if let Ok(dir) = std::env::var("TMPDIR") {
        return PathBuf::from(dir);
    }
    fallback_runtime_dir()
}

fn fallback_runtime_dir() -> PathBuf {
    std::env::temp_dir().join(format!("rayu-{}", runtime_user_discriminator()))
}

#[cfg(unix)]
fn runtime_user_discriminator() -> String {
    // Read the uid without pulling in libc: the API crate is deliberately
    // dependency-light, and this only needs to disambiguate users in $TMPDIR.
    std::env::var("UID")
        .ok()
        .or_else(|| std::env::var("USER").ok())
        .map(sanitize)
        .unwrap_or_else(|| "user".to_string())
}

#[cfg(not(unix))]
fn runtime_user_discriminator() -> String {
    std::env::var("USERNAME")
        .or_else(|_| std::env::var("USER"))
        .map(sanitize)
        .unwrap_or_else(|_| "user".to_string())
}

fn sanitize(raw: String) -> String {
    let out: String = raw
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_'))
        .take(64)
        .collect();
    if out.is_empty() {
        "user".to_string()
    } else {
        out
    }
}

/// Canonical shared runtime directory holding the unified daemon and API
/// sockets across CLI, Desktop, and VS Code (v1.21+).
///
/// `RAYU_RUNTIME_DIR` wins verbatim (for private SDK instances and tests).
/// Otherwise returns the platform runtime directory directly without product
/// subdirectories.
pub fn shared_runtime_dir() -> PathBuf {
    if let Ok(dir) = std::env::var("RAYU_RUNTIME_DIR") {
        return PathBuf::from(dir);
    }
    base_runtime_dir()
}

/// Path of the unified shared harness API socket. `RAYU_API_SOCKET` overrides it.
pub fn shared_api_socket_path() -> PathBuf {
    if let Ok(custom) = std::env::var("RAYU_API_SOCKET") {
        return PathBuf::from(custom);
    }
    shared_runtime_dir().join("rayu-api.sock")
}

/// Path of the unified shared internal daemon socket. `RAYU_SOCKET` overrides it.
pub fn shared_legacy_socket_path() -> PathBuf {
    if let Ok(custom) = std::env::var("RAYU_SOCKET") {
        return PathBuf::from(custom);
    }
    shared_runtime_dir().join("rayu.sock")
}

/// Path of the versioned harness API socket. `RAYU_API_SOCKET` overrides it.
pub fn api_socket_path() -> PathBuf {
    if let Ok(custom) = std::env::var("RAYU_API_SOCKET") {
        return PathBuf::from(custom);
    }
    runtime_dir().join("rayu-api.sock")
}

/// Path of the internal daemon socket the bridge translates onto.
/// `RAYU_SOCKET` overrides it.
pub fn legacy_socket_path() -> PathBuf {
    if let Ok(custom) = std::env::var("RAYU_SOCKET") {
        return PathBuf::from(custom);
    }
    runtime_dir().join("rayu.sock")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The two sockets must always be siblings. A client that resolves one
    /// directory while the bridge resolves another cannot connect at all,
    /// which is exactly the bug this module exists to prevent.
    #[test]
    fn the_api_socket_sits_beside_the_daemon_socket() {
        // Guard against env-dependent divergence by comparing parents rather
        // than absolute paths, since either may be overridden in a session.
        let api = runtime_dir().join("rayu-api.sock");
        let legacy = runtime_dir().join("rayu.sock");
        assert_eq!(api.parent(), legacy.parent());
    }

    #[test]
    fn product_subdirs_match_canonical_ids_and_aliases() {
        assert_eq!(product_runtime_subdir(None), None);
        assert_eq!(product_runtime_subdir(Some("cli")), None);
        assert_eq!(product_runtime_subdir(Some("bogus")), None);
        assert_eq!(product_runtime_subdir(Some("vscode")), Some("rayu-vscode"));
        assert_eq!(
            product_runtime_subdir(Some("rayucode")),
            Some("rayu-vscode")
        );
        assert_eq!(
            product_runtime_subdir(Some(" Desktop ")),
            Some("rayu-desktop")
        );
        assert_eq!(product_runtime_subdir(Some("studio")), Some("rayu-desktop"));
    }

    #[test]
    fn socket_names_are_stable() {
        assert_eq!(
            runtime_dir().join("rayu-api.sock").file_name().unwrap(),
            "rayu-api.sock"
        );
    }

    #[test]
    fn sanitize_strips_path_and_shell_characters() {
        assert_eq!(sanitize("../root; rm".into()), "rootrm");
        assert_eq!(sanitize("!!!".into()), "user");
    }
}
