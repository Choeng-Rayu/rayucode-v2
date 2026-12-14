//! `rayu --claude-app`: point Claude Desktop at this machine's Rayu bridge.
//!
//! Claude Desktop only learns its inference endpoint from its own settings, so
//! this flow writes the managed profile (see [`desktop_profile`]) and then makes
//! the change visible by opening the app or restarting it after a confirmed
//! quit. Everything that touches the OS goes through [`Host`] so the sequencing
//! is testable on any platform.

use anyhow::{Context, Result, anyhow, bail};
use std::path::Path;
use std::time::{Duration, Instant};

use super::{LaunchOptions, common};

// Declared here rather than from `claude_launch/mod.rs` so this file owns its own
// profile and OS-detection layers.
#[path = "desktop_detect.rs"]
mod desktop_detect;
#[path = "desktop_profile.rs"]
mod desktop_profile;

use desktop_detect::{
    DOWNLOAD_URL, DetectedApp, app_is_running, detect_app, find_app, open_app, quit_app,
};
use desktop_profile::{CatalogRow, Os, Targets};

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
type OpenApp = Box<dyn Fn(&DetectedApp) -> Result<()>>;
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
            open: Box::new(open_app),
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

    // Order matters for the messages a user sees: a signed-out user should be
    // told to log in, not that their daemon is down (matches `code.rs`).
    common::require_rayu_credentials()?;
    common::ensure_daemon_and_bridge(&base_url).await?;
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
    if crate::product::Product::current() != crate::product::Product::Cli {
        return;
    }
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
    let local = crate::claude_bridge::local_app_data(home);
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
    app: Option<&DetectedApp>,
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
    app: Option<&DetectedApp>,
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

fn open_desktop(host: &Host, app: Option<&DetectedApp>) -> Result<()> {
    let app = app.ok_or_else(|| {
        anyhow!("Claude Desktop was not found. Install it from {DOWNLOAD_URL}, then re-run.")
    })?;
    (host.open)(app).with_context(|| format!("open {}", app.display_target()))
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
    is_family_default: Option<bool>,
    /// Rayu model behind a fixed route slot (bridges from v3.0.73 on).
    #[serde(default)]
    rayu_model: Option<String>,
}

/// Slot that Desktop starts on and Auto mode probes first.
const DEFAULT_SLOT_ID: &str = "claude-sonnet-5";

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
/// Fixed route slots keep their slot id as `name`, carry the Rayu display name
/// as `labelOverride`, and keep their tier metadata (falling back to the route
/// table when an older bridge omits it), with `claude-sonnet-5` placed first.
/// Non-slot rows are included only when Claude Desktop accepts their model id
/// (filtering out non-Claude raw ids from v3.0.73/v3.0.74 bridges), with no
/// tier and no `behavesAs`.
fn parse_desktop_catalog(body: &str) -> Result<Vec<CatalogRow>> {
    let parsed: CatalogResponse =
        serde_json::from_str(body).context("decode the Desktop route catalog")?;

    let mut slot_targets = std::collections::HashSet::new();
    let mut slots: Vec<CatalogRow> = Vec::new();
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
            if crate::claude_bridge::desktop_accepts_model_id(&id)
                && models.iter().all(|row| row.id != id)
            {
                models.push(CatalogRow {
                    label: label.unwrap_or_else(|| id.clone()),
                    family_tier: String::new(),
                    is_family_default: false,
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
            slot_targets.insert(target);
        }
        if slots.iter().all(|row| row.id != id) {
            slots.push(CatalogRow {
                label: label.unwrap_or_else(|| route.display_name.to_string()),
                family_tier: entry
                    .anthropic_family_tier
                    .map(|tier| tier.trim().to_string())
                    .filter(|tier| !tier.is_empty())
                    .unwrap_or_else(|| route.family.to_string()),
                is_family_default: entry.is_family_default.unwrap_or(route.family_default),
                id,
            });
        }
    }

    if let Some(position) = slots.iter().position(|row| row.id == DEFAULT_SLOT_ID) {
        let default_slot = slots.remove(position);
        slots.insert(0, default_slot);
    }
    models.retain(|row| !slot_targets.contains(&row.id));

    let mut rows = Vec::with_capacity(slots.len() + models.len());
    rows.extend(slots);
    rows.extend(models);
    Ok(rows)
}

#[cfg(test)]
#[path = "desktop_tests.rs"]
mod tests;
