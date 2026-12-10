//! Verified upgrade-candidate validation shared by `rayu serve` (`runtime_upgrade.rs`)
//! and `rayu api-bridge` (`rayucode-harness-api-server`) (`SEC-1`).
//!
//! Every runtime upgrade request MUST validate the candidate binary strictly
//! inside `<builds_dir>/versions/<strict_semver>/` with owner-only permissions,
//! no symlink escapes, native executable magic bytes, and a matching SHA-256
//! digest from `<version_dir>/.sha256` (or verified `managed-binary.json`)
//! **before** probing or executing the binary.

use anyhow::{Context, Result, bail, ensure};
use sha2::{Digest, Sha256};
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::time::SystemTime;

/// Per-version owner-only SHA-256 manifest written alongside verified binaries.
pub const MANAGED_SHA256_FILENAME: &str = ".sha256";

/// Identity and verified digest of an upgrade candidate inside the managed store.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifiedUpgradeCandidate {
    /// Canonical path to the native executable binary inside `<builds_dir>/versions/<version>/`.
    pub path: PathBuf,
    /// Strict semver version extracted from the parent directory name (`X.Y.Z`).
    pub version: String,
    /// Lowercase 64-character hex SHA-256 digest verified before execution.
    pub sha256: String,
    /// File length at verification time.
    pub len: u64,
    /// File modification timestamp at verification time.
    pub modified: SystemTime,
    #[cfg(unix)]
    /// Device + inode pair at verification time (TOCTOU protection).
    pub dev_inode: (u64, u64),
}

/// Parse strict `major.minor.patch` semver (accepts optional leading `v` for
/// comparison helpers; directory validation enforces bare `X.Y.Z` without `v`).
pub fn parse_strict_semver(value: &str) -> Result<(u64, u64, u64)> {
    let trimmed = value.trim().trim_start_matches('v');
    let mut parts = trimmed.split('.');
    let major_s = parts.next().context("missing version major")?;
    let minor_s = parts.next().context("missing version minor")?;
    let patch_s = parts.next().context("missing version patch")?;
    ensure!(parts.next().is_none(), "invalid semver version");
    ensure!(
        !major_s.is_empty()
            && !minor_s.is_empty()
            && !patch_s.is_empty()
            && major_s.bytes().all(|b| b.is_ascii_digit())
            && minor_s.bytes().all(|b| b.is_ascii_digit())
            && patch_s.bytes().all(|b| b.is_ascii_digit()),
        "invalid semver version"
    );
    Ok((major_s.parse()?, minor_s.parse()?, patch_s.parse()?))
}

/// Strictly validate a version directory name (`X.Y.Z`, digits and dots only, no `v`).
pub fn is_valid_version_dir_name(name: &str) -> bool {
    !name.starts_with('v')
        && !name.contains(['/', '\\', '\0'])
        && name.trim() == name
        && parse_strict_semver(name).is_ok()
}

/// Compute lowercase 64-char hex SHA-256 digest of a regular file.
pub fn sha256_file_hex(path: &Path) -> Result<String> {
    let mut file = std::fs::File::open(path)
        .with_context(|| format!("failed to open {} for SHA-256 verification", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    Ok(hex)
}

/// Write `<version_dir>/.sha256` atomically with `0o600` permissions on Unix.
pub fn write_version_sha256_manifest(version_dir: &Path, binary_path: &Path) -> Result<String> {
    use std::io::Write as _;
    let digest = sha256_file_hex(binary_path)?;
    let file_name = binary_path
        .file_name()
        .and_then(|n| n.to_str())
        .context("binary path has invalid filename")?;
    let manifest_path = version_dir.join(MANAGED_SHA256_FILENAME);
    let mut tmp = tempfile::NamedTempFile::new_in(version_dir)
        .with_context(|| format!("create temp .sha256 in {}", version_dir.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(tmp.path(), std::fs::Permissions::from_mode(0o600))?;
    }
    writeln!(tmp, "{digest}  {file_name}")?;
    tmp.as_file().sync_all()?;
    tmp.persist(&manifest_path)
        .map_err(|e| e.error)
        .with_context(|| format!("persist {}", manifest_path.display()))?;
    Ok(digest)
}

fn verify_owner_and_non_writable(path: &Path, meta: &std::fs::Metadata, label: &str) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let uid = unsafe { libc::geteuid() };
        ensure!(
            meta.uid() == uid || meta.uid() == 0,
            "{label} has a different owner: {}",
            path.display()
        );
        ensure!(
            meta.mode() & 0o022 == 0,
            "{label} is group/world writable: {}",
            path.display()
        );
    }
    #[cfg(not(unix))]
    {
        let _ = (path, meta, label);
    }
    Ok(())
}

fn is_valid_hex_sha256(raw: &str) -> bool {
    raw.len() == 64 && raw.bytes().all(|b| b.is_ascii_hexdigit())
}

fn parse_sha256_manifest_for_file(raw: &str, expected_file_name: &str) -> Option<String> {
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let Some(hash) = parts.next() else {
            continue;
        };
        if !is_valid_hex_sha256(hash) {
            continue;
        }
        match parts.next() {
            None => return Some(hash.to_ascii_lowercase()),
            Some(name) => {
                let normalized = name.trim_start_matches('*');
                if normalized == expected_file_name {
                    return Some(hash.to_ascii_lowercase());
                }
            }
        }
    }
    None
}

fn read_expected_sha256(
    builds_root: &Path,
    version_dir: &Path,
    binary_path: &Path,
    file_name: &str,
) -> Result<String> {
    let manifest_path = version_dir.join(MANAGED_SHA256_FILENAME);
    if let Ok(meta) = std::fs::symlink_metadata(&manifest_path) {
        ensure!(
            !meta.file_type().is_symlink() && meta.is_file(),
            "SHA-256 manifest must be a regular non-symlink file"
        );
        verify_owner_and_non_writable(&manifest_path, &meta, "SHA-256 manifest")?;
        let raw = std::fs::read_to_string(&manifest_path)
            .with_context(|| format!("read {}", manifest_path.display()))?;
        let digest = parse_sha256_manifest_for_file(&raw, file_name)
            .context("SHA-256 manifest does not contain a valid digest for candidate")?;
        return Ok(digest);
    }

    // Backward-compatible fallback: verified `managed-binary.json` written by
    // the Desktop/VS Code installer in the same builds root.
    let managed_json_path = builds_root.join("managed-binary.json");
    if let Ok(meta) = std::fs::symlink_metadata(&managed_json_path) {
        ensure!(
            !meta.file_type().is_symlink() && meta.is_file(),
            "managed-binary.json must be a regular non-symlink file"
        );
        verify_owner_and_non_writable(&managed_json_path, &meta, "managed-binary.json")?;
        let raw = std::fs::read_to_string(&managed_json_path)?;
        let parsed: serde_json::Value = serde_json::from_str(&raw)?;
        let record_path = parsed
            .get("binaryPath")
            .and_then(|v| v.as_str())
            .map(PathBuf::from)
            .and_then(|p| p.canonicalize().ok());
        let record_sha = parsed
            .get("sha256")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| is_valid_hex_sha256(s));
        if record_path.as_deref() == Some(binary_path)
            && let Some(digest) = record_sha
        {
            return Ok(digest.to_ascii_lowercase());
        }
    }

    bail!(
        "missing verified {} digest manifest for upgrade candidate",
        MANAGED_SHA256_FILENAME
    )
}

fn check_native_executable_magic(path: &Path) -> Result<()> {
    let mut magic = [0_u8; 4];
    std::fs::File::open(path)?.read_exact(&mut magic)?;
    #[cfg(windows)]
    {
        ensure!(
            magic[0] == b'M' && magic[1] == b'Z',
            "candidate is not a valid Windows PE executable"
        );
        Ok(())
    }
    #[cfg(not(windows))]
    {
        ensure!(
            matches!(
                magic,
                [0x7f, b'E', b'L', b'F']
                    | [0xcf, 0xfa, 0xed, 0xfe]
                    | [0xfe, 0xed, 0xfa, 0xcf]
                    | [0xca, 0xfe, 0xba, 0xbe]
                    | [0xbe, 0xba, 0xfe, 0xca]
            ),
            "candidate is not a supported native executable"
        );
        Ok(())
    }
}

fn is_allowed_binary_filename(name: &str) -> bool {
    if name.is_empty() || name.contains(['/', '\\', '\0']) {
        return false;
    }
    let canonical = crate::binary_name();
    if name == canonical {
        return true;
    }
    // Allow legacy versioned platform binary names (e.g. `rayu-linux-x86_64`,
    // `rayu-windows-x86_64.exe`) inside `<builds_dir>/versions/<semver>/`.
    name.starts_with("rayu-")
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

fn ensure_no_dotdot_components(path: &Path) -> Result<()> {
    for component in path.components() {
        ensure!(
            !matches!(component, Component::ParentDir),
            "candidate path must not contain parent directory traversal"
        );
    }
    Ok(())
}

/// Strictly validate an upgrade candidate binary against `<builds_dir>/versions/<semver>/`
/// (`SEC-1`) **before** any child process execution.
pub fn verify_managed_upgrade_candidate(candidate: &Path) -> Result<VerifiedUpgradeCandidate> {
    let builds_root = crate::builds_dir()?;
    verify_managed_upgrade_candidate_in(&builds_root, candidate)
}

/// Testable core of [`verify_managed_upgrade_candidate`] anchored at `builds_root`.
pub fn verify_managed_upgrade_candidate_in(
    builds_root: &Path,
    candidate: &Path,
) -> Result<VerifiedUpgradeCandidate> {
    ensure!(
        candidate.is_absolute(),
        "candidate must be an explicit absolute local path"
    );
    ensure_no_dotdot_components(candidate)?;

    // Reject a symlinked builds root or `versions` directory itself.
    let builds_lmeta =
        std::fs::symlink_metadata(builds_root).context("managed builds store does not exist")?;
    ensure!(
        !builds_lmeta.file_type().is_symlink() && builds_lmeta.is_dir(),
        "managed builds store must be a real directory"
    );
    verify_owner_and_non_writable(builds_root, &builds_lmeta, "managed builds store")?;

    let versions_dir = builds_root.join("versions");
    let versions_lmeta = std::fs::symlink_metadata(&versions_dir)
        .context("managed versions directory does not exist")?;
    ensure!(
        !versions_lmeta.file_type().is_symlink() && versions_lmeta.is_dir(),
        "managed versions directory must be a real directory"
    );
    verify_owner_and_non_writable(&versions_dir, &versions_lmeta, "managed versions directory")?;

    // Reject a symlinked candidate path or symlinked version directory BEFORE canonicalize.
    let candidate_lmeta =
        std::fs::symlink_metadata(candidate).context("candidate does not exist")?;
    ensure!(
        !candidate_lmeta.file_type().is_symlink() && candidate_lmeta.is_file(),
        "candidate must be a regular non-symlink file"
    );
    let candidate_parent = candidate
        .parent()
        .context("candidate has no parent version directory")?;
    let parent_lmeta =
        std::fs::symlink_metadata(candidate_parent).context("candidate version dir missing")?;
    ensure!(
        !parent_lmeta.file_type().is_symlink() && parent_lmeta.is_dir(),
        "candidate version directory must not be a symlink"
    );

    let canonical_versions = versions_dir
        .canonicalize()
        .context("failed to canonicalize managed versions directory")?;
    let canonical_candidate = candidate
        .canonicalize()
        .context("candidate does not exist")?;
    let rel = canonical_candidate
        .strip_prefix(&canonical_versions)
        .context("candidate must reside strictly inside the managed builds/versions directory")?;
    verify_owner_and_non_writable(candidate_parent, &parent_lmeta, "candidate version dir")?;
    let mut rel_components = rel.components();
    let version_component = match rel_components.next() {
        Some(Component::Normal(v)) => v.to_str().context("non-UTF-8 version directory name")?,
        _ => bail!("candidate must be placed directly inside versions/<semver>/"),
    };
    let file_component = match rel_components.next() {
        Some(Component::Normal(f)) => f.to_str().context("non-UTF-8 candidate filename")?,
        _ => bail!("candidate must be placed directly inside versions/<semver>/"),
    };
    ensure!(
        rel_components.next().is_none(),
        "candidate must be a direct child of versions/<semver>/"
    );
    ensure!(
        is_valid_version_dir_name(version_component),
        "candidate version directory '{version_component}' is not a valid semver"
    );
    ensure!(
        is_allowed_binary_filename(file_component),
        "candidate filename '{file_component}' is not a valid rayu executable"
    );

    let canonical_version_dir = canonical_versions.join(version_component);
    let canonical_builds = builds_root
        .canonicalize()
        .context("failed to canonicalize builds directory")?;

    let file_meta = std::fs::symlink_metadata(&canonical_candidate)?;
    ensure!(
        !file_meta.file_type().is_symlink() && file_meta.is_file(),
        "candidate is not a regular file"
    );
    verify_owner_and_non_writable(&canonical_candidate, &file_meta, "candidate")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        ensure!(
            file_meta.mode() & 0o111 != 0,
            "candidate is not executable"
        );
    }

    check_native_executable_magic(&canonical_candidate)?;

    let expected_sha256 = read_expected_sha256(
        &canonical_builds,
        &canonical_version_dir,
        &canonical_candidate,
        file_component,
    )?;
    let actual_sha256 = sha256_file_hex(&canonical_candidate)?;
    ensure!(
        actual_sha256 == expected_sha256,
        "candidate SHA-256 mismatch (expected {expected_sha256}, got {actual_sha256})"
    );

    let version = version_component.to_string();
    Ok(VerifiedUpgradeCandidate {
        path: canonical_candidate,
        version,
        sha256: actual_sha256,
        len: file_meta.len(),
        modified: file_meta.modified()?,
        #[cfg(unix)]
        dev_inode: {
            use std::os::unix::fs::MetadataExt;
            (file_meta.dev(), file_meta.ino())
        },
    })
}

/// Re-verify file identity and SHA-256 digest right before `exec()` / spawn (`SEC-1` TOCTOU guard).
pub fn reverify_managed_upgrade_candidate(verified: &VerifiedUpgradeCandidate) -> Result<()> {
    let meta = std::fs::symlink_metadata(&verified.path)
        .context("candidate disappeared before execution")?;
    ensure!(
        !meta.file_type().is_symlink() && meta.is_file(),
        "candidate changed before execution"
    );
    verify_owner_and_non_writable(&verified.path, &meta, "candidate")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        ensure!(
            (meta.dev(), meta.ino()) == verified.dev_inode && meta.mode() & 0o111 != 0,
            "candidate changed before execution"
        );
    }
    ensure!(
        meta.len() == verified.len && meta.modified()? == verified.modified,
        "candidate changed before execution"
    );
    let actual_sha256 = sha256_file_hex(&verified.path)?;
    ensure!(
        actual_sha256 == verified.sha256,
        "candidate digest changed before execution"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture_payload() -> &'static [u8] {
        #[cfg(windows)]
        {
            b"MZ\x90\x00fixture-pe"
        }
        #[cfg(not(windows))]
        {
            b"\x7fELFfixture-elf"
        }
    }

    fn make_valid_store(version: &str) -> (tempfile::TempDir, PathBuf, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let builds = dir.path().join("builds");
        let ver_dir = builds.join("versions").join(version);
        std::fs::create_dir_all(&ver_dir).unwrap();
        let bin = ver_dir.join(crate::binary_name());
        std::fs::write(&bin, fixture_payload()).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&builds, std::fs::Permissions::from_mode(0o700)).unwrap();
            std::fs::set_permissions(
                builds.join("versions"),
                std::fs::Permissions::from_mode(0o700),
            )
            .unwrap();
            std::fs::set_permissions(&ver_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
            std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        write_version_sha256_manifest(&ver_dir, &bin).unwrap();
        (dir, builds, bin)
    }

    #[test]
    fn accepts_verified_candidate_and_detects_toctou_tampering() {
        let (_dir, builds, bin) = make_valid_store("1.2.4");
        let verified = verify_managed_upgrade_candidate_in(&builds, &bin).unwrap();
        assert_eq!(verified.version, "1.2.4");
        reverify_managed_upgrade_candidate(&verified).unwrap();

        // Tamper after initial verification -> reverify must reject.
        std::fs::write(&bin, b"\x7fELFtampered-after").unwrap();
        let err = reverify_managed_upgrade_candidate(&verified).unwrap_err();
        assert!(err.to_string().contains("changed"));
    }

    #[test]
    fn rejects_arbitrary_path_outside_managed_versions_dir_sec1() {
        let (_dir, builds, _bin) = make_valid_store("1.2.4");
        let outside = tempfile::tempdir().unwrap();
        let evil = outside.path().join("rayu");
        std::fs::write(&evil, fixture_payload()).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&evil, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        let err = verify_managed_upgrade_candidate_in(&builds, &evil).unwrap_err();
        assert!(err.to_string().contains("managed builds/versions"));
    }

    #[test]
    fn rejects_sha256_mismatch_and_missing_manifest_sec1() {
        let (_dir, builds, bin) = make_valid_store("1.2.5");
        let manifest = bin.parent().unwrap().join(MANAGED_SHA256_FILENAME);
        std::fs::write(&manifest, format!("{}  {}\n", "0".repeat(64), crate::binary_name()))
            .unwrap();
        let err = verify_managed_upgrade_candidate_in(&builds, &bin).unwrap_err();
        assert!(err.to_string().contains("SHA-256 mismatch"));

        std::fs::remove_file(&manifest).unwrap();
        let err = verify_managed_upgrade_candidate_in(&builds, &bin).unwrap_err();
        assert!(err.to_string().contains("missing verified"));
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlink_escape_and_group_writable_candidate_sec1() {
        use std::os::unix::fs::PermissionsExt;
        let (_dir, builds, bin) = make_valid_store("1.2.6");
        let outside = tempfile::tempdir().unwrap();
        let outside_bin = outside.path().join("rayu");
        std::fs::write(&outside_bin, fixture_payload()).unwrap();
        std::fs::set_permissions(&outside_bin, std::fs::Permissions::from_mode(0o700)).unwrap();

        // Symlink binary inside versions/<ver>/ pointing outside.
        let sym_ver = builds.join("versions").join("1.2.7");
        std::fs::create_dir_all(&sym_ver).unwrap();
        std::fs::set_permissions(&sym_ver, std::fs::Permissions::from_mode(0o700)).unwrap();
        let sym_bin = sym_ver.join("rayu");
        std::os::unix::fs::symlink(&outside_bin, &sym_bin).unwrap();
        let err = verify_managed_upgrade_candidate_in(&builds, &sym_bin).unwrap_err();
        assert!(err.to_string().contains("non-symlink"));

        // Group/world-writable binary must be rejected.
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o777)).unwrap();
        let err = verify_managed_upgrade_candidate_in(&builds, &bin).unwrap_err();
        assert!(err.to_string().contains("writable"));
    }
}
