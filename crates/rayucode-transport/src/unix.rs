pub use tokio::net::UnixListener as Listener;
pub use tokio::net::UnixStream as Stream;
pub use tokio::net::unix::OwnedReadHalf as ReadHalf;
pub use tokio::net::unix::OwnedWriteHalf as WriteHalf;

pub use std::os::unix::net::UnixStream as SyncStream;

pub fn is_socket_path(path: &std::path::Path) -> bool {
    path.exists()
}

pub fn remove_socket(path: &std::path::Path) {
    let _ = std::fs::remove_file(path);
}

/// Create a connected pair of UnixStreams (for in-process bridging).
pub fn stream_pair() -> std::io::Result<(Stream, Stream)> {
    Stream::pair()
}

/// Verify that the connected Unix socket peer belongs to the same effective
/// UID as this process (SEC-2). Rejects cross-user connections even if a
/// socket's parent directory permissions were loosened externally.
pub fn verify_peer_same_uid(stream: &Stream) -> std::io::Result<()> {
    let cred = stream.peer_cred()?;
    let my_uid = unsafe { libc::geteuid() };
    if cred.uid() != my_uid {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!(
                "refusing local IPC connection from uid {} (expected {})",
                cred.uid(),
                my_uid
            ),
        ));
    }
    Ok(())
}

/// Verify that `socket_path`'s parent directory is a real directory (not a
/// symlink), owned by the current effective UID, and not group/world writable
/// before binding a local IPC socket (SEC-2).
pub fn verify_private_socket_dir(socket_path: &std::path::Path) -> std::io::Result<()> {
    use std::os::unix::fs::MetadataExt;
    let Some(parent) = socket_path.parent() else {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "socket path has no parent directory",
        ));
    };
    let meta = std::fs::symlink_metadata(parent)?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!(
                "refusing to bind socket in symlink or non-directory {}",
                parent.display()
            ),
        ));
    }
    let my_uid = unsafe { libc::geteuid() };
    if meta.uid() != my_uid {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!(
                "refusing to bind socket in directory {} owned by uid {} (expected {})",
                parent.display(),
                meta.uid(),
                my_uid
            ),
        ));
    }
    let mode = meta.mode() & 0o777;
    if mode & 0o022 != 0 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!(
                "refusing to bind socket in group/world-writable directory {} (mode {:04o})",
                parent.display(),
                mode
            ),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// The Unix side had no tests at all, so the API the bridge depends on was
    /// only ever checked indirectly. These pin the same shape the Windows
    /// implementation is checked against, so a future change to either cannot
    /// quietly diverge in what callers can rely on.
    #[tokio::test]
    async fn a_listener_accepts_and_round_trips_bytes() {
        let dir = std::env::temp_dir().join(format!("rayucode-transport-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let path = dir.join("round-trip.sock");
        remove_socket(&path);

        let listener = Listener::bind(&path).expect("bind");
        assert!(is_socket_path(&path), "a bound socket path should exist");

        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.expect("accept");
            let mut buf = [0u8; 5];
            stream.read_exact(&mut buf).await.expect("read");
            stream.write_all(b"pong\n").await.expect("write");
            buf
        });

        let mut client = Stream::connect(&path).await.expect("connect");
        client.write_all(b"ping\n").await.expect("write");
        let mut reply = [0u8; 5];
        client.read_exact(&mut reply).await.expect("read");

        assert_eq!(&server.await.expect("server task"), b"ping\n");
        assert_eq!(&reply, b"pong\n");

        remove_socket(&path);
        assert!(
            !is_socket_path(&path),
            "remove_socket should unlink the path"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_stream_pair_is_connected_in_both_directions() {
        let (mut a, mut b) = stream_pair().expect("pair");
        a.write_all(b"ab").await.expect("write a");
        let mut seen = [0u8; 2];
        b.read_exact(&mut seen).await.expect("read b");
        assert_eq!(&seen, b"ab");

        b.write_all(b"ba").await.expect("write b");
        a.read_exact(&mut seen).await.expect("read a");
        assert_eq!(&seen, b"ba");
    }

    #[test]
    fn an_absent_path_is_not_a_socket() {
        assert!(!is_socket_path(std::path::Path::new(
            "/nonexistent/rayucode-transport-absent.sock"
        )));
    }

    /// `remove_socket` is called on paths that may not exist, so it must not
    /// panic or report failure.
    #[test]
    fn removing_an_absent_socket_is_a_no_op() {
        remove_socket(std::path::Path::new(
            "/nonexistent/rayucode-transport-absent.sock",
        ));
    }

    #[tokio::test]
    async fn verify_peer_same_uid_accepts_same_user_stream_pair() {
        let (a, _b) = stream_pair().expect("pair");
        verify_peer_same_uid(&a).expect("same-user stream must be accepted");
    }

    #[test]
    fn verify_private_socket_dir_enforces_owner_only_non_symlink_dir() {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!(
            "rayucode-transport-sec2-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let private_dir = root.join("private");
        std::fs::create_dir_all(&private_dir).unwrap();
        std::fs::set_permissions(&private_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        verify_private_socket_dir(&private_dir.join("rayu.sock"))
            .expect("0700 owner directory should pass");

        let loose_dir = root.join("loose");
        std::fs::create_dir_all(&loose_dir).unwrap();
        std::fs::set_permissions(&loose_dir, std::fs::Permissions::from_mode(0o777)).unwrap();
        let err = verify_private_socket_dir(&loose_dir.join("rayu.sock"))
            .expect_err("world-writable directory must be rejected");
        assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);

        let link_dir = root.join("link");
        std::os::unix::fs::symlink(&private_dir, &link_dir).unwrap();
        let err = verify_private_socket_dir(&link_dir.join("rayu.sock"))
            .expect_err("symlinked socket directory must be rejected");
        assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);

        let _ = std::fs::remove_dir_all(&root);
    }
}
