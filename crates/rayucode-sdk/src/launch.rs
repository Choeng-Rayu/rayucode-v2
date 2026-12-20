//! Runtime startup and private rayu instances.
//!
//! [`ensure_runtime`] attaches applications to the user's shared runtime.
//! [`launch_instance`] instead creates an isolated runtime directory and state
//! home which the returned owner tears down on drop.

use crate::errors::{Error, ErrorKind, Result};
#[cfg(unix)]
use serde_json::Value;
use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

#[cfg(unix)]
#[path = "launch_upgrade.rs"]
mod shared_upgrade;

const CREDENTIAL_FILES: &[&str] = &[
    "auth.json",
    "openai-auth.json",
    "antigravity_oauth.json",
    "gemini_oauth.json",
    "google_oauth.json",
    "google_credentials.json",
    "config.toml",
];

const EXTERNAL_CREDENTIAL_FILES: &[&str] = &[
    ".claude/.credentials.json",
    ".codex/auth.json",
    ".gemini/oauth_creds.json",
    ".cursor/auth.json",
    ".config/cursor/auth.json",
    "AppData/Roaming/Cursor/auth.json",
    ".config/Cursor/User/globalStorage/state.vscdb",
    ".config/cursor/User/globalStorage/state.vscdb",
    "Library/Application Support/Cursor/User/globalStorage/state.vscdb",
    "Library/Application Support/cursor/User/globalStorage/state.vscdb",
    "AppData/Roaming/Cursor/User/globalStorage/state.vscdb",
    "AppData/Roaming/cursor/User/globalStorage/state.vscdb",
    ".config/github-copilot/hosts.json",
    ".config/github-copilot/apps.json",
    ".copilot/config.json",
    ".hermes/auth.json",
    ".pi/agent/auth.json",
    ".openclaw/agent/auth.json",
    ".openclaw/credentials/oauth.json",
    ".local/share/opencode/auth.json",
];

/// Operator ownership mode for autonomous wake requests.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum WakeMode {
    #[default]
    Internal,
    External,
}

impl WakeMode {
    fn as_str(self) -> &'static str {
        match self {
            Self::Internal => "internal",
            Self::External => "external",
        }
    }
}

/// Options for starting a private rayu instance.
pub struct LaunchOptions {
    /// State directory for the instance. A temporary, drop-cleaned directory is
    /// used when omitted; an explicit directory is persistent.
    pub rayu_home: Option<PathBuf>,
    /// Working directory inherited by sessions created in the instance.
    pub working_dir: Option<PathBuf>,
    /// Share the user's provider login files. Enabled by default.
    pub inherit_logins: bool,
    /// rayu executable. Defaults to `rayu` on `$PATH`.
    pub binary: Option<PathBuf>,
    /// Extra environment variables for the private instance.
    pub env: HashMap<OsString, OsString>,
    /// Default model for spawned swarm workers, unless overridden per spawn.
    /// `inherit` defaults to the coordinator's model and auth route.
    /// This is applied as the operator-level
    /// `RAYU_SWARM_MODEL` override and takes precedence over `env`.
    pub swarm_model: Option<String>,
    /// Who executes autonomous wake requests. Applied as the operator-level
    /// `RAYU_WAKE_MODE` override and takes precedence over `env`.
    pub wake_mode: Option<WakeMode>,
    /// How long to wait for the API socket to accept connections.
    pub startup_timeout: Duration,
    /// Forward the bridge's stderr instead of capturing it for startup errors.
    pub inherit_stderr: bool,
    /// Maximum time spent removing a temporary home which is still being
    /// written by background work.
    pub cleanup_timeout: Duration,
    /// Client identity used by [`crate::RayucodeClient::launch`].
    pub client_name: String,
    /// Advertise that the client can collect human answers during private turns.
    pub supports_user_questions: bool,
    /// Request timeout used by [`crate::RayucodeClient::launch`].
    pub request_timeout: Option<Duration>,
    /// Socket override used only by [`ensure_runtime`]. Kept here for backwards
    /// compatibility with the original shared-runtime launcher.
    pub api_socket: Option<PathBuf>,
    /// Shared-runtime startup timeout used only by [`ensure_runtime`].
    ///
    /// This retains the original Rust SDK field while `startup_timeout` matches
    /// private-instance launch terminology.
    pub start_timeout: Duration,
}

impl Default for LaunchOptions {
    fn default() -> Self {
        Self {
            rayu_home: None,
            working_dir: None,
            inherit_logins: true,
            binary: None,
            env: HashMap::new(),
            swarm_model: None,
            wake_mode: None,
            startup_timeout: Duration::from_secs(30),
            inherit_stderr: false,
            cleanup_timeout: Duration::from_secs(30),
            client_name: concat!("rayucode-sdk-rs/", env!("CARGO_PKG_VERSION")).to_string(),
            supports_user_questions: false,
            request_timeout: Some(Duration::from_secs(30)),
            api_socket: None,
            start_timeout: Duration::from_secs(30),
        }
    }
}

/// A running private instance. Dropping it stops both bridge and daemon, then
/// removes an SDK-created temporary home. Caller-supplied homes are preserved.
pub struct LaunchedInstance {
    pub socket_path: PathBuf,
    pub rayu_home: PathBuf,
    runtime_dir: PathBuf,
    child: Mutex<Option<Child>>,
    ephemeral: bool,
    cleanup_timeout: Duration,
    stopped: AtomicBool,
}

impl LaunchedInstance {
    fn shutdown(&self) {
        if self.stopped.swap(true, Ordering::AcqRel) {
            return;
        }

        stop_instance_daemon(&self.rayu_home, &self.runtime_dir);
        if let Ok(mut slot) = self.child.lock()
            && let Some(mut child) = slot.take()
        {
            terminate_child(&mut child);
        }
        if self.ephemeral {
            remove_ephemeral_home(&self.rayu_home, self.cleanup_timeout);
        }
    }
}

impl Drop for LaunchedInstance {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Start an isolated daemon and API bridge and return once its socket accepts.
/// The instance runs the launching binary and never auto-updates, so it stays on that rayu version.
pub fn launch_instance(options: &LaunchOptions) -> Result<LaunchedInstance> {
    let ephemeral = options.rayu_home.is_none();
    let rayu_home = match &options.rayu_home {
        Some(path) => {
            let existed = fs::symlink_metadata(path).is_ok();
            fs::create_dir_all(path).map_err(launch_io)?;
            prepare_instance_root(path, existed)?;
            path.clone()
        }
        None => {
            let home = tempfile::Builder::new()
                .prefix("rayucode-sdk-instance-")
                .tempdir()
                .map_err(launch_io)?
                .keep();
            prepare_instance_root(&home, false)?;
            home
        }
    };

    let runtime_dir = rayu_home.join("run");
    fs::create_dir_all(&runtime_dir).map_err(launch_io)?;
    set_owner_only_dir(&runtime_dir)?;
    let socket_path = runtime_dir.join("rayu-api.sock");
    for stale in [
        "rayu-api.sock",
        "rayu.sock",
        "rayu-debug.sock",
        "rayu.sock.hash",
    ] {
        let _ = fs::remove_file(runtime_dir.join(stale));
    }

    let cleanup_on_error = || {
        if ephemeral {
            remove_ephemeral_home(&rayu_home, Duration::ZERO);
        }
    };
    if options.inherit_logins
        && let Err(error) = inherit_credentials(&user_rayu_home(), &rayu_home)
    {
        cleanup_on_error();
        return Err(error);
    }

    // A caller-supplied home may already register a daemon for this runtime
    // directory. Record it so a failed launch never stops a daemon it did not start.
    let registered_before = registered_daemon_pid(&rayu_home, &runtime_dir);

    let binary = options
        .binary
        .clone()
        .unwrap_or_else(|| PathBuf::from("rayu"));
    let mut command = Command::new(&binary);
    crate::process::no_console_window(&mut command);
    command
        // `--no-update` turns off the bridge's own background update check, which
        // also runs for source builds.
        .args([
            OsStr::new("--no-update"),
            OsStr::new("api-bridge"),
            OsStr::new("--api-socket"),
        ])
        .arg(&socket_path)
        .current_dir(
            options
                .working_dir
                .as_deref()
                .unwrap_or_else(|| Path::new(".")),
        )
        .env("RAYU_HOME", &rayu_home)
        .env("RAYU_RUNTIME_DIR", &runtime_dir)
        .env("RAYU_API_SOCKET", &socket_path)
        .env("RAYU_SOCKET", runtime_dir.join("rayu.sock"))
        // An empty private home always looks out of date, so the release updater
        // would replace and restart the runtime mid-session: the client's turn fails
        // and the restarted server is orphaned. The variable is inherited by every
        // rayu process the instance spawns (argv is not), so it keeps the release
        // auto-installer off in those too. The shared runtime still updates.
        .env("RAYU_NO_AUTO_UPDATE", "1")
        .envs(options.env.iter())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(if options.inherit_stderr {
            Stdio::inherit()
        } else {
            Stdio::piped()
        });
    if let Some(swarm_model) = options.swarm_model.as_deref() {
        command.env("RAYU_SWARM_MODEL", swarm_model);
    }
    if let Some(wake_mode) = options.wake_mode {
        command.env("RAYU_WAKE_MODE", wake_mode.as_str());
    }

    let spawn_result = {
        let mut attempt = 0u32;
        loop {
            match command.spawn() {
                Ok(child) => break Ok(child),
                Err(cause)
                    if cause.kind() == std::io::ErrorKind::ExecutableFileBusy && attempt < 10 =>
                {
                    // On Linux, spawning a freshly written executable can briefly
                    // hit ETXTBSY while another thread's concurrent fork() still
                    // holds a CLOEXEC write fd before exec().
                    attempt += 1;
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(cause) => break Err(cause),
            }
        }
    };
    let mut child = match spawn_result {
        Ok(child) => child,
        Err(cause) => {
            cleanup_on_error();
            let message = if cause.kind() == std::io::ErrorKind::NotFound {
                format!(
                    "could not run `{}`: rayu is not installed, or not on PATH. Install it from https://rayucode.com, or pass `binary` with its full path.",
                    binary.display()
                )
            } else {
                format!("could not run `{}`: {cause}", binary.display())
            };
            return Err(Error::new(ErrorKind::RayuNotFound, message));
        }
    };
    let stderr = std::sync::Arc::new(Mutex::new(String::new()));
    let mut stderr_reader = child.stderr.take().map(|mut pipe| {
        let stderr = std::sync::Arc::clone(&stderr);
        std::thread::spawn(move || {
            let mut chunk = [0_u8; 1024];
            while let Ok(count) = pipe.read(&mut chunk) {
                if count == 0 {
                    break;
                }
                if let Ok(mut captured) = stderr.lock() {
                    captured.push_str(&String::from_utf8_lossy(&chunk[..count]));
                    if captured.len() > 4000 {
                        let mut keep_from = captured.len() - 4000;
                        while !captured.is_char_boundary(keep_from) {
                            keep_from += 1;
                        }
                        captured.drain(..keep_from);
                    }
                }
            }
        })
    });

    let deadline = Instant::now() + options.startup_timeout;
    while Instant::now() < deadline {
        if socket_accepts(&socket_path) {
            return Ok(LaunchedInstance {
                socket_path,
                rayu_home,
                runtime_dir,
                child: Mutex::new(Some(child)),
                ephemeral,
                cleanup_timeout: options.cleanup_timeout,
                stopped: AtomicBool::new(false),
            });
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                // The daemon is a separate process the bridge spawned, so the bridge
                // exiting does not stop it. Stop it before joining stderr: a daemon
                // that inherited the pipe would keep the reader blocked.
                stop_daemon_started_by_failed_launch(&rayu_home, &runtime_dir, registered_before);
                if let Some(reader) = stderr_reader.take() {
                    let _ = reader.join();
                }
                let stderr = stderr.lock().map(|value| value.clone()).unwrap_or_default();
                cleanup_on_error();
                return Err(Error::new(
                    ErrorKind::StartupFailed,
                    format!(
                        "rayu exited during startup ({status}){}",
                        stderr_suffix(&stderr)
                    ),
                ));
            }
            Ok(None) => {}
            Err(cause) => {
                stop_daemon_started_by_failed_launch(&rayu_home, &runtime_dir, registered_before);
                terminate_child(&mut child);
                cleanup_on_error();
                return Err(Error::new(ErrorKind::StartupFailed, cause.to_string()));
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    }

    stop_daemon_started_by_failed_launch(&rayu_home, &runtime_dir, registered_before);
    terminate_child(&mut child);
    if let Some(reader) = stderr_reader.take() {
        let _ = reader.join();
    }
    let stderr = stderr.lock().map(|value| value.clone()).unwrap_or_default();
    cleanup_on_error();
    Err(Error::new(
        ErrorKind::StartupTimeout,
        format!(
            "rayu did not create its API socket at {} within {:?}{}",
            socket_path.display(),
            options.startup_timeout,
            stderr_suffix(&stderr)
        ),
    ))
}

/// Resolve the user's normal rayu home before a private instance overrides it.
pub fn user_rayu_home() -> PathBuf {
    std::env::var_os("RAYU_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home_dir().join(".rayu"))
}

/// Share rotating login records with an instance and copy mutable config.
/// Returns the instance-relative paths which were inherited.
pub fn inherit_credentials(from_home: &Path, to_home: &Path) -> Result<Vec<PathBuf>> {
    fs::create_dir_all(to_home).map_err(launch_io)?;
    let metadata = fs::symlink_metadata(to_home).map_err(launch_io)?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(Error::new(
            ErrorKind::InvalidInstanceHome,
            format!(
                "instance home must be a real directory, not a link or file: {}",
                to_home.display()
            ),
        ));
    }
    if from_home.exists() && fs::canonicalize(from_home).ok() == fs::canonicalize(to_home).ok() {
        return Err(Error::new(
            ErrorKind::InvalidInstanceHome,
            "instance home must be different from the user's rayu home",
        ));
    }

    let mut inherited = Vec::new();
    for name in CREDENTIAL_FILES {
        let source = from_home.join(name);
        if !source.is_file() {
            continue;
        }
        let destination = to_home.join(name);
        if *name == "config.toml" {
            fs::copy(&source, &destination).map_err(launch_io)?;
            set_owner_only_file(&destination)?;
        } else {
            link_credential_file(&source, to_home, Path::new(name))?;
        }
        inherited.push(PathBuf::from(name));
    }

    // Provider env files live in the platform config directory. Link exact
    // files, never the directory, so cleanup cannot traverse into user data.
    if let Ok(entries) = fs::read_dir(user_app_config_dir()) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            if !name.to_string_lossy().ends_with(".env") || !entry.path().is_file() {
                continue;
            }
            let relative = PathBuf::from("config").join("rayucode").join(&name);
            link_credential_file(&entry.path(), to_home, &relative)?;
            inherited.push(relative);
        }
    }

    let home = home_dir();
    for relative in EXTERNAL_CREDENTIAL_FILES {
        let source = home.join(relative);
        if !source.is_file() {
            continue;
        }
        let instance_relative = PathBuf::from("external").join(relative);
        link_credential_file(&source, to_home, &instance_relative)?;
        inherited.push(instance_relative);
    }

    // OpenClaw's current credential store is per-agent. Enumerate only one
    // agent-id level and only the two filenames its loader recognizes.
    if let Ok(agents) = fs::read_dir(home.join(".openclaw/agents")) {
        for agent in agents.flatten().filter(|entry| entry.path().is_dir()) {
            for name in ["auth-profiles.json", "auth.json"] {
                let relative = PathBuf::from(".openclaw")
                    .join("agents")
                    .join(agent.file_name())
                    .join("agent")
                    .join(name);
                let source = home.join(&relative);
                if source.is_file() {
                    let instance_relative = PathBuf::from("external").join(&relative);
                    link_credential_file(&source, to_home, &instance_relative)?;
                    inherited.push(instance_relative);
                }
            }
        }
    }
    Ok(inherited)
}

fn link_credential_file(source: &Path, root: &Path, relative: &Path) -> Result<()> {
    let parent_relative = relative.parent().unwrap_or_else(|| Path::new(""));
    let parent = ensure_instance_directory(root, parent_relative)?;
    let destination = parent.join(relative.file_name().unwrap_or_default());
    let _ = fs::remove_file(&destination);
    link_file(source, &destination)
}

#[cfg(unix)]
fn link_file(source: &Path, destination: &Path) -> Result<()> {
    std::os::unix::fs::symlink(source, destination).map_err(launch_io)
}

#[cfg(windows)]
fn link_file(source: &Path, destination: &Path) -> Result<()> {
    // Preserve rotating credentials rather than silently creating a stale copy.
    // Windows may require Developer Mode or symlink privileges; report that OS
    // error to the caller when links are unavailable.
    std::os::windows::fs::symlink_file(source, destination).map_err(launch_io)
}

fn ensure_instance_directory(root: &Path, relative: &Path) -> Result<PathBuf> {
    if relative.is_absolute()
        || relative
            .components()
            .any(|part| matches!(part, std::path::Component::ParentDir))
    {
        return Err(Error::new(
            ErrorKind::InvalidInstanceHome,
            format!("unsafe instance path: {}", relative.display()),
        ));
    }
    let mut current = root.to_path_buf();
    for part in relative.components() {
        current.push(part);
        match fs::symlink_metadata(&current) {
            Ok(meta) if meta.file_type().is_symlink() => {
                fs::remove_file(&current).map_err(launch_io)?;
                fs::create_dir(&current).map_err(launch_io)?;
            }
            Ok(meta) if !meta.is_dir() => {
                return Err(Error::new(
                    ErrorKind::InvalidInstanceHome,
                    format!(
                        "instance credential path is not a directory: {}",
                        current.display()
                    ),
                ));
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                fs::create_dir(&current).map_err(launch_io)?;
            }
            Err(error) => return Err(launch_io(error)),
        }
        set_owner_only_dir(&current)?;
    }
    Ok(current)
}

/// Progress while a shared runtime comes up.
pub type Progress<'a> = dyn Fn(&str) + 'a;

/// Whether anything is listening on a socket path.
pub fn socket_accepts(path: &Path) -> bool {
    rayucode_transport::is_socket_path(path)
}

/// Locate a sibling executable next to our own, falling back to `$PATH`.
fn sibling_exe(name: &str) -> PathBuf {
    sibling_exe_next_to(std::env::current_exe().ok().as_deref(), name)
}

fn sibling_exe_next_to(current: Option<&Path>, name: &str) -> PathBuf {
    let name = format!("{name}{}", std::env::consts::EXE_SUFFIX);
    current
        .and_then(|exe| exe.parent().map(|dir| dir.join(&name)))
        .filter(|path| path.is_file())
        .unwrap_or_else(|| PathBuf::from(name))
}

/// Start the user's shared daemon and API bridge if necessary.
pub fn ensure_runtime(options: &LaunchOptions, progress: &Progress<'_>) -> Result<()> {
    let api = options
        .api_socket
        .clone()
        .unwrap_or_else(rayucode_harness_api::api_socket_path);
    let rayu = options
        .binary
        .clone()
        .unwrap_or_else(|| sibling_exe("rayu"));
    let legacy = rayucode_harness_api::legacy_socket_path();
    // A custom API socket may be a forwarded remote endpoint. Only the normal
    // local shared runtime can be offered our explicit packaged companion. A
    // PATH fallback is intentionally not an upgrade candidate.
    #[cfg(unix)]
    if shared_upgrade::is_local_shared(&api, &legacy, &rayu) && socket_accepts(&legacy) {
        shared_upgrade::offer(&legacy, &rayu, options.start_timeout, progress);
    }
    if socket_accepts(&api) {
        return Ok(());
    }
    if !socket_accepts(&legacy) {
        progress("starting rayu runtime...");
        spawn_detached(&rayu, &["serve"]).map_err(|error| {
            Error::new(
                ErrorKind::LaunchFailed,
                format!("could not start the rayu runtime: {error}"),
            )
        })?;
        wait_for_socket(&legacy, "rayu runtime", options.start_timeout)?;
    }
    progress("starting harness API bridge...");
    let standalone_bridge = sibling_exe("rayu-harness-api-bridge");
    let (bridge, bridge_args) =
        shared_bridge_launch(&rayu, &standalone_bridge, options.binary.is_some());
    spawn_detached(bridge, bridge_args).map_err(|error| {
        Error::new(
            ErrorKind::LaunchFailed,
            format!("could not start the harness API bridge: {error}"),
        )
    })?;
    wait_for_socket(&api, "harness API bridge", options.start_timeout)
}

/// Keep the bridge aligned with the selected runtime. An old standalone left
/// beside Desktop must not silently disable newer routing and identity support.
/// Standalone-only bundles remain supported when no CLI companion was selected.
fn shared_bridge_launch<'a>(
    rayu: &'a Path,
    standalone: &'a Path,
    explicit_runtime: bool,
) -> (&'a Path, &'static [&'static str]) {
    if explicit_runtime || rayu.is_file() || !standalone.is_file() {
        (rayu, &["api-bridge"])
    } else {
        (standalone, &[])
    }
}

fn spawn_detached(program: &Path, args: &[&str]) -> std::io::Result<()> {
    let mut command = Command::new(program);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // A GUI host (RayuCode Desktop) has no console to share, so each
    // console-subsystem child would open its own window. CREATE_NO_WINDOW
    // gives the daemon a hidden console its own children inherit, and a new
    // process group keeps the host's Ctrl+C or exit from reaching it.
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        command.creation_flags(CREATE_NEW_PROCESS_GROUP | crate::process::CREATE_NO_WINDOW);
    }
    command.spawn().map(drop)
}

/// Block until `path` accepts connections, or the timeout expires.
pub fn wait_for_socket(path: &Path, what: &str, timeout: Duration) -> Result<()> {
    let deadline = Instant::now() + timeout;
    // Runtime startup normally takes only a few milliseconds after the first
    // failed dial. A fixed 100ms sleep therefore imposed almost exactly 100ms
    // of artificial latency on every cold desktop launch. Start aggressively,
    // then back off so a genuinely broken runtime still costs little CPU while
    // we wait for the diagnostic timeout.
    let mut retry_delay = Duration::from_millis(2);
    const MAX_RETRY_DELAY: Duration = Duration::from_millis(25);
    while Instant::now() < deadline {
        if socket_accepts(path) {
            return Ok(());
        }
        std::thread::sleep(retry_delay.min(deadline.saturating_duration_since(Instant::now())));
        retry_delay = (retry_delay * 2).min(MAX_RETRY_DELAY);
    }
    Err(Error::new(
        ErrorKind::LaunchFailed,
        format!("timed out waiting for the {what} at {}", path.display()),
    ))
}

#[cfg(unix)]
fn read_daemon_pid(home: &Path, runtime_dir: &Path) -> Option<i32> {
    let raw = fs::read(home.join("servers.json")).ok()?;
    let registry: Value = serde_json::from_slice(&raw).ok()?;
    let socket = runtime_dir.join("rayu.sock");
    registry.as_object()?.values().find_map(|entry| {
        let entry = entry.as_object()?;
        if Path::new(entry.get("socket")?.as_str()?) != socket {
            return None;
        }
        let pid = i32::try_from(entry.get("pid")?.as_i64()?).ok()?;
        (pid > 1).then_some(pid)
    })
}

#[cfg(unix)]
fn stop_instance_daemon(home: &Path, runtime_dir: &Path) {
    if let Some(pid) = read_daemon_pid(home, runtime_dir) {
        stop_daemon_pid(pid);
    }
}

/// Pid of a daemon already registered for this runtime directory before the
/// launch started. A failed launch must not stop that daemon.
#[cfg(unix)]
fn registered_daemon_pid(home: &Path, runtime_dir: &Path) -> Option<i32> {
    read_daemon_pid(home, runtime_dir)
}

/// Stop the daemon a failed launch registered. A daemon that was already
/// registered before the launch belongs to someone else and is left alone.
#[cfg(unix)]
fn stop_daemon_started_by_failed_launch(
    home: &Path,
    runtime_dir: &Path,
    registered_before: Option<i32>,
) {
    if let Some(pid) = read_daemon_pid(home, runtime_dir)
        && Some(pid) != registered_before
    {
        stop_daemon_pid(pid);
    }
}

#[cfg(unix)]
fn stop_daemon_pid(pid: i32) {
    signal_process_group(pid, libc::SIGTERM);
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        if !process_exists(pid) {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    signal_process_group(pid, libc::SIGKILL);
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline && process_exists(pid) {
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[cfg(not(unix))]
fn registered_daemon_pid(_home: &Path, _runtime_dir: &Path) -> Option<i32> {
    None
}

#[cfg(not(unix))]
fn stop_daemon_started_by_failed_launch(
    _home: &Path,
    _runtime_dir: &Path,
    _registered_before: Option<i32>,
) {
}

#[cfg(not(unix))]
fn stop_instance_daemon(_home: &Path, _runtime_dir: &Path) {}

#[cfg(unix)]
fn signal_process_group(pid: i32, signal: i32) {
    // SAFETY: `kill` does not retain pointers; both calls use validated pids.
    unsafe {
        if libc::kill(-pid, signal) != 0 {
            libc::kill(pid, signal);
        }
    }
}

#[cfg(unix)]
fn process_exists(pid: i32) -> bool {
    // SAFETY: signal 0 only probes whether the numeric pid exists.
    unsafe { libc::kill(pid, 0) == 0 }
}

#[cfg(unix)]
fn terminate_child(child: &mut Child) {
    if matches!(child.try_wait(), Ok(Some(_))) {
        return;
    }
    // SAFETY: the child id came from `std::process::Child` and is live here.
    unsafe {
        libc::kill(child.id() as i32, libc::SIGTERM);
    }
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        if matches!(child.try_wait(), Ok(Some(_))) {
            return;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    let _ = child.kill();
    let _ = child.wait();
}

#[cfg(not(unix))]
fn terminate_child(child: &mut Child) {
    if matches!(child.try_wait(), Ok(Some(_))) {
        return;
    }
    // std's Windows Child::kill uses TerminateProcess. There is no portable
    // graceful signal equivalent, so terminate immediately and reap it.
    let _ = child.kill();
    let _ = child.wait();
}

fn remove_ephemeral_home(home: &Path, timeout: Duration) {
    let Some(name) = home.file_name().and_then(OsStr::to_str) else {
        return;
    };
    if home.parent() != Some(std::env::temp_dir().as_path())
        || !name.starts_with("rayucode-sdk-instance-")
    {
        return;
    }
    let deadline = Instant::now() + timeout;
    loop {
        let _ = fs::remove_dir_all(home);
        if !home.exists() || Instant::now() >= deadline {
            return;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

fn stderr_suffix(stderr: &str) -> String {
    let trimmed = stderr.trim();
    if trimmed.is_empty() {
        String::new()
    } else {
        format!(":\n{trimmed}")
    }
}

fn home_dir() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

/// Resolve the user's platform rayucode config directory.
pub fn user_app_config_dir() -> PathBuf {
    #[cfg(target_os = "macos")]
    {
        home_dir().join("Library/Application Support/rayucode")
    }
    #[cfg(target_os = "windows")]
    {
        std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| home_dir().join("AppData/Roaming"))
            .join("rayucode")
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| home_dir().join(".config"))
            .join("rayucode")
    }
}

#[cfg(unix)]
fn set_owner_only_dir(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).map_err(launch_io)
}

#[cfg(unix)]
fn set_owner_only_file(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600)).map_err(launch_io)
}

#[cfg(windows)]
fn set_owner_only_dir(path: &Path) -> Result<()> {
    reject_reparse_point(path)?;
    rayucode_core::fs::set_directory_permissions_owner_only(path).map_err(launch_io)
}

#[cfg(windows)]
fn prepare_instance_root(path: &Path, existed: bool) -> Result<()> {
    // A caller-provided persistent home may be a user directory with its own
    // ACL. Harden only directories this SDK created.
    if existed {
        reject_reparse_point(path)
    } else {
        set_owner_only_dir(path)
    }
}

#[cfg(not(windows))]
fn prepare_instance_root(path: &Path, _existed: bool) -> Result<()> {
    set_owner_only_dir(path)
}

#[cfg(windows)]
fn set_owner_only_file(path: &Path) -> Result<()> {
    reject_reparse_point(path)?;
    rayucode_core::fs::set_permissions_owner_only(path).map_err(launch_io)
}

#[cfg(windows)]
fn reject_reparse_point(path: &Path) -> Result<()> {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    let metadata = fs::symlink_metadata(path).map_err(launch_io)?;
    if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(launch_io(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!(
                "refusing to change the ACL of a reparse point: {}",
                path.display()
            ),
        )));
    }
    Ok(())
}

#[cfg(not(any(unix, windows)))]
fn set_owner_only_dir(_path: &Path) -> Result<()> {
    Ok(())
}

#[cfg(not(any(unix, windows)))]
fn set_owner_only_file(_path: &Path) -> Result<()> {
    Ok(())
}

fn launch_io(error: std::io::Error) -> Error {
    Error::new(ErrorKind::LaunchFailed, error.to_string())
}

#[cfg(test)]
mod executable_tests {
    use super::*;

    #[test]
    fn selected_runtime_bridge_wins_over_stale_standalone() {
        let root = tempfile::tempdir().unwrap();
        let runtime = root.path().join("rayucode");
        let standalone = root.path().join("rayu-harness-api-bridge");
        fs::write(&standalone, b"obsolete bridge").unwrap();
        // An explicit command can also be a bare name resolved through PATH.
        assert_eq!(
            shared_bridge_launch(&runtime, &standalone, true),
            (runtime.as_path(), &["api-bridge"][..])
        );
        fs::write(&runtime, b"current runtime").unwrap();
        assert_eq!(
            shared_bridge_launch(&runtime, &standalone, false),
            (runtime.as_path(), &["api-bridge"][..])
        );
    }

    #[test]
    fn standalone_only_bundle_and_path_runtime_remain_supported() {
        let root = tempfile::tempdir().unwrap();
        let runtime = root.path().join("rayucode");
        let standalone = root.path().join("rayu-harness-api-bridge");
        assert_eq!(
            shared_bridge_launch(&runtime, &standalone, false),
            (runtime.as_path(), &["api-bridge"][..])
        );
        fs::write(&standalone, b"standalone-only bundle").unwrap();
        assert_eq!(
            shared_bridge_launch(&runtime, &standalone, false),
            (standalone.as_path(), &[][..])
        );
    }

    #[test]
    fn sibling_executable_uses_platform_suffix_in_bundle_with_spaces() {
        let root = tempfile::tempdir().unwrap();
        let bundle = root.path().join("RayuCode package with spaces 雪");
        fs::create_dir(&bundle).unwrap();
        let current = bundle.join(format!("rayucode-desktop{}", std::env::consts::EXE_SUFFIX));
        for name in ["rayu", "rayu-harness-api-bridge"] {
            let companion = bundle.join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
            fs::write(&companion, b"test executable").unwrap();
            assert_eq!(sibling_exe_next_to(Some(&current), name), companion);
        }
    }

    #[test]
    fn sibling_executable_fallback_uses_platform_suffix() {
        let root = tempfile::tempdir().unwrap();
        let current = root.path().join("rayucode-desktop");
        for name in ["rayu", "rayu-harness-api-bridge"] {
            let expected = PathBuf::from(format!("{name}{}", std::env::consts::EXE_SUFFIX));
            assert_eq!(sibling_exe_next_to(None, name), expected);
            assert_eq!(sibling_exe_next_to(Some(&current), name), expected);
            fs::create_dir(root.path().join(&expected)).unwrap();
            assert_eq!(sibling_exe_next_to(Some(&current), name), expected);
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn swarm_model_reaches_runtime_and_overrides_generic_environment() {
        use std::os::unix::fs::PermissionsExt;

        let sandbox = tempfile::tempdir().expect("sandbox");
        let binary = sandbox.path().join("capture-env");
        let captured = sandbox.path().join("swarm-model.txt");
        fs::write(
            &binary,
            "#!/bin/sh\nprintf '%s' \"$RAYU_SWARM_MODEL\" > \"$CAPTURE_PATH\"\nexit 1\n",
        )
        .expect("write fake runtime");
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o700))
            .expect("make fake runtime executable");

        let mut options = LaunchOptions {
            rayu_home: Some(sandbox.path().join("instance")),
            inherit_logins: false,
            binary: Some(binary),
            swarm_model: Some("inherit".to_string()),
            startup_timeout: Duration::from_secs(2),
            ..LaunchOptions::default()
        };
        options.env.insert(
            OsString::from("CAPTURE_PATH"),
            captured.as_os_str().to_owned(),
        );
        options.env.insert(
            OsString::from("RAYU_SWARM_MODEL"),
            OsString::from("unwanted-model"),
        );

        assert!(
            launch_instance(&options).is_err(),
            "fake runtime should fail startup"
        );
        assert_eq!(
            fs::read_to_string(captured).expect("captured model"),
            "inherit"
        );
    }

    #[cfg(unix)]
    #[test]
    fn wake_mode_reaches_runtime_and_overrides_generic_environment() {
        use std::os::unix::fs::PermissionsExt;

        let sandbox = tempfile::tempdir().expect("sandbox");
        let binary = sandbox.path().join("capture-env");
        let captured = sandbox.path().join("wake-mode.txt");
        fs::write(
            &binary,
            "#!/bin/sh\nprintf '%s' \"$RAYU_WAKE_MODE\" > \"$CAPTURE_PATH\"\nexit 1\n",
        )
        .unwrap();
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o700)).unwrap();
        let mut options = LaunchOptions {
            rayu_home: Some(sandbox.path().join("instance")),
            inherit_logins: false,
            binary: Some(binary),
            wake_mode: Some(WakeMode::External),
            startup_timeout: Duration::from_secs(2),
            ..LaunchOptions::default()
        };
        options
            .env
            .insert("CAPTURE_PATH".into(), captured.as_os_str().to_owned());
        options
            .env
            .insert("RAYU_WAKE_MODE".into(), "internal".into());
        assert!(launch_instance(&options).is_err());
        assert_eq!(fs::read_to_string(captured).unwrap(), "external");
    }

    #[cfg(unix)]
    #[test]
    fn private_instances_disable_auto_update() {
        use std::os::unix::fs::PermissionsExt;

        let sandbox = tempfile::tempdir().expect("sandbox");
        let binary = sandbox.path().join("capture-env");
        let captured = sandbox.path().join("auto-update.txt");
        fs::write(
            &binary,
            "#!/bin/sh\nprintf '%s|%s' \"${RAYU_NO_AUTO_UPDATE-unset}\" \"$*\" > \"$CAPTURE_PATH\"\nexit 1\n",
        )
        .expect("write fake runtime");
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o700))
            .expect("make fake runtime executable");

        let mut options = LaunchOptions {
            rayu_home: Some(sandbox.path().join("instance")),
            inherit_logins: false,
            binary: Some(binary),
            startup_timeout: Duration::from_secs(2),
            ..LaunchOptions::default()
        };
        options.env.insert(
            OsString::from("CAPTURE_PATH"),
            captured.as_os_str().to_owned(),
        );

        assert!(
            launch_instance(&options).is_err(),
            "fake runtime should fail startup"
        );
        assert_eq!(
            fs::read_to_string(captured).expect("captured bridge invocation"),
            format!(
                "1|--no-update api-bridge --api-socket {}",
                sandbox.path().join("instance/run/rayu-api.sock").display()
            )
        );
    }

    #[test]
    fn dropping_an_ephemeral_instance_stops_its_bridge_and_removes_its_home() {
        let home = tempfile::Builder::new()
            .prefix("rayucode-sdk-instance-")
            .tempdir()
            .expect("temp home")
            .keep();
        let runtime_dir = home.join("run");
        fs::create_dir(&runtime_dir).expect("runtime dir");
        let child = Command::new("sleep")
            .arg("30")
            .spawn()
            .expect("sleep child");
        let pid = child.id() as i32;
        let instance = LaunchedInstance {
            socket_path: runtime_dir.join("rayu-api.sock"),
            rayu_home: home.clone(),
            runtime_dir,
            child: Mutex::new(Some(child)),
            ephemeral: true,
            cleanup_timeout: Duration::ZERO,
            stopped: AtomicBool::new(false),
        };

        drop(instance);

        assert!(!process_exists(pid), "owned bridge process survived Drop");
        assert!(!home.exists(), "ephemeral instance home survived Drop");
    }

    /// A daemon owned by the test. Its reaper thread reaps the child as soon as it
    /// exits, so a stopped daemon is never left as a zombie that still answers
    /// `kill(pid, 0)`. The reaper runs on its own thread because `launch_instance`
    /// stops daemons synchronously, before it returns to the test.
    struct StandInDaemon {
        pid: i32,
        exited: std::sync::mpsc::Receiver<()>,
    }

    impl StandInDaemon {
        fn spawn() -> Self {
            let mut child = Command::new("sleep")
                .arg("30")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .expect("stand-in daemon");
            let pid = child.id() as i32;
            let (exited_tx, exited) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let deadline = Instant::now() + Duration::from_secs(10);
                loop {
                    match child.try_wait() {
                        Ok(None) if Instant::now() < deadline => {
                            std::thread::sleep(Duration::from_millis(25));
                        }
                        Ok(Some(_)) => break,
                        // Never leak the stand-in, even when nothing stopped it.
                        _ => {
                            let _ = child.kill();
                            let _ = child.wait();
                            break;
                        }
                    }
                }
                let _ = exited_tx.send(());
            });
            Self { pid, exited }
        }

        fn is_running(&self) -> bool {
            matches!(
                self.exited.try_recv(),
                Err(std::sync::mpsc::TryRecvError::Empty)
            )
        }

        fn wait_for_exit(&self, timeout: Duration) -> bool {
            self.exited.recv_timeout(timeout).is_ok()
        }
    }

    impl Drop for StandInDaemon {
        fn drop(&mut self) {
            if self.is_running() {
                // SAFETY: the reaper has not reaped the child yet, so this pid still names it.
                unsafe {
                    libc::kill(self.pid, libc::SIGKILL);
                }
            }
        }
    }

    /// Registers the stand-in daemon for this runtime, as a real bridge's daemon would.
    const REGISTER_DAEMON: &str = r#"printf '{"x":{"socket":"%s","pid":%s}}' "$RAYU_RUNTIME_DIR/rayu.sock" "$DAEMON_PID" > "$RAYU_HOME/servers.json""#;

    /// Launch a fake `rayu` whose body is `script`; `DAEMON_PID` names `daemon`.
    fn launch_with_fake_runtime(
        sandbox: &Path,
        script: &str,
        daemon: &StandInDaemon,
        rayu_home: Option<PathBuf>,
        startup_timeout: Duration,
    ) -> Result<LaunchedInstance> {
        use std::os::unix::fs::PermissionsExt;

        let binary = sandbox.join("fake-rayu");
        fs::write(&binary, format!("#!/bin/sh\n{script}\n")).expect("write fake runtime");
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o700))
            .expect("make fake runtime executable");
        let mut options = LaunchOptions {
            rayu_home,
            inherit_logins: false,
            binary: Some(binary),
            startup_timeout,
            ..LaunchOptions::default()
        };
        options.env.insert(
            OsString::from("DAEMON_PID"),
            OsString::from(daemon.pid.to_string()),
        );
        launch_instance(&options)
    }

    #[test]
    fn failed_startup_stops_daemon_when_rayu_exits() {
        let sandbox = tempfile::tempdir().expect("sandbox");
        let daemon = StandInDaemon::spawn();
        let error = launch_with_fake_runtime(
            sandbox.path(),
            &format!("{REGISTER_DAEMON}\nexit 1"),
            &daemon,
            None,
            Duration::from_secs(5),
        )
        .err()
        .expect("a runtime that exits should fail startup");
        assert_eq!(error.kind, ErrorKind::StartupFailed);
        assert!(
            daemon.wait_for_exit(Duration::from_secs(2)),
            "daemon registered by the failed runtime survived startup failure"
        );
    }

    #[test]
    fn failed_startup_stops_daemon_when_socket_never_appears() {
        let sandbox = tempfile::tempdir().expect("sandbox");
        let daemon = StandInDaemon::spawn();
        let error = launch_with_fake_runtime(
            sandbox.path(),
            &format!("{REGISTER_DAEMON}\nexec sleep 30"),
            &daemon,
            None,
            Duration::from_secs(2),
        )
        .err()
        .expect("a runtime without an API socket should time out");
        assert_eq!(error.kind, ErrorKind::StartupTimeout);
        assert!(
            daemon.wait_for_exit(Duration::from_secs(2)),
            "daemon registered by the timed-out runtime survived startup failure"
        );
    }

    #[test]
    fn failed_startup_leaves_a_daemon_registered_before_the_launch_running() {
        let sandbox = tempfile::tempdir().expect("sandbox");
        let home = sandbox.path().join("instance");
        let runtime_dir = home.join("run");
        fs::create_dir_all(&runtime_dir).expect("runtime dir");
        let daemon = StandInDaemon::spawn();
        // A caller-supplied home can already register a daemon from an earlier run.
        let registry = serde_json::json!({
            "x": {
                "socket": runtime_dir.join("rayu.sock").display().to_string(),
                "pid": daemon.pid,
            }
        });
        fs::write(home.join("servers.json"), registry.to_string()).expect("registry");
        let error = launch_with_fake_runtime(
            sandbox.path(),
            "exit 1",
            &daemon,
            Some(home),
            Duration::from_secs(5),
        )
        .err()
        .expect("a runtime that exits should fail startup");
        assert_eq!(error.kind, ErrorKind::StartupFailed);
        assert!(
            daemon.is_running(),
            "failed launch stopped a daemon it did not start"
        );
    }
}

#[cfg(all(test, windows))]
mod windows_acl_tests {
    use super::*;
    use std::process::{Command, Stdio};

    fn powershell(script: &str) {
        let output = Command::new("powershell.exe")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                &format!(
                    r#"
$ErrorActionPreference='Stop'
function Assert-PrivateAcl($Acl, [string]$ExpectedSid, [string]$Context) {{
    $raw=[Security.AccessControl.RawSecurityDescriptor]::new($Acl.GetSecurityDescriptorBinaryForm(),0)
    if($null -eq $raw.DiscretionaryAcl -or $raw.DiscretionaryAcl.Count -eq 0) {{throw "$Context has null or empty DACL"}}
    $rules=@($Acl.GetAccessRules($true,$true,[Security.Principal.SecurityIdentifier]))
    if($rules.Count -eq 0) {{throw "$Context has no access rules"}}
    [int64]$effective=0
    foreach($rule in $rules) {{
        if($rule.IdentityReference.Value -ne $ExpectedSid) {{throw "$Context grants another SID"}}
        if($rule.AccessControlType -ne [Security.AccessControl.AccessControlType]::Allow) {{throw "$Context has non-Allow ACE"}}
        if(($rule.PropagationFlags -band [Security.AccessControl.PropagationFlags]::InheritOnly) -eq 0) {{
            $effective=$effective -bor [int64]$rule.FileSystemRights
        }}
    }}
    [int64]$full=[Security.AccessControl.FileSystemRights]::FullControl
    if(($effective -band $full) -ne $full -and ($effective -band 0x10000000) -eq 0) {{throw "$Context lacks effective FullControl"}}
}}
{script}
"#
                ),
            ])
            .env_remove("PSModulePath")
            .stdin(Stdio::null())
            .output()
            .expect("run Windows ACL assertions");
        assert!(
            output.status.success(),
            "ACL assertion failed: {}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
    }

    fn ps_path(path: &Path) -> String {
        path.display().to_string().replace('\'', "''")
    }

    #[test]
    fn sdk_owner_only_helpers_harden_targets_only_and_refuse_reparse_points() {
        let sandbox = tempfile::tempdir().expect("sandbox");
        let root = sandbox.path().join("private");
        fs::create_dir(&root).unwrap();
        powershell(&format!(
            r#"
$r='{}'
$sid=[Security.Principal.WindowsIdentity]::GetCurrent().User.Value
$a=Get-Acl -LiteralPath $r
$a.SetSecurityDescriptorSddlForm("D:P(A;OICI;FA;;;$sid)(A;OICI;FR;;;WD)")
Set-Acl -LiteralPath $r -AclObject $a
[IO.File]::WriteAllText((Join-Path $r 'existing.txt'),'not a secret')
if(-not (Get-Acl (Join-Path $r 'existing.txt')).Sddl.Contains(';;;WD)')) {{throw 'fixture did not inherit Everyone read'}}
"#,
            ps_path(&root)
        ));

        set_owner_only_dir(&root).unwrap();
        powershell(&format!(
            r#"
$r='{}'
$sid=[Security.Principal.WindowsIdentity]::GetCurrent().User.Value
$a=Get-Acl -LiteralPath $r
if(-not $a.AreAccessRulesProtected) {{throw 'directory DACL not protected'}}
Assert-PrivateAcl $a $sid 'directory'
if(-not (Get-Acl (Join-Path $r 'existing.txt')).Sddl.Contains(';;;WD)')) {{throw 'hardening changed unrelated existing child access'}}
[IO.File]::WriteAllText((Join-Path $r 'future.txt'),'new secret fixture')
Assert-PrivateAcl (Get-Acl (Join-Path $r 'future.txt')) $sid 'future child'
"#,
            ps_path(&root)
        ));

        let copied_config = root.join("config.toml");
        fs::write(&copied_config, "model = 'test'").unwrap();
        set_owner_only_file(&copied_config).unwrap();
        powershell(&format!(
            r#"
$p='{}'
$sid=[Security.Principal.WindowsIdentity]::GetCurrent().User.Value
$a=Get-Acl -LiteralPath $p
if(-not $a.AreAccessRulesProtected) {{throw 'secret file DACL not protected'}}
Assert-PrivateAcl $a $sid 'secret file'
"#,
            ps_path(&copied_config)
        ));

        assert!(set_owner_only_file(&sandbox.path().join("missing.txt")).is_err());
        assert!(set_owner_only_dir(&sandbox.path().join("missing-dir")).is_err());

        let existing_root = sandbox.path().join("caller-root");
        fs::create_dir(&existing_root).unwrap();
        powershell(&format!(
            r#"
$r='{}'
$sid=[Security.Principal.WindowsIdentity]::GetCurrent().User.Value
$a=Get-Acl -LiteralPath $r
$a.SetSecurityDescriptorSddlForm("D:P(A;OICI;FA;;;$sid)(A;OICI;FR;;;WD)")
Set-Acl -LiteralPath $r -AclObject $a
"#,
            ps_path(&existing_root)
        ));
        prepare_instance_root(&existing_root, true).unwrap();
        powershell(&format!(
            r#"
$r='{}'
if(-not (Get-Acl -LiteralPath $r).Sddl.Contains(';;;WD)')) {{throw 'caller-provided root ACL was replaced'}}
"#,
            ps_path(&existing_root)
        ));

        let target = sandbox.path().join("junction-target");
        let link = sandbox.path().join("junction-link");
        fs::create_dir(&target).unwrap();
        powershell(&format!(
            r#"
$r='{}'
$sid=[Security.Principal.WindowsIdentity]::GetCurrent().User.Value
$a=Get-Acl -LiteralPath $r
$a.SetSecurityDescriptorSddlForm("D:P(A;OICI;FA;;;$sid)(A;OICI;FR;;;WD)")
Set-Acl -LiteralPath $r -AclObject $a
New-Item -ItemType Junction -Path '{}' -Target $r | Out-Null
"#,
            ps_path(&target),
            ps_path(&link)
        ));

        assert!(
            set_owner_only_dir(&link).is_err(),
            "reparse point must be refused"
        );
        assert!(
            prepare_instance_root(&link, true).is_err(),
            "existing reparse point root must be refused"
        );
        powershell(&format!(
            r#"
$r='{}'
if(-not (Get-Acl -LiteralPath $r).Sddl.Contains(';;;WD)')) {{throw 'reparse point hardening changed the target ACL'}}
"#,
            ps_path(&target)
        ));
        let _ = fs::remove_dir(&link);
    }
}
