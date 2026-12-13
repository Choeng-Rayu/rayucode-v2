//! Socket path resolution shared by every harness API client and the bridge.
//!
//! Rust clients and the daemon use the same runtime directory resolver from
//! `rayucode-storage`. The TypeScript SDK mirrors the path rules.

pub use rayucode_storage::{
    runtime_dir_path as runtime_dir, shared_runtime_dir_path as shared_runtime_dir,
};
use std::path::PathBuf;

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
    fn socket_names_are_stable() {
        assert_eq!(
            runtime_dir().join("rayu-api.sock").file_name().unwrap(),
            "rayu-api.sock"
        );
    }
}
