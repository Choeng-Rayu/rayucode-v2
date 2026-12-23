use crate::build;
use crate::storage;
use anyhow::{Context, Result};
use rayucode_update_core::{
    BACKGROUND_UPDATE_THRESHOLD, estimate_release_update_duration, estimate_source_update_duration,
    format_duration_estimate, get_asset_name, get_platform_stem, select_full_platform_asset,
    summarize_git_pull_failure, update_estimate, verify_asset_checksum_reader,
    verify_asset_checksum_text, version_is_newer,
};
pub use rayucode_update_core::{
    DownloadProgress, GIT_PULL_DIVERGED_SUMMARY, GitHubAsset, GitHubRelease, PreparedUpdate,
    UpdateCheckResult, UpdateEstimate, format_download_progress_bar, summarize_update_error,
    summary_is_divergence,
};

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

#[path = "update_delta.rs"]
mod update_delta;
#[path = "update_dev_guard.rs"]
mod update_dev_guard;
#[path = "update_metadata.rs"]
mod update_metadata;
#[path = "update_rate_limit.rs"]
mod update_rate_limit;
pub use update_metadata::UpdateMetadata;
use update_metadata::{record_release_update_duration, record_source_update_duration};
pub use update_rate_limit::{RATE_LIMIT_ERROR_PREFIX, is_rate_limit_error};
use update_rate_limit::{clear_rate_limit_backoff, rate_limit_error};

const GITHUB_REPO: &str = "Choeng-Rayu/rayucode-v2";
/// Minimum gap between *automatic* update checks.
///
/// Every automatic check costs one or two unauthenticated `api.github.com`
/// requests, which share a 60 req/hour per-IP bucket with everything else on
/// the machine (and everything behind the same NAT). A 60s gap meant a user
/// who opens rayu a few dozen times an hour exhausted the bucket and then saw
/// spurious 403s. Half an hour is far below any realistic release cadence and
/// keeps automatic checks to at most a couple of requests per hour.
const UPDATE_CHECK_INTERVAL: Duration = Duration::from_secs(30 * 60);
const UPDATE_CHECK_TIMEOUT: Duration = Duration::from_secs(5);
/// Time allowed for the initial TCP/TLS connect to the download host.
const DOWNLOAD_CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
/// Total wall-clock budget for a single download *attempt*.
///
/// This is intentionally a per-attempt budget, not a budget for the whole
/// asset. The old code used a single 120s total timeout for the entire
/// transfer, so on a slow link a multi-megabyte asset could never finish: it
/// was killed mid-stream, the partial bytes were discarded, and every relaunch
/// restarted from zero. We now cap each attempt and resume via HTTP Range, so
/// a slow-but-progressing download completes across several attempts while a
/// genuinely hung connection still gets bounded.
const DOWNLOAD_ATTEMPT_TIMEOUT: Duration = Duration::from_secs(120);
/// How many *consecutive* stalled attempts (attempts that made no forward
/// progress) to tolerate before giving up. Any attempt that downloads new
/// bytes resets this counter, so a slow-but-progressing download keeps
/// resuming via HTTP Range for as long as it needs; only a genuinely stuck
/// connection eventually fails.
const DOWNLOAD_MAX_ATTEMPTS: usize = 10;
const DOWNLOAD_PROGRESS_UPDATE_STEP: u64 = 1_048_576;

pub fn is_release_build() -> bool {
    rayucode_build_meta::is_release_build()
}

fn current_update_semver() -> &'static str {
    rayucode_build_meta::update_semver()
}

/// Dev display versions include a commit-count offset, not release precedence.
/// Use the base version to reject older releases, then verify that installing
/// a newer release would not discard commits from the running development build.
fn release_is_update(release: &GitHubRelease) -> Result<bool> {
    release_is_update_with(
        &release.tag_name,
        current_update_semver(),
        is_release_build(),
        || update_dev_guard::should_install_release(&release.tag_name),
    )
}

fn release_is_update_with(
    release: &str,
    current: &str,
    release_build: bool,
    dev_guard: impl FnOnce() -> Result<bool>,
) -> Result<bool> {
    if !version_is_newer(release, current) {
        return Ok(false);
    }
    if release_build {
        return Ok(true);
    }
    dev_guard()
}

fn source_build_root() -> Result<PathBuf> {
    Ok(storage::rayu_dir()?.join("builds").join("source"))
}

fn source_build_repo_dir() -> Result<PathBuf> {
    Ok(source_build_root()?.join("rayu"))
}

pub fn should_auto_update() -> bool {
    should_auto_update_with(
        std::env::var("RAYU_NO_AUTO_UPDATE").is_ok(),
        is_release_build(),
        || std::env::current_exe().ok(),
        crate::logging::info,
    )
}

fn should_auto_update_with(
    disabled: bool,
    release_build: bool,
    current_exe: impl FnOnce() -> Option<PathBuf>,
    log_skip_reason: impl FnOnce(&str),
) -> bool {
    if disabled || !release_build {
        return false;
    }

    if let Some(exe) = current_exe()
        && let Some(reason) = auto_update_git_repo_skip_reason(&exe)
    {
        log_skip_reason(reason);
        return false;
    }

    true
}

pub fn run_git_pull_ff_only(repo_dir: &Path, quiet: bool) -> Result<()> {
    let mut cmd = std::process::Command::new("git");
    cmd.arg("pull").arg("--ff-only");
    if quiet {
        cmd.arg("-q");
    }
    crate::platform::apply_no_console_window(&mut cmd);
    let output = cmd
        .current_dir(repo_dir)
        .output()
        .context("Failed to run git pull")?;

    if output.status.success() {
        Ok(())
    } else {
        anyhow::bail!("{}", summarize_git_pull_failure(&output.stderr));
    }
}

fn is_inside_git_repo(path: &std::path::Path) -> bool {
    let mut dir = if path.is_dir() {
        Some(path)
    } else {
        path.parent()
    };

    while let Some(d) = dir {
        if d.join(".git").exists() {
            return true;
        }
        dir = d.parent();
    }
    false
}

fn auto_update_git_repo_skip_reason(path: &std::path::Path) -> Option<&'static str> {
    is_inside_git_repo(path).then_some(
        "Automatic update check skipped because the running executable is inside a Git repository. Rebuild this checkout executable, or run `rayu update` and relaunch with the installed `rayu` launcher.",
    )
}

/// Env var naming a fake "latest release" endpoint used by the self-dev update
/// rehearsal (`scripts/update_rehearsal.py`).
pub const UPDATE_RELEASE_URL_OVERRIDE_ENV: &str = "RAYU_UPDATE_RELEASE_URL";

/// Release-endpoint override for update rehearsals.
///
/// Only honored when `RAYU_HOME` points at a sandbox, so a stray environment
/// variable can never redirect a real install to an arbitrary download.
fn release_url_override() -> Option<String> {
    release_url_override_with(
        std::env::var(UPDATE_RELEASE_URL_OVERRIDE_ENV).ok(),
        storage::running_with_sandboxed_home(),
    )
}

fn release_url_override_with(value: Option<String>, sandboxed_home: bool) -> Option<String> {
    let value = value?.trim().to_string();
    if value.is_empty() {
        return None;
    }
    if !sandboxed_home {
        crate::logging::warn(&format!(
            "Ignoring {UPDATE_RELEASE_URL_OVERRIDE_ENV}: only honored with a sandboxed RAYU_HOME"
        ));
        return None;
    }
    Some(value)
}

pub fn fetch_latest_release_blocking() -> Result<GitHubRelease> {
    let override_url = release_url_override();
    let url = override_url.clone().unwrap_or_else(|| {
        format!(
            "https://api.github.com/repos/{}/releases/latest",
            GITHUB_REPO
        )
    });

    let client = reqwest::blocking::Client::builder()
        .timeout(UPDATE_CHECK_TIMEOUT)
        .user_agent("rayu-updater")
        .build()?;

    let request = if override_url.is_some() {
        // Never send a GitHub token to a non-GitHub rehearsal endpoint.
        client.get(&url)
    } else {
        github_api_request(&client, &url)
    };
    let response = request.send().context("Failed to fetch release info")?;

    if response.status() == reqwest::StatusCode::NOT_FOUND {
        anyhow::bail!("No releases found");
    }

    if let Some(error) = rate_limit_error(&response) {
        return Err(error);
    }

    if !response.status().is_success() {
        anyhow::bail!("GitHub API error: {}", response.status());
    }

    let release: GitHubRelease = response.json().context("Failed to parse release info")?;
    clear_rate_limit_backoff();
    Ok(release)
}

#[path = "update_preview.rs"]
mod update_preview;
pub use update_preview::{check_for_update_with_channel_blocking, fetch_latest_preview_blocking};
use update_preview::{
    prepare_preview_update_blocking, prepare_stable_update_blocking, preview_number,
};

fn github_api_request(
    client: &reqwest::blocking::Client,
    url: &str,
) -> reqwest::blocking::RequestBuilder {
    let request = client
        .get(url)
        .header(reqwest::header::ACCEPT, "application/vnd.github+json")
        .header("X-GitHub-Api-Version", "2022-11-28");

    // Authenticated requests use the user's 5000 req/h quota instead of the
    // shared unauthenticated 60 req/h per-IP bucket, which other tools on the
    // same machine or NAT can exhaust and cause spurious 403s on update
    // checks. Falls back to unauthenticated when no token is available.
    if let Some(token) = rayucode_base::github::github_public_api_token() {
        request.bearer_auth(token)
    } else {
        request
    }
}

fn latest_main_sha_blocking() -> Result<String> {
    let url = format!("https://api.github.com/repos/{}/commits/main", GITHUB_REPO);
    let client = reqwest::blocking::Client::builder()
        .timeout(UPDATE_CHECK_TIMEOUT)
        .user_agent("rayu-updater")
        .build()?;

    let response = github_api_request(&client, &url)
        .send()
        .context("Failed to check main branch")?;
    if let Some(error) = rate_limit_error(&response) {
        return Err(error);
    }
    if !response.status().is_success() {
        anyhow::bail!("GitHub API error checking main: {}", response.status());
    }

    let commit: serde_json::Value = response.json().context("Failed to parse commit info")?;
    Ok(commit["sha"]
        .as_str()
        .unwrap_or("")
        .get(..7)
        .unwrap_or("")
        .to_string())
}

fn platform_asset(release: &GitHubRelease) -> Result<&GitHubAsset> {
    let asset_name = get_asset_name();
    let platform_stem = get_platform_stem();
    let is_preview = preview_number(&release.tag_name).is_some();
    select_full_platform_asset(release, platform_stem, asset_name, is_preview)
        .ok_or_else(|| anyhow::anyhow!("No asset found for platform: {}", asset_name))
}

fn checksum_asset(release: &GitHubRelease) -> Option<&GitHubAsset> {
    release.assets.iter().find(|a| a.name == "SHA256SUMS")
}

fn fetch_checksum_manifest(
    client: &reqwest::blocking::Client,
    release: &GitHubRelease,
) -> Result<String> {
    let Some(checksum_asset) = checksum_asset(release) else {
        anyhow::bail!(
            "Release {} is missing SHA256SUMS; refusing to install unverified binary",
            release.tag_name
        );
    };

    let response = client
        .get(&checksum_asset.browser_download_url)
        .send()
        .context("Failed to download SHA256SUMS")?;
    if !response.status().is_success() {
        anyhow::bail!("SHA256SUMS download failed: {}", response.status());
    }
    response.text().context("Failed to read SHA256SUMS")
}

#[cfg_attr(not(test), allow(dead_code))]
fn verify_asset_checksum_if_available(
    client: &reqwest::blocking::Client,
    release: &GitHubRelease,
    asset: &GitHubAsset,
    bytes: &[u8],
) -> Result<()> {
    let contents = fetch_checksum_manifest(client, release)?;
    verify_asset_checksum_text(&contents, &asset.name, bytes)?;
    crate::logging::info(&format!("Verified SHA256 checksum for {}", asset.name));
    Ok(())
}

fn verify_asset_checksum_file_if_available(
    client: &reqwest::blocking::Client,
    release: &GitHubRelease,
    asset: &GitHubAsset,
    file_path: &Path,
) -> Result<()> {
    let contents = fetch_checksum_manifest(client, release)?;
    let mut file = fs::File::open(file_path)
        .with_context(|| format!("Failed to open {} for checksum", file_path.display()))?;
    verify_asset_checksum_reader(&contents, &asset.name, &mut file)?;
    crate::logging::info(&format!("Verified SHA256 checksum for {}", asset.name));
    Ok(())
}

fn synthetic_main_release(latest_sha: &str) -> GitHubRelease {
    GitHubRelease {
        tag_name: format!("main-{}", latest_sha),
        _name: Some(format!("Built from main ({})", latest_sha)),
        _html_url: format!("https://github.com/{}/commit/{}", GITHUB_REPO, latest_sha),
        _published_at: None,
        assets: vec![],
        _target_commitish: latest_sha.to_string(),
    }
}

fn install_main_source_update_blocking(latest_sha: &str) -> Result<PathBuf> {
    let path = build_from_source()?;
    crate::logging::info(&format!(
        "Main channel: built successfully at {}",
        path.display()
    ));

    let mut metadata = UpdateMetadata::load().unwrap_or_default();
    let channel_version = format!("main-{}", latest_sha);
    build::install_binary_at_version(&path, &channel_version)
        .context("Failed to install built binary")?;
    // Carry the long-lived daemon's reload target forward too, but only when it
    // was tracking stable. A deliberately-promoted self-dev shared-server build
    // is left untouched so the update never silently wipes it out.
    if let Err(error) = build::advance_shared_server_if_tracking_stable(&channel_version) {
        crate::logging::warn(&format!(
            "update: failed to advance shared-server channel to {}: {}",
            channel_version, error
        ));
    }
    build::update_stable_symlink(&channel_version)?;
    build::update_current_symlink(&channel_version)?;
    build::update_launcher_symlink_to_current()?;

    metadata.installed_version = Some(channel_version.clone());
    metadata.installed_from = Some("source".to_string());
    metadata.last_check = SystemTime::now();
    metadata.save()?;

    Ok(path)
}

fn prepare_release_update(release: GitHubRelease) -> Result<PreparedUpdate> {
    let current_version = rayucode_build_meta::version();

    let Ok(full_asset) = platform_asset(&release) else {
        return Ok(PreparedUpdate::None {
            current: current_version.to_string(),
        });
    };
    let delta = update_delta::find_matching_delta_asset(&release, full_asset);
    let (download_size, label) = match delta {
        Some(ref candidate) => (candidate.asset._size, "Delta update"),
        None => (full_asset._size, "Prebuilt update"),
    };
    let metadata = UpdateMetadata::load().unwrap_or_default();
    let duration = estimate_release_update_duration(
        download_size,
        if delta.is_some() {
            // Historical timings from older full-archive downloads overstate
            // delta download time; estimate directly from the delta size.
            None
        } else {
            metadata.last_release_update_secs
        },
    );
    let size_mb = download_size as f64 / (1024.0 * 1024.0);
    let summary = format!(
        "{} {} → {} (~{:.1} MB, {}). {}",
        label,
        current_version,
        release.tag_name,
        size_mb,
        format_duration_estimate(duration),
        if duration >= BACKGROUND_UPDATE_THRESHOLD {
            "Running in the background and will reload when it is ready."
        } else {
            "This should be quick."
        }
    );

    Ok(PreparedUpdate::Stable {
        release,
        estimate: update_estimate(summary, duration),
    })
}

fn prepare_main_update_blocking() -> Result<PreparedUpdate> {
    if is_release_build() {
        crate::logging::info(
            "Main channel: public binary releases do not publish source; checking latest stable release",
        );
        return prepare_stable_update_blocking();
    }

    let current_hash = rayucode_build_meta::git_hash();
    if current_hash.is_empty() || current_hash == "unknown" {
        crate::logging::info("Main channel: no git hash in binary, skipping update check");
        return Ok(PreparedUpdate::None {
            current: rayucode_build_meta::version().to_string(),
        });
    }

    let latest_sha = latest_main_sha_blocking()?;
    if latest_sha.is_empty() {
        return Ok(PreparedUpdate::None {
            current: current_hash.to_string(),
        });
    }

    let current_short = if current_hash.len() >= 7 {
        &current_hash[..7]
    } else {
        current_hash
    };

    if current_short == latest_sha {
        crate::logging::info(&format!("Main channel: up to date ({})", current_short));
        return Ok(PreparedUpdate::None {
            current: format!("main-{}", current_short),
        });
    }

    crate::logging::info(&format!(
        "Main channel: new commit {} -> {}",
        current_short, latest_sha
    ));

    if has_cargo() {
        let repo_dir = source_build_repo_dir()?;
        let repo_exists = repo_dir.join(".git").exists();
        let has_previous_build = build::release_binary_path(&repo_dir).exists();
        let metadata = UpdateMetadata::load().unwrap_or_default();
        let duration = estimate_source_update_duration(
            repo_exists,
            has_previous_build,
            metadata.last_source_update_secs,
        );
        let action = if repo_exists {
            if has_previous_build {
                "git pull + cargo build with a warm build cache"
            } else {
                "git pull + cargo build"
            }
        } else {
            "initial clone + cargo build"
        };
        let summary = format!(
            "Source update {} → main-{} requires {} ({}). Running in the background and will reload when it is ready.",
            current_short,
            latest_sha,
            action,
            format_duration_estimate(duration)
        );
        return Ok(PreparedUpdate::MainSource {
            latest_sha,
            estimate: update_estimate(summary, duration),
        });
    }

    crate::logging::info("Main channel: cargo not found, falling back to latest release");
    prepare_stable_update_blocking()
}

pub fn prepare_update_blocking() -> Result<PreparedUpdate> {
    let channel = crate::config::config().features.update_channel;
    match channel {
        crate::config::UpdateChannel::Main => prepare_main_update_blocking(),
        crate::config::UpdateChannel::Stable => prepare_stable_update_blocking(),
        crate::config::UpdateChannel::Preview => prepare_preview_update_blocking(),
    }
}

/// Log the full error and return a single short line for the UI.
///
/// Update failures come from many layers and are often multi-line, so the
/// verbose text belongs in the log while the card/notice stay one line.
fn short_update_error(context: &str, error: &anyhow::Error) -> String {
    crate::logging::warn(&format!("update: {}: {:#}", context, error));
    summarize_update_error(&format!("{:#}", error))
}

pub fn spawn_background_session_update(session_id: String) {
    std::thread::spawn(move || {
        use crate::bus::{Bus, BusEvent, ClientMaintenanceAction, SessionUpdateStatus};

        let action = ClientMaintenanceAction::Update;

        let publish = |status| Bus::global().publish(BusEvent::SessionUpdateStatus(status));

        match prepare_update_blocking() {
            Ok(PreparedUpdate::None { current }) => {
                publish(SessionUpdateStatus::NoUpdate {
                    session_id,
                    current,
                });
            }
            Ok(PreparedUpdate::Stable { release, estimate }) => {
                publish(SessionUpdateStatus::Status {
                    session_id: session_id.clone(),
                    action,
                    message: estimate.summary,
                });
                publish(SessionUpdateStatus::Status {
                    session_id: session_id.clone(),
                    action,
                    message: format!(
                        "Downloading {} (estimated {})...",
                        release.tag_name,
                        format_duration_estimate(estimate.duration)
                    ),
                });
                let progress_session_id = session_id.clone();
                let progress_version = release.tag_name.clone();
                match download_and_install_blocking_with_progress(&release, |progress| {
                    publish(SessionUpdateStatus::Status {
                        session_id: progress_session_id.clone(),
                        action,
                        message: format!(
                            "{} {}",
                            progress_version,
                            format_download_progress_bar(progress)
                        ),
                    });
                }) {
                    Ok(_) => publish(SessionUpdateStatus::ReadyToReload {
                        session_id,
                        action,
                        version: release.tag_name,
                    }),
                    Err(error) => publish(SessionUpdateStatus::Error {
                        session_id,
                        action,
                        message: short_update_error("update failed", &error),
                    }),
                }
            }
            Ok(PreparedUpdate::MainSource {
                latest_sha,
                estimate,
            }) => {
                publish(SessionUpdateStatus::Status {
                    session_id: session_id.clone(),
                    action,
                    message: estimate.summary,
                });
                publish(SessionUpdateStatus::Status {
                    session_id: session_id.clone(),
                    action,
                    message: format!(
                        "Building main-{} in the background (estimated {})...",
                        latest_sha,
                        format_duration_estimate(estimate.duration)
                    ),
                });
                match install_main_source_update_blocking(&latest_sha) {
                    Ok(_) => publish(SessionUpdateStatus::ReadyToReload {
                        session_id,
                        action,
                        version: format!("main-{}", latest_sha),
                    }),
                    Err(error) => publish(SessionUpdateStatus::Error {
                        session_id,
                        action,
                        message: short_update_error("update failed", &error),
                    }),
                }
            }
            Err(error) => publish(SessionUpdateStatus::Error {
                session_id,
                action,
                message: short_update_error("update check failed", &error),
            }),
        }
    });
}

pub fn check_for_update_blocking() -> Result<Option<GitHubRelease>> {
    check_for_update_with_channel_blocking(None)
}

/// Check for updates on the main branch (cutting edge channel).
/// Compares the current binary's git hash against the latest commit on main.
/// If a new commit is found:
///   - Tries to build from source if cargo is available
///   - Falls back to latest GitHub Release if not
fn check_for_main_update_blocking() -> Result<Option<GitHubRelease>> {
    if is_release_build() {
        crate::logging::info(
            "Main channel: public binary releases do not publish source; checking latest stable release",
        );
        return update_preview::check_for_stable_update_blocking();
    }

    let current_hash = rayucode_build_meta::git_hash();
    if current_hash.is_empty() || current_hash == "unknown" {
        crate::logging::info("Main channel: no git hash in binary, skipping update check");
        return Ok(None);
    }

    let latest_sha = latest_main_sha_blocking()?;

    if latest_sha.is_empty() {
        return Ok(None);
    }

    // Compare short hashes
    let current_short = if current_hash.len() >= 7 {
        &current_hash[..7]
    } else {
        current_hash
    };

    if current_short == latest_sha {
        crate::logging::info(&format!("Main channel: up to date ({})", current_short));
        return Ok(None);
    }

    crate::logging::info(&format!(
        "Main channel: new commit {} -> {}",
        current_short, latest_sha
    ));

    // Try to build from source
    if has_cargo() {
        crate::logging::info("Main channel: cargo found, attempting build from source");
        match install_main_source_update_blocking(&latest_sha) {
            Ok(_) => {
                return Ok(Some(synthetic_main_release(&latest_sha)));
            }
            Err(e) => {
                crate::logging::error(&format!("Main channel: build failed: {}", e));
                // Fall through to release fallback
            }
        }
    } else {
        crate::logging::info("Main channel: cargo not found, falling back to latest release");
    }

    // Fallback: use latest stable release if available
    if let Ok(release) = fetch_latest_release_blocking()
        && platform_asset(&release).is_ok()
        && release_is_update(&release)?
    {
        return Ok(Some(release));
    }

    Ok(None)
}

/// Check if cargo is available on the system
fn has_cargo() -> bool {
    std::process::Command::new("cargo")
        .arg("--version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// Build rayu from source by cloning/pulling the repo and running cargo build
fn build_from_source() -> Result<PathBuf> {
    let started = Instant::now();
    let build_dir = source_build_root()?;
    fs::create_dir_all(&build_dir)?;

    let repo_dir = build_dir.join("rayu");

    if repo_dir.join(".git").exists() {
        // Pull latest
        crate::logging::info("Main channel: pulling latest from main...");
        let mut pull_cmd = std::process::Command::new("git");
        pull_cmd
            .args(["pull", "--ff-only", "origin", "main"])
            .current_dir(&repo_dir);
        crate::platform::apply_no_console_window(&mut pull_cmd);
        let output = pull_cmd.output().context("Failed to run git pull")?;

        if !output.status.success() {
            // If pull fails (e.g. diverged), reset to origin/main
            let summary = summarize_git_pull_failure(&output.stderr);
            crate::logging::warn(&format!("{}, trying reset", summary));
            let mut fetch_cmd = std::process::Command::new("git");
            fetch_cmd
                .args(["fetch", "origin", "main"])
                .current_dir(&repo_dir);
            crate::platform::apply_no_console_window(&mut fetch_cmd);
            let output = fetch_cmd.output().context("Failed to run git fetch")?;
            if !output.status.success() {
                anyhow::bail!(
                    "git fetch failed: {}",
                    String::from_utf8_lossy(&output.stderr)
                );
            }
            let mut reset_cmd = std::process::Command::new("git");
            reset_cmd
                .args(["reset", "--hard", "origin/main"])
                .current_dir(&repo_dir);
            crate::platform::apply_no_console_window(&mut reset_cmd);
            let output = reset_cmd.output().context("Failed to run git reset")?;
            if !output.status.success() {
                anyhow::bail!(
                    "git reset failed: {}",
                    String::from_utf8_lossy(&output.stderr)
                );
            }
        }
    } else {
        // Clone
        crate::logging::info("Main channel: cloning repository...");
        let clone_url = format!("https://github.com/{}.git", GITHUB_REPO);
        let mut clone_cmd = std::process::Command::new("git");
        clone_cmd
            .args([
                "clone", "--depth", "1", "--branch", "main", &clone_url, "rayu",
            ])
            .current_dir(&build_dir);
        crate::platform::apply_no_console_window(&mut clone_cmd);
        let output = clone_cmd.output().context("Failed to run git clone")?;

        if !output.status.success() {
            anyhow::bail!(
                "git clone failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
    }

    // Build
    crate::logging::info("Main channel: building with cargo...");
    let output = std::process::Command::new("cargo")
        .args(["build", "--release"])
        .current_dir(&repo_dir)
        .env("RAYU_RELEASE_BUILD", "1")
        .output()
        .context("Failed to run cargo build")?;

    if !output.status.success() {
        anyhow::bail!(
            "cargo build failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    let binary = build::release_binary_path(&repo_dir);
    if !binary.exists() {
        anyhow::bail!("Built binary not found at {}", binary.display());
    }

    record_source_update_duration(started.elapsed());

    Ok(binary)
}

/// Download an asset into memory, retrying with HTTP Range resume so a slow or
/// flaky connection recovers instead of restarting from zero.
///
/// Returns the full asset bytes plus the best-known total size (for callers
/// that want a final size). Progress callbacks are invoked across retries using
/// the cumulative bytes already on disk, so the UI never appears to go
/// backwards when a stalled connection reconnects.
#[cfg_attr(not(test), allow(dead_code))]
fn download_asset_with_resume(
    client: &reqwest::blocking::Client,
    download_url: &str,
    total_hint: Option<u64>,
    on_progress: &mut impl FnMut(DownloadProgress),
) -> Result<(Vec<u8>, Option<u64>)> {
    let mut bytes: Vec<u8> =
        Vec::with_capacity(total_hint.unwrap_or_default().min(usize::MAX as u64) as usize);
    let mut total = total_hint;
    let mut next_progress_at = 0_u64;
    let mut last_error: Option<anyhow::Error> = None;
    // Count only *consecutive stalls* (attempts that made no forward progress).
    // A slow-but-advancing download resets this and keeps resuming, so it can
    // take as long as it needs; only a genuinely stuck connection gives up.
    let mut stalls = 0_usize;
    let mut attempt = 0_usize;

    on_progress(DownloadProgress {
        downloaded: 0,
        total,
    });

    while stalls < DOWNLOAD_MAX_ATTEMPTS {
        attempt += 1;
        let resume_from = bytes.len() as u64;
        let mut request = client.get(download_url);
        if resume_from > 0 {
            // Ask the server to continue where we left off.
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
        if resume_from > 0 && status == reqwest::StatusCode::OK {
            // Server ignored the Range header and is resending from the start;
            // discard the partial buffer so we don't corrupt the result.
            bytes.clear();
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

        // Establish the total size. For a 206 response, content-length is the
        // remaining bytes, so prefer the original hint / Content-Range total.
        if total.is_none() {
            total = content_range_total(&response).or_else(|| {
                if status == reqwest::StatusCode::PARTIAL_CONTENT {
                    response
                        .content_length()
                        .map(|len| len.saturating_add(bytes.len() as u64))
                } else {
                    response.content_length()
                }
            });
        }

        let before = bytes.len() as u64;
        let read_result = read_response_into(
            response,
            &mut bytes,
            &mut next_progress_at,
            total,
            on_progress,
        );
        let made_progress = bytes.len() as u64 > before;

        match read_result {
            Ok(()) => {
                let downloaded = bytes.len() as u64;
                // If we know the total and fell short, treat as a stall and retry.
                if let Some(total) = total
                    && downloaded < total
                {
                    last_error = Some(anyhow::anyhow!(
                        "Download ended early ({} of {} bytes)",
                        downloaded,
                        total
                    ));
                    log_download_retry_short(attempt, downloaded, total);
                    stalls = if made_progress { 0 } else { stalls + 1 };
                    continue;
                }
                on_progress(DownloadProgress { downloaded, total });
                return Ok((bytes, total));
            }
            Err(err) => {
                let downloaded = bytes.len() as u64;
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

fn read_response_into(
    mut response: reqwest::blocking::Response,
    bytes: &mut Vec<u8>,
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
        bytes.extend_from_slice(&buffer[..read]);
        let downloaded = bytes.len() as u64;
        if downloaded >= *next_progress_at || total.is_some_and(|total| downloaded >= total) {
            on_progress(DownloadProgress { downloaded, total });
            *next_progress_at = downloaded.saturating_add(DOWNLOAD_PROGRESS_UPDATE_STEP);
        }
    }
    Ok(())
}

fn content_range_total(response: &reqwest::blocking::Response) -> Option<u64> {
    // Content-Range: bytes 200-1023/1024
    response
        .headers()
        .get(reqwest::header::CONTENT_RANGE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.rsplit('/').next())
        .and_then(|total| total.trim().parse::<u64>().ok())
}

fn log_download_retry(attempt: usize, resume_from: u64, err: &impl std::fmt::Display) {
    crate::logging::warn(&format!(
        "Update download attempt {}/{} failed at {} bytes: {}; retrying with resume",
        attempt, DOWNLOAD_MAX_ATTEMPTS, resume_from, err
    ));
}

fn log_download_retry_status(attempt: usize, resume_from: u64, status: reqwest::StatusCode) {
    crate::logging::warn(&format!(
        "Update download attempt {}/{} got status {} at {} bytes; retrying with resume",
        attempt, DOWNLOAD_MAX_ATTEMPTS, status, resume_from
    ));
}

fn log_download_retry_short(attempt: usize, downloaded: u64, total: u64) {
    crate::logging::warn(&format!(
        "Update download attempt {}/{} ended early ({} of {} bytes); retrying with resume",
        attempt, DOWNLOAD_MAX_ATTEMPTS, downloaded, total
    ));
}

fn download_and_verify_asset_to_part(
    client: &reqwest::blocking::Client,
    release: &GitHubRelease,
    asset: &GitHubAsset,
    part_path: &Path,
    on_progress: &mut impl FnMut(DownloadProgress),
) -> Result<()> {
    let total_hint = (asset._size > 0).then_some(asset._size);
    let had_existing_part = fs::metadata(part_path)
        .map(|m| m.len() > 0)
        .unwrap_or(false);

    update_delta::download_asset_to_file_with_resume(
        client,
        &asset.browser_download_url,
        part_path,
        total_hint,
        on_progress,
    )?;

    match verify_asset_checksum_file_if_available(client, release, asset, part_path) {
        Ok(()) => Ok(()),
        Err(err) if had_existing_part && err.to_string().contains("Checksum mismatch") => {
            // A previously interrupted `.part` file may have been stale or
            // corrupted on disk. Discard it and retry once from byte 0 before
            // failing closed on checksum mismatch.
            crate::logging::warn(&format!(
                "update: resumed partial download {} failed checksum verification ({}); retrying fresh download",
                asset.name, err
            ));
            let _ = fs::remove_file(part_path);
            update_delta::download_asset_to_file_with_resume(
                client,
                &asset.browser_download_url,
                part_path,
                total_hint,
                on_progress,
            )?;
            if let Err(retry_err) =
                verify_asset_checksum_file_if_available(client, release, asset, part_path)
            {
                let _ = fs::remove_file(part_path);
                return Err(retry_err);
            }
            Ok(())
        }
        Err(err) => {
            if err.to_string().contains("Checksum mismatch") {
                let _ = fs::remove_file(part_path);
            }
            Err(err)
        }
    }
}

fn write_shared_store_verification_metadata(
    version: &str,
    versioned_path: &Path,
    asset_name: &str,
) {
    let Some(version_dir) = versioned_path.parent() else {
        return;
    };
    let digest =
        match rayucode_build_support::write_version_sha256_manifest(version_dir, versioned_path) {
            Ok(d) => d,
            Err(error) => {
                crate::logging::warn(&format!(
                    "update: failed to write {} for {}: {error}",
                    rayucode_build_support::MANAGED_SHA256_FILENAME,
                    version
                ));
                return;
            }
        };
    let Ok(builds_dir) = build::builds_dir() else {
        return;
    };
    let managed_path = builds_dir.join("managed-binary.json");
    let record = serde_json::json!({
        "version": version,
        "binaryPath": versioned_path.display().to_string(),
        "installedAt": chrono::Utc::now().to_rfc3339(),
        "assetName": asset_name,
        "sha256": digest,
    });
    if let Err(error) = crate::storage::write_json(&managed_path, &record) {
        crate::logging::warn(&format!(
            "update: failed to refresh {}: {error}",
            managed_path.display()
        ));
    }
}

/// Windows refuses to start a program without a trusted signature while Smart
/// App Control is on. Switching to such a version would leave no working rayu.
#[cfg(windows)]
fn ensure_windows_allows(binary: &Path) -> Result<()> {
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    match Command::new(binary)
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
    {
        Ok(mut child) => {
            // It started, which is all that matters here.
            let _ = child.kill();
            let _ = child.wait();
            Ok(())
        }
        Err(error) => app_control_result(&error),
    }
}

#[cfg(not(windows))]
fn ensure_windows_allows(_binary: &Path) -> Result<()> {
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

fn finalize_installed_release(
    release: &GitHubRelease,
    version: &str,
    versioned_path: &Path,
    asset_name: &str,
    installed_from_url: &str,
    started: Instant,
    record_duration: bool,
) -> Result<()> {
    ensure_windows_allows(versioned_path)?;
    write_shared_store_verification_metadata(version, versioned_path, asset_name);
    if let Err(error) = build::advance_shared_server_if_tracking_stable(version) {
        crate::logging::warn(&format!(
            "update: failed to advance shared-server channel to {}: {}",
            version, error
        ));
    }
    build::update_stable_symlink(version)?;
    build::update_current_symlink(version)?;
    build::update_launcher_symlink_to_current()?;

    let mut metadata = UpdateMetadata::load().unwrap_or_default();
    metadata.installed_version = Some(release.tag_name.clone());
    metadata.installed_from = Some(installed_from_url.to_string());
    metadata.last_check = SystemTime::now();
    metadata.save()?;
    if record_duration {
        record_release_update_duration(started.elapsed());
    }
    Ok(())
}

pub fn download_and_install_blocking_with_progress(
    release: &GitHubRelease,
    mut on_progress: impl FnMut(DownloadProgress),
) -> Result<PathBuf> {
    let started = Instant::now();
    let full_asset = platform_asset(release)?;
    let version = release.tag_name.trim_start_matches('v');

    // Serialize concurrent CLI processes so multiple open tabs never download
    // N copies of the same release or race extracting into `builds/versions/<v>`.
    let _install_lock = update_delta::acquire_update_lock()?;
    let versions_dir = build::builds_dir()?.join("versions");

    // If another process already installed this version while we waited (or
    // earlier), reuse the verified installation immediately with zero download.
    if let Some(existing_path) =
        update_delta::existing_installed_version_binary(&versions_dir, version)
    {
        crate::logging::info(&format!(
            "update: {} is already installed at {}; skipping redundant download",
            release.tag_name,
            existing_path.display()
        ));
        finalize_installed_release(
            release,
            version,
            &existing_path,
            &full_asset.name,
            &full_asset.browser_download_url,
            started,
            false,
        )?;
        return Ok(existing_path);
    }

    // The `timeout` here applies per request. Since each retry below is a
    // separate request, this acts as a *per-attempt* budget rather than a cap
    // on the whole asset: a slow-but-progressing download resumes via HTTP
    // Range across attempts, and partial downloads persist on disk across
    // process restarts.
    let client = reqwest::blocking::Client::builder()
        .connect_timeout(DOWNLOAD_CONNECT_TIMEOUT)
        .timeout(DOWNLOAD_ATTEMPT_TIMEOUT)
        .user_agent("rayu-updater")
        .build()?;

    // Fast path: if the release provides a verified zstd `--patch-from` delta
    // whose base binary matches a locally installed version, download only the
    // compact delta and reconstruct the new version directly in staging.
    if let Some(delta) = update_delta::find_matching_delta_asset(release, full_asset) {
        crate::logging::info(&format!(
            "update: using incremental delta {} ({} bytes from v{}) instead of full {} ({} bytes)",
            delta.asset.name,
            delta.asset._size,
            delta.from_version,
            full_asset.name,
            full_asset._size
        ));
        match update_delta::download_part_path(&release.tag_name, &delta.asset.name).and_then(
            |delta_part| {
                download_and_verify_asset_to_part(
                    &client,
                    release,
                    delta.asset,
                    &delta_part,
                    &mut on_progress,
                )?;
                let installed = update_delta::extract_archive_to_version_dir(
                    &delta_part,
                    update_delta::ArchiveKind::DeltaTarZst {
                        base_binary_path: &delta.base_binary_path,
                    },
                    &versions_dir,
                    version,
                );
                let _ = fs::remove_file(&delta_part);
                installed
            },
        ) {
            Ok(versioned_path) => {
                finalize_installed_release(
                    release,
                    version,
                    &versioned_path,
                    &delta.asset.name,
                    &delta.asset.browser_download_url,
                    started,
                    true,
                )?;
                return Ok(versioned_path);
            }
            Err(delta_err) => {
                crate::logging::warn(&format!(
                    "update: incremental delta {} failed ({:#}); falling back to full release archive {}",
                    delta.asset.name, delta_err, full_asset.name
                ));
            }
        }
    }

    // Full download path (`.tar.zst` preferred, then `.tar.gz`, then raw binary).
    let full_part = update_delta::download_part_path(&release.tag_name, &full_asset.name)?;
    download_and_verify_asset_to_part(&client, release, full_asset, &full_part, &mut on_progress)?;

    let versioned_path = if full_asset.name.ends_with(".tar.zst") {
        update_delta::extract_archive_to_version_dir(
            &full_part,
            update_delta::ArchiveKind::TarZst,
            &versions_dir,
            version,
        )?
    } else if full_asset.name.ends_with(".tar.gz") {
        update_delta::extract_archive_to_version_dir(
            &full_part,
            update_delta::ArchiveKind::TarGz,
            &versions_dir,
            version,
        )?
    } else {
        crate::platform::set_permissions_executable(&full_part)?;
        let versioned_path = build::install_binary_at_version(&full_part, version)?;
        patch_termux_interpreter_if_needed(&versioned_path)?;
        versioned_path
    };
    let _ = fs::remove_file(&full_part);

    finalize_installed_release(
        release,
        version,
        &versioned_path,
        &full_asset.name,
        &full_asset.browser_download_url,
        started,
        true,
    )?;
    Ok(versioned_path)
}

const TERMUX_PREFIX: &str = "/data/data/com.termux/files/usr";

/// Termux detection matching scripts/install.sh.
fn is_termux_env(
    termux_version: Option<&str>,
    prefix: Option<&str>,
    prefix_dir_exists: bool,
) -> bool {
    termux_version.is_some_and(|v| !v.is_empty())
        || prefix == Some(TERMUX_PREFIX)
        || prefix_dir_exists
}

/// Termux glibc loader path for the given arch, if supported.
fn termux_glibc_interpreter(os: &str, arch: &str) -> Option<String> {
    if os != "linux" {
        return None;
    }
    let loader = match arch {
        "aarch64" | "arm64" => "ld-linux-aarch64.so.1",
        "x86_64" => "ld-linux-x86-64.so.2",
        _ => return None,
    };
    Some(format!("{TERMUX_PREFIX}/glibc/lib/{loader}"))
}

fn patch_termux_interpreter_if_needed(binary: &Path) -> Result<()> {
    let termux_version = std::env::var("TERMUX_VERSION").ok();
    let prefix = std::env::var("PREFIX").ok();
    if !is_termux_env(
        termux_version.as_deref(),
        prefix.as_deref(),
        Path::new(TERMUX_PREFIX).is_dir(),
    ) {
        return Ok(());
    }
    let Some(interpreter) = termux_glibc_interpreter(std::env::consts::OS, std::env::consts::ARCH)
    else {
        return Ok(());
    };
    if !Path::new(&interpreter).exists() {
        anyhow::bail!(
            "Termux detected but glibc loader {interpreter} is missing; run 'pkg install -y glibc-repo && apt update && pkg install -y glibc gcc-libs-glibc patchelf' and retry the update"
        );
    }
    let glibc_lib_dir = format!("{TERMUX_PREFIX}/glibc/lib");
    let status = std::process::Command::new("patchelf")
        .arg("--set-interpreter")
        .arg(&interpreter)
        .arg("--set-rpath")
        .arg(&glibc_lib_dir)
        .arg(binary)
        .status();
    match status {
        Ok(s) if s.success() => {
            crate::logging::info(&format!(
                "update: patched Termux glibc ELF interpreter: {interpreter}"
            ));
            Ok(())
        }
        Ok(s) => anyhow::bail!(
            "Failed to patch rayu ELF interpreter for Termux glibc (patchelf exited with {s}); update not applied"
        ),
        Err(e) => anyhow::bail!(
            "Termux detected but patchelf could not be run ({e}); run 'pkg install patchelf' and retry the update"
        ),
    }
}

#[cfg(test)]
#[path = "update_termux_tests.rs"]
mod termux_tests;

pub fn check_and_maybe_update(auto_install: bool) -> UpdateCheckResult {
    use crate::bus::{Bus, BusEvent, UpdateStatus};

    if !should_auto_update() {
        return UpdateCheckResult::NoUpdate;
    }

    let metadata = UpdateMetadata::load().unwrap_or_default();
    if !metadata.should_check() {
        return UpdateCheckResult::NoUpdate;
    }

    Bus::global().publish(BusEvent::UpdateStatus(UpdateStatus::Checking));

    match check_for_update_blocking() {
        Ok(Some(release)) => {
            let current = rayucode_build_meta::version().to_string();
            let latest = release.tag_name.clone();

            Bus::global().publish(BusEvent::UpdateStatus(UpdateStatus::Available {
                current: current.clone(),
                latest: latest.clone(),
            }));

            if auto_install {
                let progress_version = latest.clone();
                match download_and_install_blocking_with_progress(&release, |progress| {
                    Bus::global().publish(BusEvent::UpdateStatus(UpdateStatus::Downloading {
                        version: progress_version.clone(),
                        downloaded: progress.downloaded,
                        total: progress.total,
                    }));
                }) {
                    Ok(path) => {
                        Bus::global().publish(BusEvent::UpdateStatus(UpdateStatus::Installed {
                            version: latest.clone(),
                        }));
                        UpdateCheckResult::UpdateInstalled {
                            version: latest,
                            path,
                        }
                    }
                    Err(e) => {
                        let msg = format!("Failed to install: {}", e);
                        Bus::global()
                            .publish(BusEvent::UpdateStatus(UpdateStatus::Error(msg.clone())));
                        UpdateCheckResult::Error(msg)
                    }
                }
            } else {
                let mut metadata = UpdateMetadata::load().unwrap_or_default();
                metadata.last_check = SystemTime::now();
                let _ = metadata.save();
                UpdateCheckResult::UpdateAvailable {
                    current,
                    latest,
                    _release: release,
                }
            }
        }
        Ok(None) => {
            repair_stale_shared_server_after_no_update();
            Bus::global().publish(BusEvent::UpdateStatus(UpdateStatus::UpToDate));
            let mut metadata = UpdateMetadata::load().unwrap_or_default();
            metadata.last_check = SystemTime::now();
            let _ = metadata.save();
            UpdateCheckResult::NoUpdate
        }
        Err(e) => {
            let msg = short_update_error("update check failed", &e);
            if is_rate_limit_error(&msg) {
                // Throttling is not an update failure and there is nothing the
                // user needs to do, so keep it out of the UI. The backoff was
                // already persisted, so we stop retrying too.
                crate::logging::info(&msg);
                Bus::global().publish(BusEvent::UpdateStatus(UpdateStatus::UpToDate));
                return UpdateCheckResult::NoUpdate;
            }
            Bus::global().publish(BusEvent::UpdateStatus(UpdateStatus::Error(msg.clone())));
            UpdateCheckResult::Error(msg)
        }
    }
}

fn repair_stale_shared_server_after_no_update() {
    match build::repair_stale_shared_server_channel() {
        Ok(build::SharedServerRepair::Repaired {
            previous,
            repaired_to,
        }) => {
            crate::logging::info(&format!(
                "update: repaired stale shared-server channel {:?} -> {} after no-op update check",
                previous, repaired_to
            ));
        }
        Ok(build::SharedServerRepair::AlreadyCurrent) => {}
        Err(error) => {
            crate::logging::warn(&format!(
                "update: failed to repair stale shared-server channel after no-op update check: {}",
                error
            ));
        }
    }
}

#[cfg(test)]
#[path = "update_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "update_github_auth_tests.rs"]
mod github_auth_tests;
