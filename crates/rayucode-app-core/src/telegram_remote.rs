//! Profile-local settings for the daemon's interactive Telegram transport.

mod approvals;
pub(crate) mod media;
mod reconcile;
pub mod uninstall;

use std::fs::{File, OpenOptions};
use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use rayucode_base::telegram::remote::{Mode, Transport};
use serde::{Deserialize, Serialize};

pub(crate) use approvals::{
    authorize_tool, interact, interaction_definitions, is_remote, is_ticket, remote_tool_allowed,
    scope, take_ticket, ticket,
};
pub use reconcile::{
    DEFAULT_HOSTED_BOT_USERNAME, HostedPairingOutcome, ReconcileOutcome,
    hosted_pairing_outcome_for, reconcile_hosted_link,
};

pub(crate) const DAEMON_CAPABILITY: &str = "telegram_remote";

pub async fn require_daemon() -> Result<()> {
    anyhow::ensure!(
        !crate::server::socket_path_is_custom(),
        "Telegram remote runs on the profile's shared daemon socket."
    );
    let capabilities = tokio::time::timeout(std::time::Duration::from_secs(3), async {
        let mut client = crate::server::Client::connect().await?;
        client.capabilities().await
    })
    .await
    .context("Timed out checking the Rayu daemon")?
    .context("Start the profile's shared daemon before pairing Telegram")?;
    anyhow::ensure!(
        capabilities
            .is_some_and(|capabilities| capabilities.iter().any(|cap| cap == DAEMON_CAPABILITY)),
        "The shared daemon does not have an active Telegram polling bridge. Restart the shared daemon and retry pairing."
    );
    Ok(())
}

/// Ensure the profile's shared daemon with an active Telegram bridge is running,
/// auto-starting it in the background if offline (e.g. from TUI `--local` mode).
pub async fn ensure_daemon() -> Result<()> {
    anyhow::ensure!(
        !crate::server::socket_path_is_custom(),
        "Telegram remote runs on the profile's shared daemon socket."
    );
    if require_daemon().await.is_ok() {
        return Ok(());
    }
    // Only auto-spawn if the socket is unreachable (not if a daemon IS running
    // without Telegram support).
    let reachable = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        crate::server::Client::connect(),
    )
    .await
    .is_ok_and(|res| res.is_ok());
    if !reachable {
        if crate::server_spawn::default_server_spawner_registered() {
            crate::server_spawn::spawn_default_server().await?;
        } else {
            let exe =
                std::env::current_exe().context("Could not determine Rayu executable path")?;
            let mut cmd = std::process::Command::new(&exe);
            cmd.arg("--no-update").arg("serve");
            cmd.env("RAYU_DEFERRED_AUTH_BOOTSTRAP", "1");
            cmd.env_remove(rayucode_core::product::RAYU_PRODUCT_ENV);
            cmd.env_remove("RAYU_CLIENT_SELFDEV");
            cmd.stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null());
            #[cfg(unix)]
            {
                let mut child = crate::server::spawn_server_notify(&mut cmd).await?;
                std::thread::spawn(move || {
                    if let Err(err) = child.wait() {
                        crate::logging::debug(&format!(
                            "Background Rayu daemon wait failed: {err}"
                        ));
                    }
                });
            }
            #[cfg(not(unix))]
            {
                let _child = crate::platform::spawn_detached_without_console_window(&mut cmd)?;
                let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(15);
                while tokio::time::Instant::now() < deadline {
                    if crate::server::Client::connect().await.is_ok() {
                        break;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                }
            }
        }
    }
    require_daemon().await
}

pub struct DaemonPairingResult {
    pub generation: uuid::Uuid,
    pub username: String,
    pub linked: bool,
    pub owner_chat_id: Option<i64>,
    pub url: Option<String>,
}

/// Run a `telegram <subcommand>` GlobalRuntimeCommand against the shared daemon
/// so CLI and TUI share the exact same pairing/status/disconnect codepath and
/// environment as Desktop and VS Code.
pub async fn daemon_command(args: Vec<String>) -> Result<(serde_json::Value, String)> {
    tokio::time::timeout(std::time::Duration::from_secs(35), async {
        let mut client = crate::server::Client::connect().await?;
        client.global_runtime_command("telegram", args).await
    })
    .await
    .context("Timed out waiting for the Rayu daemon")?
}

pub async fn daemon_status() -> Result<serde_json::Value> {
    let (data, _) = daemon_command(vec!["status".into()]).await?;
    Ok(data)
}

pub async fn daemon_sync() -> Result<serde_json::Value> {
    let (data, _) = daemon_command(vec!["sync".into()]).await?;
    Ok(data)
}

pub async fn daemon_select_session(session_id: &str) -> Result<serde_json::Value> {
    let (data, _) =
        daemon_command(vec!["select_session".into(), session_id.trim().to_owned()]).await?;
    Ok(data)
}

pub async fn daemon_link_hosted(replace_existing: bool) -> Result<DaemonPairingResult> {
    let mut args = vec!["link_hosted".into()];
    if replace_existing {
        args.push("replace".into());
    }
    let (data, _) = daemon_command(args).await?;
    parse_daemon_pairing_result(&data)
}

pub async fn daemon_link_botfather(
    token: &str,
    replace_existing: bool,
) -> Result<DaemonPairingResult> {
    let mut args = vec!["link_botfather".into(), token.trim().to_owned()];
    if replace_existing {
        args.push("replace".into());
    }
    let (data, _) = daemon_command(args).await?;
    parse_daemon_pairing_result(&data)
}

pub async fn daemon_disconnect(local_only: bool) -> Result<()> {
    let mut args = vec!["disconnect".into()];
    if local_only {
        args.push("local_only".into());
    }
    let _ = daemon_command(args).await?;
    Ok(())
}

pub async fn daemon_ping() -> Result<(String, i64, i64)> {
    let (data, _) = daemon_command(vec!["ping".into()]).await?;
    let username = data["username"]
        .as_str()
        .context("Missing username in Telegram ping response")?
        .to_owned();
    let chat_id = data["chat_id"]
        .as_i64()
        .context("Missing chat_id in Telegram ping response")?;
    let message_id = data["message_id"].as_i64().unwrap_or_default();
    Ok((username, chat_id, message_id))
}

fn parse_daemon_pairing_result(data: &serde_json::Value) -> Result<DaemonPairingResult> {
    let generation_raw = data["generation"]
        .as_str()
        .context("Missing generation in Telegram pairing response")?;
    let generation = uuid::Uuid::parse_str(generation_raw)
        .context("Invalid generation UUID in Telegram pairing response")?;
    let username = data["username"]
        .as_str()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or(DEFAULT_HOSTED_BOT_USERNAME)
        .to_owned();
    let linked = data["linked"].as_bool().unwrap_or(false);
    let owner_chat_id = data["owner_chat_id"].as_i64();
    let url = data["pairing_url"]
        .as_str()
        .filter(|u| !u.is_empty())
        .map(ToOwned::to_owned);
    if !linked && url.is_none() {
        bail!("Missing pairing URL in Telegram pairing response");
    }
    Ok(DaemonPairingResult {
        generation,
        username,
        linked,
        owner_chat_id,
        url,
    })
}

#[derive(Clone, Deserialize, Serialize)]
pub struct Link {
    pub generation: uuid::Uuid,
    pub username: String,
    pub mode: Mode,
    pub owner: Option<i64>,
    pub pending: Option<Pending>,
    #[serde(default)]
    pub selected: Option<String>,
    #[serde(default)]
    pub pending_until: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pairing_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pairing_code: Option<String>,
}

pub const MAX_PAIRING_ATTEMPTS: u8 = 5;

#[derive(Clone, Deserialize, Serialize)]
pub struct Pending {
    code: String,
    expires: i64,
    #[serde(default)]
    attempts: u8,
}

impl Link {
    pub fn new(username: String, mode: Mode) -> Self {
        Self {
            generation: uuid::Uuid::new_v4(),
            username,
            mode,
            owner: None,
            pending: None,
            selected: None,
            pending_until: Some(chrono::Utc::now().timestamp() + 600),
            pairing_url: None,
            pairing_code: None,
        }
    }

    pub fn pending_bot(mut self) -> (Self, String) {
        use base64::Engine;
        let code =
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(rand::random::<[u8; 16]>());
        self.pending = Some(Pending {
            code: code.clone(),
            expires: chrono::Utc::now().timestamp() + 600,
            attempts: 0,
        });
        (self, code)
    }

    pub fn accepts_code(&self, code: &str) -> bool {
        self.pending.as_ref().is_some_and(|pending| {
            pending.expires >= chrono::Utc::now().timestamp()
                && pending.attempts < MAX_PAIRING_ATTEMPTS
                && pending.code.len() == code.len()
                && pending
                    .code
                    .bytes()
                    .zip(code.bytes())
                    .fold(0, |diff, (a, b)| diff | (a ^ b))
                    == 0
        })
    }

    /// Record an invalid pairing code attempt in BotFather mode. Returns `true`
    /// when the attempt limit was reached and the pending code was invalidated.
    pub fn record_failed_code_attempt(&mut self) -> bool {
        let Some(pending) = self.pending.as_mut() else {
            return false;
        };
        pending.attempts = pending.attempts.saturating_add(1);
        if pending.attempts >= MAX_PAIRING_ATTEMPTS {
            self.pending = None;
            self.pairing_url = None;
            self.pairing_code = None;
            self.pending_until = Some(chrono::Utc::now().timestamp() - 1);
            return true;
        }
        false
    }

    pub fn clear_pending_pairing(&mut self) {
        self.pending = None;
        self.pending_until = None;
        self.pairing_url = None;
        self.pairing_code = None;
    }

    pub fn expired(&self) -> bool {
        self.owner.is_none()
            && self
                .pending_until
                .is_some_and(|until| until < chrono::Utc::now().timestamp())
    }

    pub fn active_account(&self) -> bool {
        match &self.mode {
            Mode::Hosted {
                account,
                auth_product,
            } => {
                let preferred = auth_product
                    .as_deref()
                    .and_then(rayucode_core::product::Product::parse);
                crate::rayu::find_session_for_account(*account, preferred).is_some()
            }
            Mode::BotFather { .. } => true,
        }
    }

    pub fn status(&self) -> &'static str {
        if !self.active_account() {
            "Rayu account signed out"
        } else if self.owner.is_some() {
            "Linked"
        } else if self.expired() {
            "Pairing expired"
        } else {
            "Waiting for pairing"
        }
    }
}

fn path() -> Result<PathBuf> {
    Ok(crate::storage::rayu_dir()?.join("telegram-remote.json"))
}

/// Marker written by `telegram disconnect local_only`: the user chose to stop
/// Telegram control of *this* host while the account stays linked elsewhere.
fn local_opt_out_path() -> Result<PathBuf> {
    Ok(crate::storage::rayu_dir()?.join("telegram-remote.local-off"))
}

/// True after `disconnect local_only` on this host, until the user links or
/// syncs again here. Automatic paths (the background bridge loop and
/// `telegram status`) must not re-adopt the account's hosted link while this
/// is set: without it the host reconnected itself within ~60 s of a local
/// disconnect and accepted Telegram commands again.
pub fn local_auto_link_disabled() -> bool {
    local_opt_out_path().is_ok_and(|path| path.exists())
}

/// An explicit `telegram sync` / `link_*` on this host ends the local opt-out.
pub fn clear_local_auto_link_opt_out() {
    if let Ok(path) = local_opt_out_path() {
        let _ = std::fs::remove_file(path);
    }
}

pub fn settings_path() -> Result<PathBuf> {
    path()
}

/// Resolve the Rayu product whose sign-in should authenticate a Telegram Remote
/// turn on a shared multi-product daemon. Prefers the product that paired
/// Telegram (or another product signed into that same linked account).
pub(crate) fn linked_turn_product() -> Option<rayucode_core::product::Product> {
    let Ok(Some(settings)) = load() else {
        return None;
    };
    match settings.mode {
        Mode::Hosted {
            account,
            auth_product,
        } => {
            let preferred = auth_product
                .as_deref()
                .and_then(rayucode_core::product::Product::parse);
            crate::rayu::find_session_for_account(account, preferred)
                .map(|(product, _)| product)
                .or(preferred)
        }
        Mode::BotFather { .. } => None,
    }
}

/// Encode `data` into a scannable ISO QR code SVG path (`M x y h w v 1 h -w z`)
/// with a 2-module quiet zone around the matrix.
pub fn qr_svg_path(data: &str) -> Option<(usize, String)> {
    use qrcode::{Color, QrCode};
    let Ok(code) = QrCode::new(data.as_bytes()) else {
        return None;
    };
    let width = code.width();
    const QUIET: usize = 2;
    let total = width + QUIET * 2;
    let mut d = String::with_capacity(width * width * 3);
    for y in 0..width {
        let mut x = 0;
        while x < width {
            if code[(x, y)] == Color::Dark {
                let start = x;
                while x < width && code[(x, y)] == Color::Dark {
                    x += 1;
                }
                let run = x - start;
                use std::fmt::Write;
                let _ = write!(d, "M{} {}h{}v1h-{}z", start + QUIET, y + QUIET, run, run);
            } else {
                x += 1;
            }
        }
    }
    Some((total, d))
}

pub fn load() -> Result<Option<Link>> {
    let path = path()?;
    match std::fs::read(&path) {
        Ok(bytes) => Ok(Some(
            serde_json::from_slice(&bytes).context("Invalid Telegram remote settings")?,
        )),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

pub fn replace(expected: Option<uuid::Uuid>, link: Option<&Link>) -> Result<bool> {
    let path = path()?;
    let parent = path
        .parent()
        .context("Missing Telegram settings directory")?;
    crate::storage::ensure_dir(parent)?;
    let lock = file_lock("telegram-remote.settings.lock")?;
    lock.lock()?;
    if load()?.map(|current| current.generation) != expected {
        return Ok(false);
    }
    if let Some(link) = link {
        crate::storage::write_json_secret(&path, link)?;
    } else if expected.is_some() {
        std::fs::remove_file(&path)?;
    }
    Ok(true)
}

/// Atomically transition a pending link (`owner == None`) of `generation` to
/// `owner = Some(owner)` under the settings lock. Returns `Ok(Some(updated))`
/// only to the single caller that performed the `None -> Some(owner)`
/// transition, preventing duplicate welcome messages or concurrent overwrite races.
pub(crate) fn complete_pending_owner(
    generation: uuid::Uuid,
    owner: i64,
    bot_username: Option<&str>,
) -> Result<Option<Link>> {
    let path = path()?;
    let parent = path
        .parent()
        .context("Missing Telegram settings directory")?;
    crate::storage::ensure_dir(parent)?;
    let lock = file_lock("telegram-remote.settings.lock")?;
    lock.lock()?;
    let Some(mut current) = load()? else {
        return Ok(None);
    };
    if current.generation != generation || current.owner.is_some() {
        return Ok(None);
    }
    current.owner = Some(owner);
    if let Some(name) = bot_username
        .map(|s| s.trim().trim_start_matches('@'))
        .filter(|s| !s.is_empty())
    {
        current.username = name.to_owned();
    }
    current.clear_pending_pairing();
    crate::storage::write_json_secret(&path, &current)?;
    Ok(Some(current))
}

pub(crate) fn file_lock(name: &str) -> Result<File> {
    let path = crate::storage::rayu_dir()?.join(name);
    let mut options = OpenOptions::new();
    options.create(true).truncate(false).read(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    Ok(options.open(path)?)
}

pub(crate) fn claim_polling() -> Result<Option<File>> {
    let lock = file_lock("telegram-remote.poll.lock")?;
    match lock.try_lock() {
        Ok(()) => Ok(Some(lock)),
        Err(std::fs::TryLockError::WouldBlock) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

#[derive(Clone, Default, Deserialize, Serialize)]
pub(crate) struct Cursor {
    generation: uuid::Uuid,
    pub after: i64,
    #[serde(default)]
    last_update_at: Option<i64>,
}

impl Cursor {
    fn path() -> Result<PathBuf> {
        Ok(crate::storage::rayu_dir()?.join("telegram-remote.cursor.json"))
    }

    pub(crate) fn load(link: &Link) -> Result<Self> {
        let path = Self::path()?;
        if path.try_exists()? {
            let mut cursor: Self = crate::storage::read_json(&path)?;
            if cursor.generation == link.generation {
                // Older cursors recorded only the offset. Use the file timestamp
                // until a newly received update writes a timestamp explicitly.
                if cursor.last_update_at.is_none() && cursor.after != 0 {
                    cursor.last_update_at = match path.metadata().and_then(|m| m.modified()) {
                        Ok(modified) => {
                            Some(chrono::DateTime::<chrono::Utc>::from(modified).timestamp())
                        }
                        Err(err) => {
                            crate::logging::debug(&format!(
                                "telegram cursor mtime fallback failed for {}: {err}",
                                path.display()
                            ));
                            None
                        }
                    };
                }
                return Ok(cursor);
            }
        }
        Ok(Self {
            generation: link.generation,
            ..Self::default()
        })
    }

    pub(crate) fn for_poll(mut self, mode: &Mode, now: i64) -> Self {
        // Telegram retains updates for at most a day and can choose a new
        // random ID after a week. Clear the old offset between those limits.
        const BOT_CURSOR_IDLE_SECS: i64 = 5 * 24 * 60 * 60;
        if matches!(mode, Mode::BotFather { .. })
            && self
                .last_update_at
                .is_none_or(|last| now.saturating_sub(last) >= BOT_CURSOR_IDLE_SECS)
        {
            self.after = 0;
            self.last_update_at = None;
        }
        self
    }

    pub(crate) fn advance(&mut self, id: i64) -> Result<()> {
        let next = Self {
            generation: self.generation,
            after: id,
            last_update_at: Some(chrono::Utc::now().timestamp()),
        };
        crate::storage::write_json_secret(&Self::path()?, &next)?;
        *self = next;
        Ok(())
    }
}

pub fn claim_setup() -> Result<File> {
    let lock = file_lock("telegram-remote.setup.lock")?;
    lock.try_lock()
        .context("Another Telegram setup or disconnect is active")?;
    Ok(lock)
}

/// True while another setup, replacement, or disconnect holds
/// `telegram-remote.setup.lock` (in this process or another Rayu process).
pub(crate) fn is_setup_active() -> bool {
    match file_lock("telegram-remote.setup.lock") {
        Ok(lock) => matches!(lock.try_lock(), Err(std::fs::TryLockError::WouldBlock)),
        Err(error) => {
            crate::logging::debug(&format!(
                "Could not probe Telegram setup lock state: {error}"
            ));
            false
        }
    }
}

/// Pick a usable Rayu session for Hosted Telegram pairing, prioritizing the
/// requesting product (e.g. Desktop or VS Code over the shared daemon's default
/// CLI product) and skipping expired token-less sessions.
pub(crate) fn select_hosted_session_for(
    preferred_product: Option<rayucode_core::product::Product>,
) -> Option<(rayucode_core::product::Product, crate::rayu::RayuSession)> {
    crate::rayu::product_search_order(preferred_product)
        .into_iter()
        .find_map(|product| {
            crate::rayu::has_usable_session_for(product)
                .then(|| crate::rayu::read_session_for(product).map(|session| (product, session)))
                .flatten()
        })
}

pub async fn hosted_pairing(replace_existing: bool) -> Result<(Link, String)> {
    let (link, url, _code) = hosted_pairing_with_code(replace_existing).await?;
    Ok((link, url))
}

pub async fn hosted_pairing_with_code(replace_existing: bool) -> Result<(Link, String, String)> {
    hosted_pairing_with_code_for(
        Some(rayucode_core::product::Product::current()),
        replace_existing,
    )
    .await
}

pub async fn hosted_pairing_with_code_for(
    preferred_product: Option<rayucode_core::product::Product>,
    replace_existing: bool,
) -> Result<(Link, String, String)> {
    match hosted_pairing_outcome_for(preferred_product, replace_existing).await? {
        HostedPairingOutcome::Pending { link, url, code } => Ok((link, url, code)),
        HostedPairingOutcome::AlreadyLinked(link) => Ok((link, String::new(), String::new())),
    }
}

/// Validate a BotFather token against Telegram's `getMe` and `getWebhookInfo`,
/// register slash commands, and persist either a direct link (when `allowed_chat_id`
/// is supplied) or a 10-minute `/start <code>` pairing session.
pub async fn botfather_pairing(
    token: &str,
    allowed_chat_id: Option<i64>,
    replace_existing: bool,
) -> Result<(Link, Option<(String, String)>)> {
    let _setup = claim_setup()?;
    let existing_local = load()?;
    if existing_local.as_ref().is_some_and(|link| !link.expired()) && !replace_existing {
        bail!(
            "A Telegram bot is already configured on this host. Disconnect it first or replace the existing link."
        );
    }
    let trimmed = token.trim();
    let bot_id =
        rayucode_base::telegram::remote::bot_id(trimmed).context("Invalid BotFather token")?;
    validate_bot(bot_id)?;
    if let Some(chat_id) = allowed_chat_id
        && chat_id <= 0
    {
        bail!("Allowed Telegram chat ID must be a positive private chat ID.");
    }
    let transport = Transport::new(Mode::BotFather {
        token: trimmed.to_owned(),
        bot_id,
    })?;
    let bot = transport.get_bot().await?;
    anyhow::ensure!(bot.id == bot_id, "BotFather returned a different bot ID");
    transport.check_polling().await?;
    if let Err(error) = transport.register_commands().await {
        crate::logging::warn(&format!("Telegram command menu: {error}"));
    }
    if let Some(existing) = &existing_local
        && matches!(existing.mode, Mode::Hosted { .. })
        && let Ok(hosted) = Transport::new(existing.mode.clone())
    {
        let _ = hosted.unlink().await;
    }
    let expected = existing_local.map(|current| current.generation);
    if let Some(chat_id) = allowed_chat_id {
        let mut link = Link::new(bot.username, transport.mode.clone());
        link.owner = Some(chat_id);
        link.pending = None;
        link.pending_until = None;
        if !replace(expected, Some(&link))? {
            bail!("Another Telegram setup is active");
        }
        if let Err(error) = transport
            .send(
                chat_id,
                "Rayu is linked. Use /sessions to choose a session.",
                None,
            )
            .await
        {
            crate::logging::warn(&format!(
                "Telegram initial welcome message skipped (open the bot in Telegram and tap Start if needed): {error}"
            ));
        }
        Ok((link, None))
    } else {
        let (mut link, code) = Link::new(bot.username, transport.mode).pending_bot();
        let url = rayucode_base::telegram::remote::pairing_url(&link.username, &code)?;
        link.pairing_url = Some(url.clone());
        link.pairing_code = Some(code.clone());
        if !replace(expected, Some(&link))? {
            bail!("Another Telegram setup is active");
        }
        Ok((link, Some((url, code))))
    }
}

pub fn disconnect_local(link: &Link) -> Result<()> {
    let _setup = claim_setup()?;
    if !replace(Some(link.generation), None)? {
        bail!("Telegram settings changed. Check rayu telegram status.");
    }
    // Remember the choice so automatic reconciliation does not undo it.
    std::fs::write(local_opt_out_path()?, b"disconnected locally\n")?;
    Ok(())
}

pub fn select_session(session_id: &str) -> Result<Link> {
    let trimmed = session_id.trim();
    anyhow::ensure!(
        rayucode_base::telegram::remote::is_valid_session_id(trimmed),
        "Invalid session ID `{trimmed}`"
    );
    anyhow::ensure!(
        !crate::storage::session_is_internal(trimmed),
        "Internal sessions cannot be driven from Telegram"
    );
    let _setup = claim_setup()?;
    let mut link = load()?.context("Telegram is not currently configured on this host.")?;
    let expected = link.generation;
    link.selected = Some(trimmed.to_owned());
    if !replace(Some(expected), Some(&link))? {
        bail!("Telegram settings changed. Retry selecting the session.");
    }
    Ok(link)
}

pub async fn send_ping() -> Result<(String, i64, i64)> {
    let link = load()?.context("Telegram is not currently linked on this host.")?;
    anyhow::ensure!(
        link.active_account(),
        "Sign in with the linked Rayu account before sending a Telegram ping."
    );
    let chat_id = link
        .owner
        .context("Telegram pairing is still pending. Complete pairing in Telegram first.")?;
    let transport = Transport::new(link.mode.clone())?;
    let session_note = link
        .selected
        .as_deref()
        .map(|id| format!("\nDriving session: {id}"))
        .unwrap_or_default();
    let text = format!("RayuCode host ping OK · @{}{session_note}", link.username);
    let message_id = transport.send(chat_id, &text, None).await?;
    Ok((link.username, chat_id, message_id))
}

pub fn validate_bot(bot_id: i64) -> Result<()> {
    let safety = &crate::config::config().safety;
    if safety.telegram_reply_enabled
        && safety.telegram_bot_token.as_deref().and_then(rayu_bot_id) == Some(bot_id)
    {
        bail!(
            "This bot is already used for ambient Telegram replies. Use a dedicated BotFather bot or disable ambient replies."
        );
    }
    Ok(())
}

fn rayu_bot_id(token: &str) -> Option<i64> {
    token.split_once(':')?.0.parse().ok()
}

pub async fn disconnect(link: &Link) -> Result<()> {
    let _setup = claim_setup()?;
    if !load()?.is_some_and(|current| current.generation == link.generation) {
        bail!("Telegram settings changed. Check rayu telegram status.");
    }
    if let Mode::Hosted { .. } = link.mode {
        Transport::new(link.mode.clone())?.unlink().await?;
    }
    if !replace(Some(link.generation), None)? {
        bail!("Telegram settings changed. Check rayu telegram status.");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idle_botfather_cursor_can_accept_a_new_sequence() {
        let direct = Mode::BotFather {
            token: String::new(),
            bot_id: 123,
        };
        let hosted = Mode::Hosted {
            account: 42,
            auth_product: None,
        };
        let cursor = Cursor {
            generation: uuid::Uuid::new_v4(),
            after: 800_000,
            last_update_at: Some(10),
        };
        let new_poll = 10 + 5 * 24 * 60 * 60;
        assert_eq!(
            cursor.clone().for_poll(&direct, new_poll - 1).after,
            800_000
        );
        let reset = cursor.clone().for_poll(&direct, new_poll);
        assert_eq!(reset.after, 0);
        assert_eq!(reset.generation, cursor.generation);
        assert_eq!(cursor.for_poll(&hosted, new_poll).after, 800_000);
    }

    /// `disconnect local_only` must stick: the host may not re-adopt the
    /// account's hosted link automatically until the user syncs or links
    /// again on this host.
    #[test]
    fn local_disconnect_blocks_automatic_relink_until_explicit_sync() {
        let _guard = crate::storage::lock_test_env();
        let temp = tempfile::tempdir().unwrap();
        crate::env::set_var("RAYU_HOME", temp.path());

        let mut link = Link::new(
            "test_bot".into(),
            Mode::BotFather {
                token: "123:abc".into(),
                bot_id: 123,
            },
        );
        link.owner = Some(999);
        assert!(replace(None, Some(&link)).unwrap());
        let stored = load().unwrap().expect("linked");
        assert!(!local_auto_link_disabled());

        disconnect_local(&stored).unwrap();
        assert!(load().unwrap().is_none());
        assert!(local_auto_link_disabled(), "the local opt-out is recorded");

        clear_local_auto_link_opt_out();
        assert!(!local_auto_link_disabled(), "an explicit sync/link ends it");
        crate::env::remove_var("RAYU_HOME");
    }

    #[test]
    fn file_backed_tickets_are_single_use_and_reject_traversal() {
        let _guard = crate::storage::lock_test_env();
        let temp = tempfile::tempdir().unwrap();
        crate::env::set_var("RAYU_HOME", temp.path());

        let mut link = Link::new(
            "test_bot".into(),
            Mode::BotFather {
                token: "123:abc".into(),
                bot_id: 123,
            },
        );
        link.owner = Some(999);
        assert!(replace(None, Some(&link)).unwrap());

        let long_session = format!("sess_{}", "a".repeat(80));
        assert!(rayucode_base::telegram::remote::is_valid_session_id(
            &long_session
        ));

        let issued = ticket(&long_session, link.generation);
        // Wrong session consumes/rejects.
        let mut wrong = Some(issued.clone());
        assert!(take_ticket(&mut wrong, "other_session").is_err());

        // Fresh ticket succeeds once, then replay fails.
        let issued2 = ticket(&long_session, link.generation);
        let mut reminder = Some(issued2.clone());
        assert_eq!(
            take_ticket(&mut reminder, &long_session).unwrap(),
            Some(link.generation)
        );
        assert!(reminder.is_none());

        let mut replay = Some(issued2);
        assert!(take_ticket(&mut replay, &long_session).is_err());

        // Path traversal in ticket string is rejected before hitting disk.
        let mut evil = Some(format!("{}../../etc/passwd", approvals::TICKET_PREFIX));
        assert!(take_ticket(&mut evil, &long_session).is_err());

        crate::env::remove_var("RAYU_HOME");
    }

    #[test]
    fn botfather_pairing_code_burns_after_max_failed_attempts() {
        let (mut link, code) = Link::new(
            "test_bot".into(),
            Mode::BotFather {
                token: "123:abc".into(),
                bot_id: 123,
            },
        )
        .pending_bot();
        assert!(link.accepts_code(&code));
        for _ in 0..(MAX_PAIRING_ATTEMPTS - 1) {
            assert!(!link.record_failed_code_attempt());
            assert!(link.accepts_code(&code));
        }
        assert!(link.record_failed_code_attempt());
        assert!(!link.accepts_code(&code));
        assert!(link.expired());
    }

    #[tokio::test]
    async fn read_only_tools_enforce_workspace_and_sensitive_file_boundaries() {
        let _guard = crate::storage::lock_test_env();
        let temp = tempfile::tempdir().unwrap();
        crate::env::set_var("RAYU_HOME", temp.path());

        let workspace = temp.path().join("workspace");
        let outside = temp.path().join("outside");
        std::fs::create_dir_all(workspace.join("src")).unwrap();
        std::fs::create_dir_all(workspace.join(".ssh")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(workspace.join("README.md"), "# demo").unwrap();
        std::fs::write(workspace.join("src/main.rs"), "fn main() {}").unwrap();
        std::fs::write(workspace.join(".env"), "SECRET=1").unwrap();
        std::fs::write(workspace.join(".env.example"), "SECRET=").unwrap();
        std::fs::write(workspace.join("server.pem"), "PRIVATE").unwrap();
        std::fs::write(workspace.join(".ssh/id_rsa"), "KEY").unwrap();
        std::fs::write(outside.join("secret.txt"), "OUTSIDE").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(outside.join("secret.txt"), workspace.join("escape.txt"))
            .unwrap();

        assert!(remote_tool_allowed("ask_user_question"));
        assert!(approvals::is_read_only_tool("read"));
        assert!(approvals::is_read_only_tool("glob"));
        assert!(approvals::is_read_only_tool("grep"));
        assert!(approvals::is_read_only_tool("agentgrep"));
        assert!(!approvals::is_read_only_tool("bash"));
        assert!(!approvals::is_read_only_tool("write"));
        assert!(!approvals::is_read_only_tool("edit"));
        assert!(!approvals::is_read_only_tool("send_media"));

        // Safe in-workspace source & template files auto-allow.
        assert!(approvals::can_auto_allow_read_only(
            "read",
            &serde_json::json!({"file_path": "README.md"}),
            Some(&workspace),
        ));
        assert!(approvals::can_auto_allow_read_only(
            "read",
            &serde_json::json!({"file_path": "src/main.rs"}),
            Some(&workspace),
        ));
        assert!(approvals::can_auto_allow_read_only(
            "read",
            &serde_json::json!({"file_path": ".env.example"}),
            Some(&workspace),
        ));
        assert!(approvals::can_auto_allow_read_only(
            "agentgrep",
            &serde_json::json!({"query": "main", "path": "src"}),
            Some(&workspace),
        ));
        assert!(approvals::can_auto_allow_read_only(
            "agentgrep",
            &serde_json::json!({"query": "main"}),
            Some(&workspace),
        ));

        // Out-of-workspace, traversal, tilde, missing working_dir, symlink escape, and
        // sensitive credential files MUST NOT auto-allow (must fall through to approval).
        assert!(!approvals::can_auto_allow_read_only(
            "read",
            &serde_json::json!({"file_path": "README.md"}),
            None,
        ));
        assert!(!approvals::can_auto_allow_read_only(
            "read",
            &serde_json::json!({"file_path": "../outside/secret.txt"}),
            Some(&workspace),
        ));
        assert!(!approvals::can_auto_allow_read_only(
            "read",
            &serde_json::json!({"file_path": outside.join("secret.txt")}),
            Some(&workspace),
        ));
        assert!(!approvals::can_auto_allow_read_only(
            "read",
            &serde_json::json!({"file_path": "~/.ssh/id_rsa"}),
            Some(&workspace),
        ));
        assert!(!approvals::can_auto_allow_read_only(
            "read",
            &serde_json::json!({"file_path": ".env"}),
            Some(&workspace),
        ));
        assert!(!approvals::can_auto_allow_read_only(
            "read",
            &serde_json::json!({"file_path": "server.pem"}),
            Some(&workspace),
        ));
        assert!(!approvals::can_auto_allow_read_only(
            "read",
            &serde_json::json!({"file_path": ".ssh/id_rsa"}),
            Some(&workspace),
        ));
        assert!(!approvals::can_auto_allow_read_only(
            "agentgrep",
            &serde_json::json!({"query": "KEY", "glob": "../outside/*"}),
            Some(&workspace),
        ));
        #[cfg(unix)]
        assert!(!approvals::can_auto_allow_read_only(
            "read",
            &serde_json::json!({"file_path": "escape.txt"}),
            Some(&workspace),
        ));

        let mut link = Link::new(
            "test_bot".into(),
            Mode::BotFather {
                token: "123:abc".into(),
                bot_id: 123,
            },
        );
        link.owner = Some(42);
        assert!(replace(None, Some(&link)).unwrap());

        scope("sess_ro_test".into(), Some(link.generation), async {
            assert!(
                authorize_tool(
                    "read",
                    &serde_json::json!({"file_path": "README.md"}),
                    "sess_ro_test",
                    Some(&workspace),
                )
                .await
                .is_ok()
            );
            assert!(
                authorize_tool(
                    "agentgrep",
                    &serde_json::json!({"query": "main", "path": "src"}),
                    "sess_ro_test",
                    Some(&workspace),
                )
                .await
                .is_ok()
            );
            // Disconnecting invalidates even read-only tool authorization (fail-closed).
            assert!(replace(Some(link.generation), None).unwrap());
            assert!(
                authorize_tool(
                    "read",
                    &serde_json::json!({"file_path": "README.md"}),
                    "sess_ro_test",
                    Some(&workspace),
                )
                .await
                .is_err()
            );
        })
        .await;

        crate::env::remove_var("RAYU_HOME");
    }

    #[test]
    fn select_hosted_session_for_prefers_requesting_product_and_skips_dead_sessions() {
        let _guard = crate::storage::lock_test_env();
        let temp = tempfile::tempdir().unwrap();
        let prev_auth = std::env::var_os("RAYU_AUTH_CONFIG_DIR");
        let prev_home = std::env::var_os("RAYU_HOME");
        crate::env::set_var("RAYU_HOME", temp.path());
        crate::env::set_var("RAYU_AUTH_CONFIG_DIR", temp.path());

        let now = chrono::Utc::now().timestamp_millis();
        // CLI has an expired token with NO refresh_token (dead session)
        let dead_cli = crate::rayu::RayuSession {
            access_token: "dead-cli-token".into(),
            refresh_token: String::new(),
            expires_at: now - 60_000,
            user: crate::rayu::RayuSessionUser {
                id: 111,
                email: Some("dead@example.invalid".into()),
                display_name: None,
                avatar_url: None,
                role: "user".into(),
            },
        };
        let desktop = crate::rayu::RayuSession {
            access_token: "desktop-token".into(),
            refresh_token: "desktop-refresh".into(),
            expires_at: now + 3_600_000,
            user: crate::rayu::RayuSessionUser {
                id: 222,
                email: Some("desktop@example.invalid".into()),
                display_name: None,
                avatar_url: None,
                role: "user".into(),
            },
        };
        let vscode = crate::rayu::RayuSession {
            access_token: "vscode-token".into(),
            refresh_token: "vscode-refresh".into(),
            expires_at: now + 3_600_000,
            user: crate::rayu::RayuSessionUser {
                id: 333,
                email: Some("vscode@example.invalid".into()),
                display_name: None,
                avatar_url: None,
                role: "user".into(),
            },
        };
        crate::rayu::write_session_for(rayucode_core::product::Product::Cli, &dead_cli).unwrap();
        crate::rayu::write_session_for(rayucode_core::product::Product::Desktop, &desktop).unwrap();
        crate::rayu::write_session_for(rayucode_core::product::Product::Vscode, &vscode).unwrap();

        let (p_vsc, s_vsc) =
            select_hosted_session_for(Some(rayucode_core::product::Product::Vscode)).unwrap();
        assert_eq!(p_vsc, rayucode_core::product::Product::Vscode);
        assert_eq!(s_vsc.user.id, 333);

        let (p_desk, s_desk) =
            select_hosted_session_for(Some(rayucode_core::product::Product::Desktop)).unwrap();
        assert_eq!(p_desk, rayucode_core::product::Product::Desktop);
        assert_eq!(s_desk.user.id, 222);

        // Requesting CLI skips dead_cli (111) and falls back to usable Desktop (222)
        let (p_cli_fallback, s_cli_fallback) =
            select_hosted_session_for(Some(rayucode_core::product::Product::Cli)).unwrap();
        assert_ne!(s_cli_fallback.user.id, 111);
        assert_eq!(p_cli_fallback, rayucode_core::product::Product::Desktop);

        match prev_auth {
            Some(v) => crate::env::set_var("RAYU_AUTH_CONFIG_DIR", v),
            None => crate::env::remove_var("RAYU_AUTH_CONFIG_DIR"),
        }
        match prev_home {
            Some(v) => crate::env::set_var("RAYU_HOME", v),
            None => crate::env::remove_var("RAYU_HOME"),
        }
    }
}
