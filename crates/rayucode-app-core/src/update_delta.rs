//! Fast incremental release updates: delta patch discovery, zstd decoding,
//! disk-backed resumable downloads, cross-process locking, and atomic staging.

use super::{
    DOWNLOAD_MAX_ATTEMPTS, DOWNLOAD_PROGRESS_UPDATE_STEP, DownloadProgress, GitHubAsset,
    GitHubRelease, content_range_total, current_update_semver, log_download_retry,
    log_download_retry_short, log_download_retry_status, patch_termux_interpreter_if_needed,
};
use crate::build;
use anyhow::{Context, Result};
use rayucode_update_core::{get_asset_name, get_platform_stem, parse_delta_asset_name};
use sha2::{Digest, Sha256};
use std::fs::{self, File, OpenOptions};
use std::io::{BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, SystemTime};

/// Maximum zstd window log accepted when applying a `--patch-from` delta
/// (2^29 = 512 MiB, comfortably above CI's `--long=28` = 256 MiB window).
pub(super) const DELTA_ZSTD_WINDOW_LOG_MAX: u32 = 29;

/// Partial downloads older than this are pruned automatically.
const PARTIAL_DOWNLOAD_MAX_AGE: Duration = Duration::from_secs(24 * 60 * 60);

/// Cross-product, cross-language lock guard (`<builds_dir>/install.lock`) shared
/// between CLI (`rayu`), Electron Desktop, and VS Code so concurrent installs
/// never download or extract into the same `versions/<ver>` directory twice.
pub(super) struct UpdateInstallLock {
    path: PathBuf,
    nonce: String,
}

impl Drop for UpdateInstallLock {
    fn drop(&mut self) {
        if let Ok(raw) = fs::read_to_string(&self.path)
            && raw.contains(&self.nonce)
        {
            let _ = fs::remove_file(&self.path);
        }
    }
}

fn pid_is_alive(pid: u32) -> bool {
    if pid <= 1 {
        return false;
    }
    #[cfg(unix)]
    {
        (unsafe { libc::kill(pid as libc::pid_t, 0) == 0 })
            || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::{CloseHandle, STILL_ACTIVE};
        use windows_sys::Win32::System::Threading::{
            GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
        };
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if handle.is_null() {
            return false;
        }
        let mut exit_code: u32 = 0;
        let alive = unsafe { GetExitCodeProcess(handle, &mut exit_code) != 0 }
            && exit_code == STILL_ACTIVE as u32;
        unsafe {
            CloseHandle(handle);
        }
        alive
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = pid;
        true
    }
}

pub(super) fn acquire_update_lock() -> Result<UpdateInstallLock> {
    let builds_dir = build::builds_dir()?;
    fs::create_dir_all(&builds_dir).context("Failed to create builds directory for update lock")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&builds_dir, fs::Permissions::from_mode(0o700));
    }
    acquire_update_lock_in(&builds_dir)
}

pub(super) fn acquire_update_lock_in(builds_dir: &Path) -> Result<UpdateInstallLock> {
    const STALE_LOCK_AGE: Duration = Duration::from_secs(10 * 60);
    const WAIT_TIMEOUT: Duration = Duration::from_secs(120);

    // Reject symlinked builds directory (`SEC-4`).
    if let Ok(meta) = fs::symlink_metadata(builds_dir)
        && meta.file_type().is_symlink()
    {
        anyhow::bail!(
            "Refusing to acquire install lock inside symlinked builds directory {}",
            builds_dir.display()
        );
    }

    let lock_path = builds_dir.join("install.lock");
    let nonce = format!(
        "{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos())
    );
    let started = std::time::Instant::now();
    loop {
        if let Ok(meta) = fs::symlink_metadata(&lock_path)
            && meta.file_type().is_symlink()
        {
            anyhow::bail!(
                "Refusing to use symlinked install lock {}",
                lock_path.display()
            );
        }
        let mut opts = OpenOptions::new();
        opts.create_new(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        match opts.open(&lock_path) {
            Ok(mut file) => {
                let created_at = SystemTime::now()
                    .duration_since(SystemTime::UNIX_EPOCH)
                    .map_or(0, |d| d.as_millis());
                let payload = serde_json::json!({
                    "pid": std::process::id(),
                    "createdAt": created_at,
                    "nonce": nonce,
                });
                let _ = writeln!(file, "{payload}");
                return Ok(UpdateInstallLock {
                    path: lock_path,
                    nonce,
                });
            }
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                let mut is_stale = false;
                if let Ok(meta) = fs::symlink_metadata(&lock_path) {
                    if meta.file_type().is_symlink() {
                        anyhow::bail!(
                            "Refusing to use symlinked install lock {}",
                            lock_path.display()
                        );
                    }
                    if meta
                        .modified()
                        .ok()
                        .and_then(|m| m.elapsed().ok())
                        .is_some_and(|age| age >= STALE_LOCK_AGE)
                    {
                        is_stale = true;
                    } else if let Ok(raw) = fs::read_to_string(&lock_path)
                        && let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&raw)
                        && let Some(pid) = parsed.get("pid").and_then(|v| v.as_u64())
                        && !pid_is_alive(pid as u32)
                    {
                        is_stale = true;
                    }
                } else {
                    is_stale = true;
                }
                if is_stale {
                    let _ = fs::remove_file(&lock_path);
                    continue;
                }
                if started.elapsed() >= WAIT_TIMEOUT {
                    anyhow::bail!(
                        "Timed out waiting for another rayu installer process ({})",
                        lock_path.display()
                    );
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(err) => {
                return Err(err).with_context(|| {
                    format!("Failed to create install lock {}", lock_path.display())
                });
            }
        }
    }
}

fn is_safe_version_component(version: &str) -> bool {
    !version.is_empty()
        && !version.contains('/')
        && !version.contains('\\')
        && !version.contains("..")
        && version != "."
}

/// Returns the installed binary path if `version` is already completely
/// installed under `versions_dir` (e.g. installed moments earlier by another
/// concurrent CLI process).
pub(super) fn existing_installed_version_binary(
    versions_dir: &Path,
    version: &str,
) -> Option<PathBuf> {
    if !is_safe_version_component(version) {
        return None;
    }
    let version_dir = versions_dir.join(version);
    let binary_path = version_dir.join(build::binary_name());
    let meta = fs::metadata(&binary_path).ok()?;
    if !meta.is_file() || meta.len() == 0 {
        return None;
    }

    // Portable Linux x86_64 installs a tiny `rayu` shell wrapper next to the
    // real `rayu-linux-x86_64.bin` payload. Verify the payload exists too so a
    // half-extracted install is never treated as ready.
    if let Ok(mut file) = File::open(&binary_path) {
        let mut header = [0_u8; 2];
        if file.read_exact(&mut header).is_ok() && &header == b"#!" {
            let payload_name = format!("{}.bin", get_asset_name());
            let payload_path = version_dir.join(&payload_name);
            let payload_ok = fs::metadata(&payload_path)
                .map(|m| m.is_file() && m.len() > 0)
                .unwrap_or(false);
            if !payload_ok {
                return None;
            }
        }
    }

    Some(binary_path)
}

#[derive(Debug, Clone)]
pub(super) struct DeltaCandidate<'a> {
    pub asset: &'a GitHubAsset,
    pub base_binary_path: PathBuf,
    pub from_version: String,
}

pub(super) fn sha256_file_hex(path: &Path) -> Result<String> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0_u8; 256 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

fn candidate_base_binaries(
    versions_dir: &Path,
    from_version: &str,
    platform_stem: &str,
    current_exe: Option<&Path>,
) -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    let vdir = versions_dir.join(from_version);
    if platform_stem == "linux-x86_64" {
        candidates.push(vdir.join("rayu-linux-x86_64.bin"));
    }
    candidates.push(vdir.join(build::binary_name()));
    if platform_stem.starts_with("windows-") {
        candidates.push(vdir.join(format!("rayu-{platform_stem}.exe")));
    } else {
        candidates.push(vdir.join(format!("rayu-{platform_stem}")));
    }

    if let Some(exe) = current_exe {
        let running = current_update_semver().trim_start_matches('v');
        if running == from_version {
            let resolved = build::resolve_binary_payload(exe);
            if !candidates.contains(&resolved) {
                candidates.push(resolved);
            }
        }
    }
    candidates
}

/// Find the smallest delta patch asset in `release` whose base binary is
/// present locally and matches the asset's base SHA-256 prefix.
pub(super) fn find_matching_delta_asset_in<'a>(
    release: &'a GitHubRelease,
    versions_dir: &Path,
    platform_stem: &str,
    full_asset_size: Option<u64>,
    current_exe: Option<&Path>,
) -> Option<DeltaCandidate<'a>> {
    let mut parsed: Vec<(&'a GitHubAsset, rayucode_update_core::DeltaAssetMeta)> = release
        .assets
        .iter()
        .filter(|asset| asset._size > 0 && !asset.browser_download_url.is_empty())
        .filter_map(|asset| {
            let meta = parse_delta_asset_name(&asset.name, platform_stem)?;
            if full_asset_size.is_some_and(|full_size| full_size > 0 && asset._size >= full_size) {
                return None;
            }
            Some((asset, meta))
        })
        .collect();

    parsed.sort_by_key(|(asset, _)| asset._size);

    for (asset, meta) in parsed {
        for base_path in
            candidate_base_binaries(versions_dir, &meta.from_version, platform_stem, current_exe)
        {
            if !base_path.is_file() {
                continue;
            }
            if let Ok(actual_hex) = sha256_file_hex(&base_path)
                && actual_hex.starts_with(&meta.base_sha_prefix)
            {
                return Some(DeltaCandidate {
                    asset,
                    base_binary_path: base_path,
                    from_version: meta.from_version,
                });
            }
        }
    }

    None
}

pub(super) fn find_matching_delta_asset<'a>(
    release: &'a GitHubRelease,
    full_asset: &GitHubAsset,
) -> Option<DeltaCandidate<'a>> {
    let versions_dir = build::builds_dir().ok()?.join("versions");
    let current_exe = std::env::current_exe().ok();
    find_matching_delta_asset_in(
        release,
        &versions_dir,
        get_platform_stem(),
        (full_asset._size > 0).then_some(full_asset._size),
        current_exe.as_deref(),
    )
}

fn sanitize_filename_component(raw: &str) -> String {
    raw.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect()
}

pub(super) fn download_part_path(tag_name: &str, asset_name: &str) -> Result<PathBuf> {
    let downloads_dir = build::builds_dir()?.join(".downloads");
    fs::create_dir_all(&downloads_dir).context("Failed to create update downloads directory")?;
    prune_stale_partial_downloads(&downloads_dir);
    let safe_tag = sanitize_filename_component(tag_name);
    let safe_asset = sanitize_filename_component(asset_name);
    Ok(downloads_dir.join(format!("{safe_tag}-{safe_asset}.part")))
}

fn prune_stale_partial_downloads(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().is_some_and(|ext| ext == "part")
            && let Ok(meta) = entry.metadata()
            && let Ok(modified) = meta.modified()
            && let Ok(age) = modified.elapsed()
            && age >= PARTIAL_DOWNLOAD_MAX_AGE
        {
            let _ = fs::remove_file(&path);
        }
    }
}

/// Download an asset straight to `part_path`, resuming across both transient
/// stream errors and previous interrupted processes via HTTP `Range`.
pub(super) fn download_asset_to_file_with_resume(
    client: &reqwest::blocking::Client,
    download_url: &str,
    part_path: &Path,
    total_hint: Option<u64>,
    on_progress: &mut impl FnMut(DownloadProgress),
) -> Result<Option<u64>> {
    if let Some(parent) = part_path.parent() {
        fs::create_dir_all(parent)?;
    }

    let mut file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(part_path)
        .with_context(|| format!("Failed to open download file {}", part_path.display()))?;

    let mut downloaded = file.metadata()?.len();
    if let Some(expected) = total_hint
        && expected > 0
        && downloaded > expected
    {
        file.set_len(0)?;
        downloaded = 0;
    }

    if let Some(expected) = total_hint
        && expected > 0
        && downloaded == expected
    {
        on_progress(DownloadProgress {
            downloaded,
            total: Some(expected),
        });
        return Ok(Some(expected));
    }

    file.seek(SeekFrom::End(0))?;

    let mut total = total_hint;
    let mut next_progress_at = downloaded;
    let mut last_error: Option<anyhow::Error> = None;
    let mut stalls = 0_usize;
    let mut attempt = 0_usize;

    on_progress(DownloadProgress { downloaded, total });

    while stalls < DOWNLOAD_MAX_ATTEMPTS {
        attempt += 1;
        let resume_from = downloaded;
        let mut request = client.get(download_url);
        if resume_from > 0 {
            request = request.header(reqwest::header::RANGE, format!("bytes={}-", resume_from));
        }

        let response = match request.send() {
            Ok(response) => response,
            Err(err) => {
                last_error = Some(anyhow::anyhow!("Failed to download update: {}", err));
                log_download_retry(attempt, resume_from, &err);
                stalls += 1;
                continue;
            }
        };

        let status = response.status();
        if resume_from > 0 && status == reqwest::StatusCode::RANGE_NOT_SATISFIABLE {
            // Stale/corrupt partial file — reset to 0 and restart cleanly.
            file.set_len(0)?;
            file.seek(SeekFrom::Start(0))?;
            downloaded = 0;
            next_progress_at = 0;
            stalls += 1;
            continue;
        } else if resume_from > 0 && status == reqwest::StatusCode::OK {
            // Server ignored Range header and is resending from byte 0.
            file.set_len(0)?;
            file.seek(SeekFrom::Start(0))?;
            downloaded = 0;
            next_progress_at = 0;
        } else if resume_from > 0 && status != reqwest::StatusCode::PARTIAL_CONTENT {
            last_error = Some(anyhow::anyhow!(
                "Resume request returned unexpected status {}",
                status
            ));
            log_download_retry_status(attempt, resume_from, status);
            stalls += 1;
            continue;
        } else if !status.is_success() {
            last_error = Some(anyhow::anyhow!("Download failed: {}", status));
            log_download_retry_status(attempt, resume_from, status);
            stalls += 1;
            continue;
        }

        if total.is_none() {
            total = content_range_total(&response).or_else(|| {
                if status == reqwest::StatusCode::PARTIAL_CONTENT {
                    response
                        .content_length()
                        .map(|len| len.saturating_add(downloaded))
                } else {
                    response.content_length()
                }
            });
        }

        let before = downloaded;
        let read_result = stream_response_to_file(
            response,
            &mut file,
            &mut downloaded,
            &mut next_progress_at,
            total,
            on_progress,
        );
        let made_progress = downloaded > before;

        match read_result {
            Ok(()) => {
                if let Some(expected_total) = total
                    && downloaded < expected_total
                {
                    last_error = Some(anyhow::anyhow!(
                        "Download ended early ({} of {} bytes)",
                        downloaded,
                        expected_total
                    ));
                    log_download_retry_short(attempt, downloaded, expected_total);
                    stalls = if made_progress { 0 } else { stalls + 1 };
                    continue;
                }
                file.flush()?;
                on_progress(DownloadProgress { downloaded, total });
                return Ok(total);
            }
            Err(err) => {
                crate::logging::warn(&format!(
                    "Update download attempt {} stream error at {} bytes: {}; retrying with resume",
                    attempt, downloaded, err
                ));
                last_error = Some(err);
                stalls = if made_progress { 0 } else { stalls + 1 };
                continue;
            }
        }
    }

    Err(last_error.unwrap_or_else(|| {
        anyhow::anyhow!(
            "Download stalled with no progress after {} attempts",
            DOWNLOAD_MAX_ATTEMPTS
        )
    }))
}

fn stream_response_to_file(
    mut response: reqwest::blocking::Response,
    file: &mut File,
    downloaded: &mut u64,
    next_progress_at: &mut u64,
    total: Option<u64>,
    on_progress: &mut impl FnMut(DownloadProgress),
) -> Result<()> {
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let read = response
            .read(&mut buffer)
            .context("Failed to read download")?;
        if read == 0 {
            break;
        }
        file.write_all(&buffer[..read])
            .context("Failed to write downloaded update bytes")?;
        *downloaded = downloaded.saturating_add(read as u64);
        if *downloaded >= *next_progress_at || total.is_some_and(|t| *downloaded >= t) {
            on_progress(DownloadProgress {
                downloaded: *downloaded,
                total,
            });
            *next_progress_at = downloaded.saturating_add(DOWNLOAD_PROGRESS_UPDATE_STEP);
        }
    }
    Ok(())
}

pub(super) enum ArchiveKind<'a> {
    TarGz,
    TarZst,
    DeltaTarZst { base_binary_path: &'a Path },
}

struct StagingDirGuard {
    path: PathBuf,
    committed: bool,
}

impl Drop for StagingDirGuard {
    fn drop(&mut self) {
        if !self.committed {
            let _ = fs::remove_dir_all(&self.path);
        }
    }
}

/// Extract a release archive directly into a same-filesystem staging directory
/// under `versions_dir`, validate & prepare permissions, and atomically move it
/// into `versions_dir/<version>`.
pub(super) fn extract_archive_to_version_dir(
    archive_path: &Path,
    kind: ArchiveKind<'_>,
    versions_dir: &Path,
    version: &str,
) -> Result<PathBuf> {
    if !is_safe_version_component(version) {
        anyhow::bail!("Refusing to install unsafe version name '{}'", version);
    }
    fs::create_dir_all(versions_dir).context("Failed to create builds/versions directory")?;

    let nonce = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let staging_dir = versions_dir.join(format!(
        ".staging-{}-{}-{}",
        sanitize_filename_component(version),
        std::process::id(),
        nonce
    ));
    if staging_dir.exists() {
        let _ = fs::remove_dir_all(&staging_dir);
    }
    fs::create_dir_all(&staging_dir).context("Failed to create archive staging dir")?;
    let mut guard = StagingDirGuard {
        path: staging_dir.clone(),
        committed: false,
    };

    let installed_files = match kind {
        ArchiveKind::TarGz => {
            let file = File::open(archive_path).context("Failed to open tar.gz archive")?;
            let mut decoder = flate2::read::GzDecoder::new(BufReader::new(file));
            let files = unpack_tar_stream(&mut decoder, &staging_dir)?;
            // Drain gzip trailer so CRC32 + ISIZE are always verified.
            let _ = std::io::copy(&mut decoder, &mut std::io::sink())
                .context("Corrupt gzip trailer in update archive")?;
            files
        }
        ArchiveKind::TarZst => {
            let file = File::open(archive_path).context("Failed to open tar.zst archive")?;
            let mut decoder = zstd::stream::read::Decoder::new(BufReader::new(file))
                .context("Failed to initialize zstd decoder")?;
            let files = unpack_tar_stream(&mut decoder, &staging_dir)?;
            // Drain zstd frame trailer so embedded xxHash content checksum is verified.
            let _ = std::io::copy(&mut decoder, &mut std::io::sink())
                .context("Corrupt zstd checksum in update archive")?;
            files
        }
        ArchiveKind::DeltaTarZst { base_binary_path } => {
            let base_bytes = fs::read(base_binary_path).with_context(|| {
                format!(
                    "Failed to read local base binary {}",
                    base_binary_path.display()
                )
            })?;
            let file = File::open(archive_path).context("Failed to open delta tar.zst archive")?;
            let mut decoder =
                zstd::stream::read::Decoder::with_ref_prefix(BufReader::new(file), &base_bytes)
                    .context("Failed to initialize zstd delta decoder")?;
            decoder
                .window_log_max(DELTA_ZSTD_WINDOW_LOG_MAX)
                .context("Failed to configure zstd delta window size")?;
            let files = unpack_tar_stream(&mut decoder, &staging_dir)?;
            // Drain zstd frame trailer so embedded xxHash content checksum verifies
            // 100% of the reconstructed archive against the patched stream.
            let _ = std::io::copy(&mut decoder, &mut std::io::sink())
                .context("Corrupt zstd checksum while applying delta patch")?;
            files
        }
    };

    let staged_binary = staging_dir.join(build::binary_name());
    if !staged_binary.is_file() {
        anyhow::bail!("Could not find rayu binary inside release archive");
    }

    // Give every installed file the same mtime so wrapper + `.bin` payload
    // never show synthetic mtime skew.
    let install_stamp = SystemTime::now();
    for path in &installed_files {
        if let Ok(file) = fs::File::options().write(true).open(path) {
            let _ = file.set_modified(install_stamp);
        }
    }

    // Patch ELF interpreter on Termux BEFORE moving into final version dir.
    // On Linux x86_64 the executable payload sits beside the `rayu` wrapper.
    let termux_target = {
        let sibling_payload = staging_dir.join(format!("{}.bin", get_asset_name()));
        if sibling_payload.is_file() {
            sibling_payload
        } else {
            staged_binary.clone()
        }
    };
    patch_termux_interpreter_if_needed(&termux_target)?;

    let dest_dir = versions_dir.join(version);
    if dest_dir.exists() {
        let backup_dir = versions_dir.join(format!(
            ".replacing-{}-{}-{}",
            sanitize_filename_component(version),
            std::process::id(),
            nonce
        ));
        if fs::rename(&dest_dir, &backup_dir).is_ok() {
            if let Err(err) = fs::rename(&staging_dir, &dest_dir) {
                let _ = fs::rename(&backup_dir, &dest_dir);
                return Err(err)
                    .with_context(|| format!("Failed to commit {}", dest_dir.display()));
            }
            let _ = fs::remove_dir_all(&backup_dir);
        } else {
            fs::remove_dir_all(&dest_dir)?;
            fs::rename(&staging_dir, &dest_dir)
                .with_context(|| format!("Failed to commit {}", dest_dir.display()))?;
        }
    } else {
        fs::rename(&staging_dir, &dest_dir)
            .with_context(|| format!("Failed to commit {}", dest_dir.display()))?;
    }
    guard.committed = true;

    Ok(dest_dir.join(build::binary_name()))
}

fn unpack_tar_stream<R: Read>(reader: &mut R, staging_dir: &Path) -> Result<Vec<PathBuf>> {
    let mut archive = tar::Archive::new(reader);
    let mut installed_files = Vec::new();
    let asset_name = get_asset_name();
    let platform_stem = get_platform_stem();
    let platform_unix_name = format!("rayu-{platform_stem}");
    let platform_win_name = format!("rayu-{platform_stem}.exe");
    let asset_exe_name = format!("{asset_name}.exe");

    for entry in archive.entries()? {
        let mut entry = entry?;
        if !entry.header().entry_type().is_file() {
            continue;
        }
        let entry_path = entry.path()?.into_owned();
        let mut components = entry_path
            .components()
            .filter(|c| !matches!(c, Component::CurDir));
        let Some(Component::Normal(name_os)) = components.next() else {
            continue;
        };
        if components.next().is_some() {
            continue;
        }
        let file_name = name_os.to_string_lossy();
        if file_name.is_empty() || file_name.ends_with(".tar.gz") || file_name.ends_with(".tar.zst")
        {
            continue;
        }
        let dest_name = if file_name == asset_name
            || file_name == asset_exe_name
            || file_name == platform_unix_name
            || file_name == platform_win_name
        {
            build::binary_name().to_string()
        } else {
            file_name.to_string()
        };
        let dest = staging_dir.join(&dest_name);
        entry.unpack(&dest)?;
        if dest_name == build::binary_name() || dest.extension().is_some_and(|ext| ext == "bin") {
            crate::platform::set_permissions_executable(&dest)?;
        }
        installed_files.push(dest);
    }

    Ok(installed_files)
}
