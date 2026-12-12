//! `rayu --claude-app`: point Claude Desktop at this machine's Rayu bridge.
//!
//! Claude Desktop only learns its inference endpoint from its own settings, so
//! this flow writes the managed profile (see [`desktop_profile`]) and then makes
//! the change visible by opening the app or restarting it after a confirmed
//! quit. Everything that touches the OS goes through [`Host`] so the sequencing
//! is testable on any platform.

use anyhow::{Context, Result, anyhow, bail};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use super::{LaunchOptions, common};

// Declared here rather than from `claude_launch/mod.rs` so this file owns its own
// profile layer.
#[path = "desktop_profile.rs"]
mod desktop_profile;

use desktop_profile::{CatalogRow, Os, Targets};

const DOWNLOAD_URL: &str = "https://claude.com/download";
const SUCCESS_MESSAGE: &str =
    "Claude Desktop profile changed to Rayu.\nTo restore: rayu --claude-app-restore";
const RESTORED_MESSAGE: &str = "Claude Desktop restored to the usual Claude profile.";
const LAUNCH_PROMPT: &str = "Restart Claude Desktop to use Rayu?";
const RESTORE_PROMPT: &str = "Restart Claude Desktop to use the usual Claude profile?";
const DECLINED_MESSAGE: &str = "Quit and reopen Claude Desktop when ready";

/// How long the app gets to exit before we give up on the restart.
const EXIT_DEADLINE: Duration = Duration::from_secs(30);
const EXIT_POLL: Duration = Duration::from_millis(200);
/// Ceiling for the Desktop model-catalog request.
const CATALOG_TIMEOUT: Duration = Duration::from_secs(5);

/// The OS-facing operations this flow performs. Each is a boxed closure so tests
/// can substitute fakes that keep state.
type RunningProbe = Box<dyn Fn() -> Result<bool>>;
type QuitApp = Box<dyn Fn() -> Result<()>>;
type OpenApp = Box<dyn Fn(&Path) -> Result<()>>;
type ConsentPrompt = Box<dyn Fn(&str, bool, bool) -> Result<bool>>;
type Pause = Box<dyn Fn(Duration)>;

struct Host {
    is_running: RunningProbe,
    quit: QuitApp,
    open: OpenApp,
    consent: ConsentPrompt,
    pause: Pause,
}

impl Host {
    fn native() -> Self {
        Self {
            is_running: Box::new(app_is_running),
            quit: Box::new(quit_app),
            open: Box::new(open_app_path),
            consent: Box::new(common::confirm),
            pause: Box::new(std::thread::sleep),
        }
    }
}

/// Write the Rayu profile, then open or restart Claude Desktop.
pub(crate) async fn run(opts: &LaunchOptions) -> Result<()> {
    let os = Os::current();
    ensure_supported(os)?;

    let home = dirs::home_dir().ok_or_else(|| anyhow!("No home directory"))?;
    let app = detect_app(os, &home)?;
    let targets = targets_for(os, &home)?;

    let port = crate::config::config().claude_bridge.desktop_port;
    let base_url = crate::claude_bridge::desktop_base_url(port);

    common::ensure_daemon_and_bridge(&base_url).await?;
    common::require_rayu_credentials()?;
    let token = common::bridge_token()?;
    let models = fetch_desktop_catalog(&base_url, &token).await;
    let auto_mode = auto_mode_enabled();

    // Applied before launch and again after Claude exits, so it must be callable
    // more than once and own everything it needs.
    let apply = {
        let base_url = base_url.clone();
        move || {
            desktop_profile::configure(&targets, &base_url, &token, auto_mode, &models)
                .with_context(|| "write the Claude Desktop profile")
        }
    };

    apply()?;
    println!("{SUCCESS_MESSAGE}");

    launch_or_restart(
        &Host::native(),
        Some(&app),
        LAUNCH_PROMPT,
        Consent::from(opts),
        &apply,
    )
}

/// Restore Claude's usual profile, then open or restart Claude Desktop.
pub(crate) async fn restore(opts: &LaunchOptions) -> Result<()> {
    let os = Os::current();
    ensure_supported(os)?;

    let home = dirs::home_dir().ok_or_else(|| anyhow!("No home directory"))?;
    let targets = targets_for(os, &home)?;

    desktop_profile::restore(&targets)?;
    println!("{RESTORED_MESSAGE}");

    // No app means nothing is running to restart: the restored profile takes
    // effect the next time Claude Desktop opens.
    let Some(app) = find_app(os, &home) else {
        return Ok(());
    };

    launch_or_restart(
        &Host::native(),
        Some(&app),
        RESTORE_PROMPT,
        Consent::from(opts),
        &move || {
            desktop_profile::restore(&targets)
                .with_context(|| "restore the usual Claude Desktop profile")
        },
    )
}

/// How often the daemon re-reads the catalog for the Desktop profile. Matches the
/// shared Rayu catalog TTL, so each pass sees at most one gateway refresh.
const PROFILE_SYNC_INTERVAL: Duration = Duration::from_secs(5 * 60);
/// First pass shortly after startup, once the bridge listeners are up.
const PROFILE_SYNC_DELAY: Duration = Duration::from_secs(30);

/// Keep a Rayu-managed Claude Desktop profile's model list in step with the
/// live Rayu catalog for as long as the daemon runs, so a model the gateway
/// adds later shows up without re-running `rayu --claude-app`. Does nothing on
/// Linux, when the bridge is disabled, or while Desktop uses another profile.
pub(crate) fn spawn_profile_sync() {
    let os = Os::current();
    if ensure_supported(os).is_err() || !crate::config::config().claude_bridge.enabled {
        return;
    }
    let Some(home) = dirs::home_dir() else {
        return;
    };
    tokio::spawn(async move {
        tokio::time::sleep(PROFILE_SYNC_DELAY).await;
        loop {
            if let Err(error) = sync_profile_once(os, &home).await {
                crate::logging::warn(&format!("Claude Desktop model sync failed: {error:#}"));
            }
            tokio::time::sleep(PROFILE_SYNC_INTERVAL).await;
        }
    });
}

async fn sync_profile_once(os: Os, home: &Path) -> Result<()> {
    let targets = targets_for(os, home)?;
    let port = crate::config::config().claude_bridge.desktop_port;
    if !desktop_profile::uses_bridge_at(&targets, port) {
        return Ok(());
    }
    let base_url = crate::claude_bridge::desktop_base_url(port);
    let token = common::bridge_token()?;
    let models = request_desktop_catalog(&base_url, &token).await?;
    desktop_profile::sync_models(&targets, port, &models)
}

fn ensure_supported(os: Os) -> Result<()> {
    if os == Os::Linux {
        bail!("Claude Desktop is only available on macOS and Windows");
    }
    Ok(())
}

fn targets_for(os: Os, home: &Path) -> Result<Targets> {
    let local = local_app_data(home);
    desktop_profile::targets_for(os, home, Some(&local))
}

/// Auto mode defaults on; `RAYU_CLAUDE_APP_AUTO_MODE=0` turns it off without
/// adding a config key that would need its own documentation surface.
fn auto_mode_enabled() -> bool {
    auto_mode_from(std::env::var("RAYU_CLAUDE_APP_AUTO_MODE").ok().as_deref())
}

fn auto_mode_from(value: Option<&str>) -> bool {
    match value {
        Some(value) => !matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "0" | "false" | "no" | "off"
        ),
        None => true,
    }
}

#[derive(Clone, Copy)]
struct Consent {
    yes: bool,
    interactive: bool,
}

impl From<&LaunchOptions> for Consent {
    fn from(opts: &LaunchOptions) -> Self {
        Self {
            yes: opts.yes,
            interactive: opts.interactive,
        }
    }
}

/// Open the app when it is stopped; otherwise ask before restarting it, because
/// quiting Claude Desktop throws away whatever conversation is open.
fn launch_or_restart(
    host: &Host,
    app: Option<&Path>,
    prompt: &str,
    consent: Consent,
    reapply: &dyn Fn() -> Result<()>,
) -> Result<()> {
    let running = (host.is_running)().context("check whether Claude Desktop is running")?;
    if !running {
        return open_desktop(host, app);
    }
    if !(host.consent)(prompt, consent.yes, consent.interactive)? {
        println!("{DECLINED_MESSAGE}");
        return Ok(());
    }
    restart_desktop(host, app, reapply, EXIT_DEADLINE)
}

fn restart_desktop(
    host: &Host,
    app: Option<&Path>,
    reapply: &dyn Fn() -> Result<()>,
    deadline: Duration,
) -> Result<()> {
    (host.quit)().context("quit Claude Desktop")?;
    wait_for_exit(host, deadline)?;

    // Claude persists its settings while shutting down, which would otherwise
    // clobber the profile with the values it had in memory. Reapply now that the
    // process is gone, then reopen.
    if let Err(reapply_error) = reapply() {
        let reapply_error = reapply_error.context("reapply the Claude Desktop profile");
        if let Err(open_error) = open_desktop(host, app) {
            return Err(reapply_error.context(format!(
                "also could not reopen Claude Desktop: {open_error:#}"
            )));
        }
        return Err(reapply_error);
    }
    open_desktop(host, app)
}

fn wait_for_exit(host: &Host, timeout: Duration) -> Result<()> {
    let deadline = Instant::now() + timeout;
    loop {
        let running =
            (host.is_running)().context("check whether Claude Desktop is still running")?;
        if !running {
            return Ok(());
        }
        if Instant::now() >= deadline {
            bail!("Claude Desktop did not quit; quit it manually and re-run the command");
        }
        (host.pause)(EXIT_POLL);
    }
}

fn open_desktop(host: &Host, app: Option<&Path>) -> Result<()> {
    let app = app.ok_or_else(|| {
        anyhow!("Claude Desktop was not found. Install it from {DOWNLOAD_URL}, then re-run.")
    })?;
    (host.open)(app).with_context(|| format!("open {}", app.display()))
}

// ---------------------------------------------------------------------------
// OS integration
// ---------------------------------------------------------------------------

fn detect_app(os: Os, home: &Path) -> Result<PathBuf> {
    find_app(os, home).ok_or_else(|| {
        anyhow!("Claude Desktop was not found. Install it from {DOWNLOAD_URL}, then re-run.")
    })
}

fn find_app(os: Os, home: &Path) -> Option<PathBuf> {
    let candidates = app_candidates(os, home);
    let found = candidates
        .iter()
        .find(|candidate| candidate.exists())
        .cloned();
    if found.is_none() && os == Os::Windows {
        // A running install whose files moved is still usable: ask the process
        // where it lives rather than claiming the app is missing.
        return running_app_path();
    }
    found
}

fn app_candidates(os: Os, home: &Path) -> Vec<PathBuf> {
    match os {
        Os::Mac => vec![
            PathBuf::from("/Applications/Claude.app"),
            home.join("Applications").join("Claude.app"),
        ],
        Os::Windows => windows_app_candidates(home),
        Os::Linux => Vec::new(),
    }
}

fn windows_app_candidates(home: &Path) -> Vec<PathBuf> {
    windows_app_candidates_at(&local_app_data(home))
}

fn windows_app_candidates_at(local: &Path) -> Vec<PathBuf> {
    let mut candidates: Vec<PathBuf> = [
        local.join("Programs").join("Claude"),
        local.join("Programs").join("Claude Desktop"),
        local.join("Claude"),
        local.join("Claude Nest"),
        local.join("Claude Desktop"),
        local.join("AnthropicClaude"),
    ]
    .into_iter()
    .map(|dir| dir.join("Claude.exe"))
    .collect();

    // Squirrel-style installs nest the executable under a versioned `app-*`
    // directory, so the fixed names above cannot cover them.
    for base in [
        local.join("AnthropicClaude"),
        local.join("Programs").join("Claude"),
        local.join("Programs").join("Claude Desktop"),
    ] {
        candidates.extend(versioned_app_dirs(&base));
    }
    dedupe_paths(candidates)
}

fn versioned_app_dirs(base: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(base) else {
        return Vec::new();
    };
    let mut dirs: Vec<PathBuf> = entries
        .flatten()
        .filter(|entry| entry.file_name().to_string_lossy().starts_with("app-"))
        .map(|entry| entry.path().join("Claude.exe"))
        .collect();
    dirs.sort();
    dirs
}

fn dedupe_paths(paths: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut seen = std::collections::HashSet::new();
    paths
        .into_iter()
        .filter(|path| seen.insert(path.to_string_lossy().to_lowercase()))
        .collect()
}

/// `%LOCALAPPDATA%`, falling back to `%USERPROFILE%\AppData\Local` and then the
/// home directory, matching where the app installs and stores profiles.
fn local_app_data(home: &Path) -> PathBuf {
    if let Some(value) = std::env::var_os("LOCALAPPDATA") {
        return PathBuf::from(value);
    }
    if let Some(value) = std::env::var_os("USERPROFILE") {
        return PathBuf::from(value).join("AppData").join("Local");
    }
    home.join("AppData").join("Local")
}

fn app_is_running() -> Result<bool> {
    match Os::current() {
        Os::Mac => {
            // Claude runs its binary out of the .app bundle. pgrep exits 1 when
            // nothing matches and any other failure is a real error, not "not
            // running".
            let status = std::process::Command::new("pgrep")
                .args(["-f", "Claude.app/Contents/MacOS/Claude"])
                .status()
                .context("run pgrep")?;
            match status.code() {
                Some(0) => Ok(true),
                Some(1) => Ok(false),
                _ => bail!("pgrep exited with {status}"),
            }
        }
        Os::Windows => {
            let script = "(Get-Process claude -ErrorAction SilentlyContinue | Where-Object { $_.MainWindowHandle -ne 0 } | Select-Object -First 1).Id";
            let output = powershell(script)
                .output()
                .context("query claude processes")?;
            Ok(!String::from_utf8_lossy(&output.stdout).trim().is_empty())
        }
        Os::Linux => Ok(false),
    }
}

fn running_app_path() -> Option<PathBuf> {
    if Os::current() != Os::Windows {
        return None;
    }
    let script = "(Get-Process claude -ErrorAction SilentlyContinue | Where-Object { $_.MainWindowHandle -ne 0 -and $_.Path } | Select-Object -First 1 -ExpandProperty Path)";
    let output = powershell(script).output().ok()?;
    let path = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (!path.is_empty()).then(|| PathBuf::from(path))
}

fn open_app_path(path: &Path) -> Result<()> {
    match Os::current() {
        Os::Mac => {
            let status = std::process::Command::new("/usr/bin/open")
                .arg(path)
                .status()
                .context("run /usr/bin/open")?;
            if status.success() {
                Ok(())
            } else {
                bail!("/usr/bin/open exited with {status}")
            }
        }
        Os::Windows => {
            let script = format!("Start-Process -FilePath {}", quote_powershell(path));
            let status = powershell(&script).status().context("start Claude.exe")?;
            if status.success() {
                Ok(())
            } else {
                bail!("Start-Process exited with {status}")
            }
        }
        Os::Linux => bail!("Claude Desktop is only available on macOS and Windows"),
    }
}

fn quit_app() -> Result<()> {
    match Os::current() {
        Os::Mac => {
            let status = std::process::Command::new("osascript")
                .args(["-e", r#"tell application "Claude" to quit"#])
                .status()
                .context("run osascript")?;
            if status.success() {
                Ok(())
            } else {
                bail!("osascript exited with {status}")
            }
        }
        Os::Windows => {
            let script = "Get-Process claude -ErrorAction SilentlyContinue | Where-Object { $_.MainWindowHandle -ne 0 } | ForEach-Object { [void]$_.CloseMainWindow() }";
            let status = powershell(script)
                .status()
                .context("close Claude windows")?;
            if status.success() {
                Ok(())
            } else {
                bail!("CloseMainWindow exited with {status}")
            }
        }
        Os::Linux => Ok(()),
    }
}

fn powershell(script: &str) -> std::process::Command {
    let mut command = std::process::Command::new("powershell.exe");
    command.args(["-NoProfile", "-Command", script]);
    command
}

/// PowerShell single-quoted strings are literal except for `'`, which doubles.
fn quote_powershell(path: &Path) -> String {
    format!("'{}'", path.to_string_lossy().replace('\'', "''"))
}

// ---------------------------------------------------------------------------
// Desktop model catalog
// ---------------------------------------------------------------------------

#[derive(serde::Deserialize)]
struct CatalogResponse {
    #[serde(default)]
    data: Vec<CatalogEntry>,
}

#[derive(serde::Deserialize)]
struct CatalogEntry {
    id: String,
    #[serde(default)]
    display_name: Option<String>,
    #[serde(default)]
    anthropic_family_tier: Option<String>,
    #[serde(default)]
    is_family_default: bool,
    /// Rayu model behind a fixed route slot (bridges from v3.0.73 on).
    #[serde(default)]
    rayu_model: Option<String>,
}

/// The Claude model whose limits and effort levels Claude Desktop applies to a
/// Rayu id it cannot identify. Without `behavesAs` the picker drops such ids;
/// for an id that already names a versioned Claude model, Claude ignores it.
const BEHAVES_AS: &str = "claude-sonnet-5";

/// Tier slots whose Rayu target, when listed under its own id, takes that tier
/// so a tier alias such as `opus` resolves to it.
const TIER_SLOTS: [(&str, &str); 2] = [
    ("opus", "claude-opus-5"),
    ("haiku", "claude-haiku-4-5-20251001"),
];

/// Read the route rows the Desktop listener advertises.
///
/// A failed read is not fatal: Claude Desktop then discovers models from the
/// gateway itself and the picker names them from the route ids. That is worse
/// than pinning Rayu labels, but far better than refusing to launch.
async fn fetch_desktop_catalog(base_url: &str, token: &str) -> Vec<CatalogRow> {
    match request_desktop_catalog(base_url, token).await {
        Ok(rows) => rows,
        Err(error) => {
            eprintln!(
                "rayu: could not read the Claude Desktop route catalog ({error:#}); \
                 Claude Desktop will discover models from the bridge instead."
            );
            Vec::new()
        }
    }
}

async fn request_desktop_catalog(base_url: &str, token: &str) -> Result<Vec<CatalogRow>> {
    let url = format!("{}/v1/models", base_url.trim_end_matches('/'));
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(CATALOG_TIMEOUT)
        .build()
        .context("build the Desktop catalog client")?;
    let response = client
        .get(&url)
        .header(reqwest::header::AUTHORIZATION, format!("Bearer {token}"))
        .send()
        .await
        .with_context(|| format!("query the Rayu Desktop bridge at {url}"))?;

    let status = response.status();
    let body = response.text().await.context("read the Desktop catalog")?;
    if !status.is_success() {
        bail!(
            "the Rayu Desktop bridge at {url} returned HTTP {status}: {}",
            body.chars().take(300).collect::<String>()
        );
    }
    parse_desktop_catalog(&body)
}

/// Map the Desktop listener's `/v1/models` rows onto profile entries.
///
/// Every usable Rayu model is listed once. The account default comes first as
/// the `claude-sonnet-5` slot labelled with the Rayu name; every other model
/// uses its real Rayu id with `behavesAs`, and the targets of the Opus and
/// Haiku slots carry that tier. A bridge that only advertises route slots
/// (older daemons) keeps the slot list, labelled from the route table.
fn parse_desktop_catalog(body: &str) -> Result<Vec<CatalogRow>> {
    let parsed: CatalogResponse =
        serde_json::from_str(body).context("decode the Desktop route catalog")?;

    let mut slot_targets = std::collections::BTreeMap::new();
    let mut slots = Vec::new();
    let mut models: Vec<CatalogRow> = Vec::new();
    for entry in parsed.data {
        let id = entry.id.trim().to_string();
        if id.is_empty() {
            continue;
        }
        let label = entry
            .display_name
            .map(|name| name.trim().to_string())
            .filter(|name| !name.is_empty());
        let route = crate::claude_bridge::DESKTOP_ROUTES
            .iter()
            .find(|route| route.id == id);
        let Some(route) = route else {
            if models.iter().all(|row| row.id != id) {
                models.push(CatalogRow {
                    label: label.unwrap_or_else(|| id.clone()),
                    family_tier: String::new(),
                    is_family_default: false,
                    behaves_as: Some(BEHAVES_AS.to_string()),
                    id,
                });
            }
            continue;
        };
        if let Some(target) = entry
            .rayu_model
            .map(|target| target.trim().to_string())
            .filter(|target| !target.is_empty())
        {
            slot_targets.insert(route.id, target);
        }
        slots.push(CatalogRow {
            label: label.unwrap_or_else(|| route.display_name.to_string()),
            family_tier: entry
                .anthropic_family_tier
                .map(|tier| tier.trim().to_string())
                .filter(|tier| !tier.is_empty())
                .unwrap_or_else(|| route.family.to_string()),
            is_family_default: entry.is_family_default || route.family_default,
            behaves_as: None,
            id,
        });
    }

    if models.is_empty() {
        return Ok(slots);
    }

    // The account default stays behind the `claude-sonnet-5` slot: Claude
    // Desktop recognizes that id, starts on the first entry, and Auto mode's
    // built-in check calls it. The real id it maps to is not listed twice.
    let mut rows = Vec::with_capacity(models.len() + 1);
    if let Some(default) = slot_targets.get("claude-sonnet-5")
        && let Some(slot) = slots.iter().find(|row| row.id == "claude-sonnet-5")
    {
        models.retain(|row| &row.id != default);
        rows.push(CatalogRow {
            family_tier: "sonnet".to_string(),
            is_family_default: true,
            ..slot.clone()
        });
    }
    for (tier, slot) in TIER_SLOTS {
        let Some(target) = slot_targets.get(slot) else {
            continue;
        };
        if let Some(row) = models
            .iter_mut()
            .find(|row| &row.id == target && row.family_tier.is_empty())
        {
            row.family_tier = tier.to_string();
            row.is_family_default = true;
        }
    }
    if rows.is_empty()
        && models.iter().all(|row| row.family_tier != "sonnet")
        && let Some(first) = models.first_mut()
        && first.family_tier.is_empty()
    {
        first.family_tier = "sonnet".to_string();
        first.is_family_default = true;
    }
    rows.extend(models);
    Ok(rows)
}

#[cfg(test)]
#[path = "desktop_tests.rs"]
mod tests;
