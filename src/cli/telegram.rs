use std::io::{self, IsTerminal, Write};
use std::time::Duration;

use crate::telegram::remote::Mode;
use crate::telegram_remote;
use anyhow::{Result, bail, ensure};
use clap::Subcommand;

use super::provider_init::ProviderChoice;

#[derive(Subcommand, Debug)]
pub(crate) enum TelegramCommand {
    /// Pair your Rayu account or a dedicated BotFather bot with this daemon.
    Link {
        /// Enter a BotFather token in a masked prompt or through stdin.
        #[arg(long)]
        botfather: bool,

        /// Disconnect an existing Telegram link before pairing this host.
        #[arg(long)]
        replace_existing: bool,
    },
    /// Control whether a linked chat may uninstall this managed CLI.
    Uninstall {
        #[arg(value_enum, default_value = "status")]
        action: UninstallAction,
    },
    /// Show the link status for this Rayu profile.
    Status,
    /// Reconcile local Telegram settings with the Rayu backend immediately.
    Sync,
    /// Disconnect Telegram from this Rayu profile.
    Disconnect {
        /// Remove local settings even when the hosted account is unavailable.
        #[arg(long)]
        local_only: bool,
    },
}

#[derive(clap::ValueEnum, Clone, Debug)]
pub(crate) enum UninstallAction {
    Enable,
    Disable,
    Status,
}

async fn print_status(
    daemon_status: Option<&serde_json::Value>,
    link: Option<&telegram_remote::Link>,
    sync_error: Option<&str>,
) {
    match link {
        Some(link) => {
            let mode = match link.mode {
                Mode::Hosted { .. } => "Rayu account",
                Mode::BotFather { .. } => "BotFather",
            };
            let cli_online = daemon_status.is_some() || super::dispatch::server_is_running().await;
            let other_product = [
                crate::product::Product::Desktop,
                crate::product::Product::Vscode,
            ]
            .into_iter()
            .find(|product| crate::storage::product_socket_for(*product).is_some());
            let daemon_label = if cli_online {
                "running (CLI)"
            } else if let Some(product) = other_product {
                match product {
                    crate::product::Product::Desktop => "running (Desktop)",
                    crate::product::Product::Vscode => "running (VS Code)",
                    crate::product::Product::Cli => "running (CLI)",
                }
            } else {
                "offline"
            };
            println!("{} · @{bot} · {mode}", link.status(), bot = link.username);
            if let Some(selected) = link.selected.as_deref() {
                println!("Driving session: {selected}");
            }
            println!("Daemon {daemon_label}");
            if let Some(ds) = daemon_status {
                let expired = ds["expired"].as_bool().unwrap_or(false);
                if ds["bridge_running"].as_bool() == Some(false) && !expired {
                    println!("Bridge: inactive");
                }
                if let Some(warning) = ds["bridge_warning"]
                    .as_str()
                    .filter(|s| !s.trim().is_empty())
                {
                    println!("Warning: {warning}");
                } else if let Some(err) = ds["last_error"].as_str().filter(|s| !s.trim().is_empty())
                {
                    println!("Last error: {err}");
                }
            } else if let Some(err) = sync_error.filter(|s| !s.trim().is_empty()) {
                println!("Last error: {err}");
            }
        }
        None => {
            println!("Telegram is disconnected. Run rayu telegram link to pair.");
            if let Some(err) = daemon_status
                .and_then(|ds| {
                    ds["last_error"]
                        .as_str()
                        .or_else(|| ds["bridge_warning"].as_str())
                })
                .or(sync_error)
                .filter(|s| !s.trim().is_empty())
            {
                println!("Note: {err}");
            }
        }
    }
}

pub(crate) async fn run(
    action: TelegramCommand,
    provider: &ProviderChoice,
    model: Option<&str>,
    provider_profile: Option<&str>,
) -> Result<()> {
    let link = telegram_remote::load()?;
    match action {
        TelegramCommand::Uninstall { action } => {
            match action {
                UninstallAction::Enable => telegram_remote::uninstall::set_enabled(true)?,
                UninstallAction::Disable => telegram_remote::uninstall::set_enabled(false)?,
                UninstallAction::Status => {}
            }
            println!(
                "Telegram remote uninstall is {}.",
                if telegram_remote::uninstall::enabled() {
                    "enabled"
                } else {
                    "disabled"
                }
            );
        }

        TelegramCommand::Status => {
            let mut sync_error: Option<String> = None;
            let daemon_status = if super::dispatch::server_is_running().await {
                match telegram_remote::daemon_status().await {
                    Ok(status) => Some(status),
                    Err(err) => {
                        crate::logging::debug(&format!(
                            "telegram status probe could not query daemon: {err}"
                        ));
                        None
                    }
                }
            } else {
                let outcome = telegram_remote::reconcile_hosted_link(None).await?;
                sync_error = outcome.error;
                None
            };
            let latest_link = telegram_remote::load()?;
            print_status(
                daemon_status.as_ref(),
                latest_link.as_ref(),
                sync_error.as_deref(),
            )
            .await;
        }

        TelegramCommand::Sync => {
            let mut sync_error: Option<String> = None;
            let daemon_status = if super::dispatch::server_is_running().await {
                match telegram_remote::daemon_sync().await {
                    Ok(status) => Some(status),
                    Err(err) => {
                        crate::logging::debug(&format!(
                            "daemon telegram sync unavailable, falling back to local reconcile: {err}"
                        ));
                        let outcome = telegram_remote::reconcile_hosted_link(None).await?;
                        sync_error = outcome.error;
                        match telegram_remote::daemon_status().await {
                            Ok(status) => Some(status),
                            Err(status_err) => {
                                crate::logging::debug(&format!(
                                    "telegram status probe after fallback reconcile failed: {status_err}"
                                ));
                                None
                            }
                        }
                    }
                }
            } else {
                let outcome = telegram_remote::reconcile_hosted_link(None).await?;
                sync_error = outcome.error;
                None
            };
            let latest_link = telegram_remote::load()?;
            print_status(
                daemon_status.as_ref(),
                latest_link.as_ref(),
                sync_error.as_deref(),
            )
            .await;
        }

        TelegramCommand::Disconnect { local_only } => {
            if telegram_remote::daemon_disconnect(local_only)
                .await
                .is_err()
                && let Some(link) = link
            {
                if local_only {
                    telegram_remote::disconnect_local(&link)?;
                } else {
                    telegram_remote::disconnect(&link).await?;
                }
            }
            println!("Telegram disconnected on this host.");
        }

        TelegramCommand::Link {
            botfather,
            replace_existing,
        } => {
            ensure!(
                !crate::server::socket_path_is_custom(),
                "Telegram remote runs on the profile's shared daemon socket."
            );
            let effective_replace =
                replace_existing || link.as_ref().is_some_and(|existing| existing.expired());
            if botfather {
                ensure!(
                    effective_replace || link.is_none(),
                    "Run rayu telegram disconnect before pairing another bot, or pass --replace-existing."
                );
            }
            if !super::dispatch::server_is_running().await {
                super::dispatch::spawn_server_with_executable(
                    provider,
                    model,
                    provider_profile,
                    Some(std::env::current_exe()?),
                )
                .await?;
            }
            telegram_remote::require_daemon().await?;
            let paired = if botfather {
                if io::stdin().is_terminal() {
                    eprint!("BotFather token: ");
                    io::stderr().flush()?;
                }
                let token = rayucode_terminal_prompt::read_secret_line()?
                    .trim()
                    .to_owned();
                telegram_remote::daemon_link_botfather(&token, effective_replace).await?
            } else {
                // For hosted links, pass `replace_existing` verbatim so an
                // already-linked backend account is adopted without unlinking
                // unless the user explicitly requested `--replace-existing`.
                telegram_remote::daemon_link_hosted(replace_existing).await?
            };
            if paired.linked {
                println!(
                    "Linked to @{}. Use /sessions in Telegram to pick a Rayu session.",
                    paired.username
                );
                return Ok(());
            }
            let url = paired.url.ok_or_else(|| {
                anyhow::anyhow!("Missing pairing URL in Telegram pairing response")
            })?;
            let expected_generation = paired.generation;
            println!("Open this link on Telegram and tap Start. Treat the link as a password.");
            println!("{url}");
            if io::stdout().is_terminal()
                && let Ok(qr) = rayucode_terminal_prompt::qr::render_unicode_qr(&url)
            {
                println!("{qr}");
            }
            let start = tokio::time::Instant::now();
            let mut consecutive_misses: u8 = 0;
            let mut bridge_inactive_streak: u8 = 0;
            let mut last_reported_error: Option<String> = None;
            while start.elapsed() < Duration::from_secs(600) {
                tokio::time::sleep(Duration::from_secs(1)).await;
                if let Ok(status) = telegram_remote::daemon_status().await {
                    if status["linked"].as_bool() == Some(true)
                        && status["generation"].as_str()
                            == Some(expected_generation.to_string().as_str())
                    {
                        let username = status["username"]
                            .as_str()
                            .unwrap_or(telegram_remote::DEFAULT_HOSTED_BOT_USERNAME);
                        println!(
                            "Linked to @{username}. Use /sessions in Telegram to pick a Rayu session."
                        );
                        return Ok(());
                    }
                    if status["expired"].as_bool() == Some(true) {
                        bail!(
                            "Telegram pairing expired. Run rayu telegram link again to generate a fresh QR."
                        );
                    }
                    if status["active_account"].as_bool() == Some(false) {
                        bail!("Telegram pairing stopped because the Rayu account signed out.");
                    }
                    if status["bridge_running"].as_bool() == Some(false) {
                        bridge_inactive_streak = bridge_inactive_streak.saturating_add(1);
                        ensure!(
                            bridge_inactive_streak < 5,
                            "Telegram polling bridge became inactive on the daemon. Restart the daemon and retry rayu telegram link."
                        );
                    } else {
                        bridge_inactive_streak = 0;
                    }
                    if let Some(err) = status["last_error"]
                        .as_str()
                        .or_else(|| status["bridge_warning"].as_str())
                        .filter(|s| !s.trim().is_empty())
                        && last_reported_error.as_deref() != Some(err)
                    {
                        eprintln!("Note: {err}");
                        last_reported_error = Some(err.to_owned());
                    }
                }
                let Some(current) = telegram_remote::load()? else {
                    consecutive_misses = consecutive_misses.saturating_add(1);
                    ensure!(consecutive_misses < 4, "Telegram setup was disconnected");
                    continue;
                };
                consecutive_misses = 0;
                ensure!(
                    current.generation == expected_generation,
                    "Telegram setup was replaced"
                );
                ensure!(
                    current.active_account(),
                    "Telegram pairing stopped because the Rayu account signed out."
                );
                if current.expired() {
                    bail!(
                        "Telegram pairing expired. Run rayu telegram link again to generate a fresh QR."
                    );
                }
                if current.owner.is_some() {
                    println!(
                        "Linked to @{}. Use /sessions in Telegram to pick a Rayu session.",
                        current.username
                    );
                    return Ok(());
                }
            }
            bail!("Telegram pairing expired. Run rayu telegram link again to generate a fresh QR.");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::args::{Args, Command};
    use clap::Parser;

    #[test]
    fn cli_parses_telegram_sync_and_link_subcommands() {
        let handle = std::thread::Builder::new()
            .stack_size(8 * 1024 * 1024)
            .spawn(|| {
                let sync = Args::try_parse_from(["rayu", "telegram", "sync"]).expect("parse sync");
                assert!(matches!(
                    sync.command,
                    Some(Command::Telegram {
                        action: TelegramCommand::Sync
                    })
                ));

                let link = Args::try_parse_from(["rayu", "telegram", "link", "--replace-existing"])
                    .expect("parse link");
                assert!(matches!(
                    link.command,
                    Some(Command::Telegram {
                        action: TelegramCommand::Link {
                            botfather: false,
                            replace_existing: true,
                        }
                    })
                ));
            })
            .expect("spawn parser thread");
        handle.join().expect("parser thread succeeded");
    }
}
