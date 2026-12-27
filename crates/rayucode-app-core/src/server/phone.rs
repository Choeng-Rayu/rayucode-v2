//! Phones that use this daemon (`docs/PHONE.md`). The work is done in
//! `rayucode-phone`; this connects it to the daemon.
//!
//! Nothing runs and no port is open before somebody has switched it on.

use super::runtime::ServerRuntime;
use anyhow::{Context, Result};
use rayucode_core::product::Product;
use rayucode_phone::{Host, PORT, Phones, Times};
use serde_json::Value;
use std::collections::HashMap;
use std::future::Future;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::OnceLock;
use std::time::{Duration, UNIX_EPOCH};
use tokio::io::DuplexStream;

/// Another address and port for phones, for tests: `127.0.0.1:8796`.
const LISTEN_ENV: &str = "RAYU_PHONE_LISTEN";
const KEEP_AWAKE_EVERY: Duration = Duration::from_secs(5);

/// Serves one connection of the Harness API, for the daemon on this socket.
pub type ServeApi = fn(DuplexStream, PathBuf) -> Pin<Box<dyn Future<Output = ()> + Send>>;

static SERVE_API: OnceLock<ServeApi> = OnceLock::new();
static PHONES: OnceLock<Phones> = OnceLock::new();

/// The API bridge is built next to this crate, not below it. So the executable
/// brings the two together, once and before the daemon starts.
pub fn register_api(serve: ServeApi) {
    SERVE_API.get_or_init(|| serve);
}

/// Phones come back to one engine. So it is the shared one, not one that
/// somebody has started for a test or a single task.
fn can_have_phones(socket: &Path) -> bool {
    (super::is_shared_socket(socket) || super::socket::is_profile_shared_socket(socket))
        && super::lifecycle::temporary_server_policy_from_env().is_none()
}

/// Before the first client connects, because it may ask for phones at once.
pub(super) async fn start(socket: &Path, runtime: &ServerRuntime) {
    let Some(serve) = SERVE_API.get().filter(|_| can_have_phones(socket)) else {
        return;
    };
    let host = match host(*serve, socket.to_path_buf()) {
        Ok(host) => host,
        Err(error) => return crate::logging::warn(&format!("phone: {error:#}")),
    };
    let phones = PHONES.get_or_init(|| Phones::new(host));
    runtime
        .spawn_background_task(async {
            phones.start().await;
            keep_awake(phones).await;
        })
        .await;
}

fn host(serve: ServeApi, socket: PathBuf) -> Result<Host> {
    let listen = match std::env::var(LISTEN_ENV) {
        Ok(listen) => listen
            .parse()
            .with_context(|| format!("{LISTEN_ENV}={listen}"))?,
        Err(_) => SocketAddr::from((Ipv4Addr::UNSPECIFIED, PORT)),
    };
    Ok(Host {
        version: rayucode_build_meta::semver().to_string(),
        user_home: dirs::home_dir().context("There is no home folder.")?,
        rayu_home: crate::storage::rayu_dir()?,
        listen,
        connect: Box::new(move || {
            let (ours, theirs) = tokio::io::duplex(256 * 1024);
            (ours, tokio::spawn(serve(theirs, socket.clone())))
        }),
        mode: Box::new(|chat| {
            let mode = crate::tool::permission_modes::mode(chat)?;
            Some(mode.as_str())
        }),
        product: Box::new(signed_in_product),
        working: Box::new(working),
        times: Times::default(),
    })
}

/// Desktop, VS Code and the terminal each have their own sign-in.
fn signed_in_product() -> &'static str {
    let is_signed_in = |product: &Product| crate::rayu::session_path_for(*product).exists();
    let product = [Product::Desktop, Product::Cli, Product::Vscode]
        .into_iter()
        .find(is_signed_in);
    product.unwrap_or(Product::Cli).as_str()
}

/// The chats in which the AI is working, and since when.
fn working() -> HashMap<String, u64> {
    let Some(folder) = crate::storage::streaming_pids_dir() else {
        return HashMap::new();
    };
    let since = |chat: String| {
        let changed = folder.join(&chat).metadata().and_then(|it| it.modified());
        let since = changed.map(|changed| changed.duration_since(UNIX_EPOCH));
        // It can be over by now.
        let Ok(Ok(since)) = since else { return None };
        Some((chat, since.as_millis() as u64))
    };
    let chats = crate::storage::streaming_session_ids();
    chats.into_iter().filter_map(since).collect()
}

/// A computer that sleeps cannot be reached. While the AI works the daemon
/// keeps it awake anyway. This does the same while a phone is connected.
///
/// Not on Linux: there it would also hold back the lid, and a laptop would stay
/// on in a bag.
async fn keep_awake(phones: &Phones) {
    if cfg!(target_os = "linux") {
        return;
    }
    let mut inhibitor = crate::power_inhibit::PowerInhibitor::new();
    loop {
        phones.somebody_comes().await;
        while phones.is_busy() {
            let power = &crate::config::config().power;
            inhibitor.set_active(power.prevent_sleep_while_streaming);
            tokio::time::sleep(KEEP_AWAKE_EVERY).await;
        }
        inhibitor.set_active(false);
    }
}

/// While a phone can come, the daemon does not end by itself.
pub(super) fn keeps_daemon_alive() -> bool {
    PHONES.get().is_some_and(Phones::keeps_alive)
}

/// Advertised as `phone_v1`.
pub(super) fn is_available() -> bool {
    PHONES.get().is_some()
}

/// The runtime command `phone`.
pub(super) async fn command(args: &[String]) -> Result<(Value, String)> {
    let phones = PHONES.get().context(
        "Phones connect to the shared RayuCode engine. This one was started for something else.",
    )?;
    let (status, sentence) = phones.command(args).await?;
    Ok((serde_json::to_value(status)?, sentence))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_shared_engine_has_phones() {
        let _env = crate::storage::lock_test_env();
        let shared = super::super::socket::shared_socket_path();
        let is_temporary = super::super::lifecycle::temporary_server_policy_from_env().is_some();
        assert_eq!(can_have_phones(&shared), !is_temporary);
        assert!(!can_have_phones(Path::new("/tmp/rayu-mytest.sock")));
    }

    #[tokio::test]
    async fn without_the_api_there_are_no_phones() {
        assert!(!is_available() && !keeps_daemon_alive());
        let error = command(&["pair".to_string()]).await.unwrap_err();
        assert!(error.to_string().contains("shared RayuCode engine"));
    }
}
