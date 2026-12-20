use std::time::{Duration, Instant};

use super::{App, DisplayMessage};
use crate::telegram_remote;
use crate::tui::ui::telegram_pairing_message;

pub(super) enum Completion {
    Pairing {
        generation: String,
        url: String,
    },
    Connected {
        username: String,
        selected_session: Option<String>,
    },
    Status {
        text: String,
        rearm_pairing: Option<(String, String)>,
    },
    Disconnected,
    Pinged {
        username: String,
        chat_id: i64,
    },
}

pub(super) struct PairingWatch {
    generation: String,
    next_check: Instant,
    consecutive_misses: u8,
    last_error: Option<String>,
    pending_probe: Option<tokio::sync::oneshot::Receiver<anyhow::Result<serde_json::Value>>>,
}

impl PairingWatch {
    fn new(generation: String) -> Self {
        Self {
            generation,
            next_check: Instant::now(),
            consecutive_misses: 0,
            last_error: None,
            pending_probe: None,
        }
    }
}

pub(super) fn handle(app: &mut App, input: &str) -> bool {
    let Some(command) = input.split_whitespace().next() else {
        return false;
    };
    let input = match command {
        "/telegram-bot" => input,
        "/disconnect-telegram" => "/telegram-bot disconnect",
        "/telegram-remote-uninstall" => {
            let setting = match input.split_whitespace().nth(1) {
                Some("on") => telegram_remote::uninstall::set_enabled(true),
                Some("off") => telegram_remote::uninstall::set_enabled(false),
                None | Some("status") => Ok(()),
                _ => {
                    app.push_display_message(DisplayMessage::system(
                        "Use /telegram-remote-uninstall [on|off|status].",
                    ));
                    return true;
                }
            };
            let message = match setting {
                Ok(()) => DisplayMessage::system(if telegram_remote::uninstall::enabled() {
                    "Telegram remote uninstall is enabled."
                } else {
                    "Telegram remote uninstall is disabled."
                }),
                Err(error) => DisplayMessage::error(error.to_string()),
            };
            app.push_display_message(message);
            return true;
        }
        _ => return false,
    };

    let input = input.trim();
    let status = match input {
        "/telegram-bot" => match telegram_remote::load() {
            Ok(Some(link)) if link.expired() => {
                // Adopt-first: if Telegram already completed while local pairing
                // expired, daemon_link_hosted(false) adopts it; otherwise it
                // creates a fresh pairing QR.
                return start_operation(app, link_hosted(false), "Connecting Telegram");
            }
            Ok(Some(_)) => {
                return start_operation(
                    app,
                    inspect_status(false, true),
                    "Checking Telegram status",
                );
            }
            Ok(None) => {
                return start_operation(app, link_hosted(false), "Starting Telegram pairing");
            }
            Err(error) => format!("Could not read Telegram settings: {error}"),
        },
        "/telegram-bot status" => match telegram_remote::load() {
            Ok(None)
                if !crate::server::socket_path().exists()
                    && !crate::rayu::product_search_order(None)
                        .into_iter()
                        .any(crate::rayu::has_usable_session_for) =>
            {
                "Telegram is disconnected. Use /telegram-bot to pair the hosted Rayu bot.".into()
            }
            Ok(_) => {
                return start_operation(
                    app,
                    inspect_status(false, false),
                    "Checking Telegram status",
                );
            }
            Err(error) => format!("Could not read Telegram settings: {error}"),
        },
        "/telegram-bot sync" => {
            return start_operation(app, inspect_status(true, true), "Syncing Telegram status");
        }
        "/telegram-bot link" => {
            return start_operation(app, link_hosted(false), "Starting Telegram pairing");
        }
        "/telegram-bot link --replace"
        | "/telegram-bot link --replace-existing"
        | "/telegram-bot replace" => {
            return start_operation(app, link_hosted(true), "Replacing Telegram pairing");
        }
        "/telegram-bot disconnect" => {
            return start_operation(app, disconnect_link(false), "Disconnecting Telegram");
        }
        "/telegram-bot disconnect --local-only" | "/telegram-bot disconnect local" => {
            return start_operation(
                app,
                disconnect_link(true),
                "Clearing local Telegram link",
            );
        }
        "/telegram-bot ping" => {
            return start_operation(app, ping_link(), "Sending Telegram ping");
        }
        _ => "Use /telegram-bot [link [--replace]|status|sync|ping|disconnect [--local-only]]. For BotFather tokens run rayu telegram link --botfather.".into(),
    };
    app.push_display_message(DisplayMessage::system(status));
    true
}

fn start_operation(
    app: &mut App,
    operation: impl Future<Output = anyhow::Result<Completion>> + Send + 'static,
    notice: &str,
) -> bool {
    if app.pending_telegram.is_some() {
        app.set_status_notice("A Telegram operation is already running");
        return true;
    }
    let (send, receiver) = tokio::sync::oneshot::channel();
    app.pending_telegram = Some(receiver);
    tokio::spawn(async move {
        if send.send(operation.await).is_err() {
            crate::logging::debug("Telegram TUI operation receiver dropped before completion");
        }
    });
    app.set_status_notice(notice);
    true
}

async fn link_hosted(replace_existing: bool) -> anyhow::Result<Completion> {
    telegram_remote::ensure_daemon().await?;
    let paired = telegram_remote::daemon_link_hosted(replace_existing).await?;
    if paired.linked {
        let selected_session = match telegram_remote::load() {
            Ok(Some(link)) => link.selected,
            Ok(None) | Err(_) => None,
        };
        return Ok(Completion::Connected {
            username: paired.username,
            selected_session,
        });
    }
    let url = paired
        .url
        .ok_or_else(|| anyhow::anyhow!("Missing pairing URL in Telegram pairing response"))?;
    Ok(Completion::Pairing {
        generation: paired.generation.to_string(),
        url,
    })
}

async fn inspect_status(force_sync: bool, show_qr_if_pending: bool) -> anyhow::Result<Completion> {
    let daemon_res = if force_sync {
        telegram_remote::daemon_sync().await
    } else {
        telegram_remote::daemon_status().await
    };
    if let Ok(status) = daemon_res {
        return Ok(completion_from_daemon_status(&status, show_qr_if_pending));
    }

    // Daemon unreachable: fall back to direct backend reconciliation (on sync)
    // and local settings so TUI remains informative even in `--local` mode.
    let mut sync_error: Option<String> = None;
    let link = if force_sync {
        let outcome = telegram_remote::reconcile_hosted_link(None).await?;
        sync_error = outcome.error;
        outcome.link
    } else {
        telegram_remote::load()?
    };

    match link {
        Some(link) => {
            let rearm_pairing = if show_qr_if_pending && link.owner.is_none() && !link.expired() {
                link.pairing_url
                    .as_ref()
                    .map(|url| (link.generation.to_string(), url.clone()))
            } else {
                None
            };
            let mut lines = vec![format!("{} · @{}", link.status(), link.username)];
            if let Some(selected) = link.selected.as_deref() {
                lines.push(format!("Driving session: {selected}"));
            }
            lines.push("Daemon offline".into());
            if let Some(err) = sync_error {
                lines.push(format!("Sync error: {err}"));
            }
            lines.push("Use /telegram-bot disconnect to disconnect this host.".into());
            Ok(Completion::Status {
                text: lines.join("\n"),
                rearm_pairing,
            })
        }
        None => {
            let mut text =
                "Telegram is disconnected. Use /telegram-bot to pair the hosted Rayu bot."
                    .to_string();
            if let Some(err) = sync_error {
                text.push_str(&format!("\nSync error: {err}"));
            }
            Ok(Completion::Status {
                text,
                rearm_pairing: None,
            })
        }
    }
}

fn completion_from_daemon_status(
    status: &serde_json::Value,
    show_qr_if_pending: bool,
) -> Completion {
    let configured = status["configured"].as_bool().unwrap_or(false);
    let linked = status["linked"].as_bool().unwrap_or(false);
    let expired = status["expired"].as_bool().unwrap_or(false);
    let username = status["username"]
        .as_str()
        .unwrap_or(telegram_remote::DEFAULT_HOSTED_BOT_USERNAME);
    let selected = status["selected_session"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .map(ToOwned::to_owned);
    let changed = status["changed"].as_bool().unwrap_or(false);

    if linked && changed {
        return Completion::Connected {
            username: username.to_owned(),
            selected_session: selected,
        };
    }

    if !configured {
        let mut lines =
            vec!["Telegram is disconnected. Use /telegram-bot to pair the hosted Rayu bot.".into()];
        if let Some(err) = status["last_error"]
            .as_str()
            .or_else(|| status["bridge_warning"].as_str())
            .filter(|s| !s.trim().is_empty())
        {
            lines.push(format!("Note: {err}"));
        }
        return Completion::Status {
            text: lines.join("\n"),
            rearm_pairing: None,
        };
    }

    let label = status["status"].as_str().unwrap_or("Disconnected");
    let mut lines = vec![format!("{label} · @{username}")];
    if let Some(sel) = selected.as_deref() {
        lines.push(format!("Driving session: {sel}"));
    }
    if status["bridge_running"].as_bool() == Some(false) && !expired {
        lines.push("Bridge: inactive".into());
    }
    if let Some(warning) = status["bridge_warning"]
        .as_str()
        .or_else(|| status["last_error"].as_str())
        .filter(|s| !s.trim().is_empty())
    {
        lines.push(format!("Note: {warning}"));
    }
    lines.push("Use /telegram-bot sync to refresh or /telegram-bot disconnect to unlink.".into());

    let rearm_pairing = if show_qr_if_pending && !linked && !expired {
        status["generation"]
            .as_str()
            .filter(|raw| !raw.trim().is_empty())
            .map(ToOwned::to_owned)
            .zip(
                status["pairing_url"]
                    .as_str()
                    .filter(|u| !u.is_empty())
                    .map(ToOwned::to_owned),
            )
    } else {
        None
    };

    Completion::Status {
        text: lines.join("\n"),
        rearm_pairing,
    }
}

async fn disconnect_link(local_only: bool) -> anyhow::Result<Completion> {
    if telegram_remote::daemon_disconnect(local_only).await.is_ok() {
        return Ok(Completion::Disconnected);
    }
    if let Some(link) = telegram_remote::load()? {
        if local_only {
            telegram_remote::disconnect_local(&link)?;
        } else {
            telegram_remote::disconnect(&link).await?;
        }
    }
    Ok(Completion::Disconnected)
}

async fn ping_link() -> anyhow::Result<Completion> {
    let (username, chat_id, _) = match telegram_remote::daemon_ping().await {
        Ok(res) => res,
        Err(_) => telegram_remote::send_ping().await?,
    };
    Ok(Completion::Pinged { username, chat_id })
}

fn maybe_auto_select_current_session(app: &App, selected_session: Option<&str>) {
    if selected_session.is_some() {
        return;
    }
    let session_id = app
        .remote_session_id
        .as_deref()
        .unwrap_or(app.session.id.as_str())
        .trim()
        .to_owned();
    if !crate::telegram::remote::is_valid_session_id(&session_id)
        || crate::storage::session_is_internal(&session_id)
    {
        return;
    }
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        handle.spawn(async move {
            if let Err(daemon_err) = telegram_remote::daemon_select_session(&session_id).await
                && let Err(local_err) = telegram_remote::select_session(&session_id)
            {
                crate::logging::debug(&format!(
                    "Telegram auto-select session `{session_id}` skipped (daemon: {daemon_err}; local: {local_err})"
                ));
            }
        });
    }
}

pub(super) fn poll(app: &mut App) -> bool {
    poll_operation(app) | poll_pairing(app)
}

fn poll_operation(app: &mut App) -> bool {
    let Some(receiver) = app.pending_telegram.as_mut() else {
        return false;
    };
    let result = receiver.try_recv();
    let mut extra_message: Option<DisplayMessage> = None;
    let message = match result {
        Ok(Ok(Completion::Pairing { generation, url })) => {
            app.telegram_pairing = Some(PairingWatch::new(generation));
            telegram_pairing_message(url)
        }
        Ok(Ok(Completion::Connected {
            username,
            selected_session,
        })) => {
            app.telegram_pairing = None;
            maybe_auto_select_current_session(app, selected_session.as_deref());
            DisplayMessage::system(format!("Telegram connected · @{username}"))
        }
        Ok(Ok(Completion::Status {
            text,
            rearm_pairing,
        })) => {
            if let Some((generation, url)) = rearm_pairing {
                app.telegram_pairing = Some(PairingWatch::new(generation));
                extra_message = Some(telegram_pairing_message(url));
            }
            DisplayMessage::system(text)
        }
        Ok(Ok(Completion::Disconnected)) => {
            app.telegram_pairing = None;
            DisplayMessage::system("Telegram disconnected on this host.")
        }
        Ok(Ok(Completion::Pinged { username, chat_id })) => DisplayMessage::system(format!(
            "Sent Telegram ping to @{username} (chat {chat_id})."
        )),
        Ok(Err(error)) => DisplayMessage::error(error.to_string()),
        Err(tokio::sync::oneshot::error::TryRecvError::Empty) => return false,
        Err(tokio::sync::oneshot::error::TryRecvError::Closed) => {
            DisplayMessage::error("Telegram operation was interrupted.")
        }
    };
    app.pending_telegram = None;
    app.push_display_message(message);
    if let Some(qr_message) = extra_message {
        app.push_display_message(qr_message);
    }
    app.request_full_repaint();
    true
}

fn poll_pairing(app: &mut App) -> bool {
    let Some(watch) = app.telegram_pairing.as_mut() else {
        return false;
    };

    if let Some(probe) = watch.pending_probe.as_mut() {
        match probe.try_recv() {
            Ok(Ok(status)) => {
                watch.pending_probe = None;
                let linked = status["linked"].as_bool().unwrap_or(false);
                let expired = status["expired"].as_bool().unwrap_or(false);
                let active_account = status["active_account"].as_bool().unwrap_or(true);
                let same_gen = status["generation"]
                    .as_str()
                    .filter(|raw| !raw.trim().is_empty())
                    .is_none_or(|id| id == watch.generation);

                if linked {
                    let username = status["username"]
                        .as_str()
                        .unwrap_or(telegram_remote::DEFAULT_HOSTED_BOT_USERNAME)
                        .to_owned();
                    let selected = status["selected_session"]
                        .as_str()
                        .filter(|s| !s.trim().is_empty())
                        .map(ToOwned::to_owned);
                    app.telegram_pairing = None;
                    maybe_auto_select_current_session(app, selected.as_deref());
                    app.push_display_message(DisplayMessage::system(format!(
                        "Telegram connected · @{username}"
                    )));
                    app.request_full_repaint();
                    return true;
                }
                if same_gen && expired {
                    app.telegram_pairing = None;
                    app.push_display_message(DisplayMessage::system(
                        "Telegram pairing expired. Run /telegram-bot to generate a new pairing QR.",
                    ));
                    app.request_full_repaint();
                    return true;
                }
                if same_gen && !active_account {
                    app.telegram_pairing = None;
                    app.push_display_message(DisplayMessage::system(
                        "Telegram pairing stopped because the Rayu account signed out.",
                    ));
                    app.request_full_repaint();
                    return true;
                }
                if let Some(err) = status["last_error"]
                    .as_str()
                    .or_else(|| status["bridge_warning"].as_str())
                    .filter(|s| !s.trim().is_empty())
                    && watch.last_error.as_deref() != Some(err)
                {
                    let err_owned = err.to_owned();
                    watch.last_error = Some(err_owned.clone());
                    app.push_display_message(DisplayMessage::system(format!(
                        "Telegram pairing: {err_owned}"
                    )));
                    app.request_full_repaint();
                    return true;
                }
            }
            Ok(Err(_)) | Err(tokio::sync::oneshot::error::TryRecvError::Closed) => {
                watch.pending_probe = None;
            }
            Err(tokio::sync::oneshot::error::TryRecvError::Empty) => {}
        }
    }

    let now = Instant::now();
    if now < watch.next_check {
        return false;
    }
    watch.next_check = now + Duration::from_millis(1500);

    let Ok(loaded) = telegram_remote::load() else {
        return false;
    };
    let Some(link) = loaded.filter(|link| link.generation.to_string() == watch.generation) else {
        // Tolerate brief transient missing-file windows (e.g. concurrent atomic
        // replacement on Windows) before clearing the active pairing watcher.
        watch.consecutive_misses = watch.consecutive_misses.saturating_add(1);
        if watch.consecutive_misses >= 3 {
            app.telegram_pairing = None;
        }
        return false;
    };
    watch.consecutive_misses = 0;

    match link.status() {
        "Linked" => {
            let username = link.username;
            let selected = link.selected;
            app.telegram_pairing = None;
            maybe_auto_select_current_session(app, selected.as_deref());
            app.push_display_message(DisplayMessage::system(format!(
                "Telegram connected · @{username}"
            )));
            app.request_full_repaint();
            true
        }
        "Pairing expired" => {
            app.telegram_pairing = None;
            app.push_display_message(DisplayMessage::system(
                "Telegram pairing expired. Run /telegram-bot to generate a new pairing QR.",
            ));
            app.request_full_repaint();
            true
        }
        "Rayu account signed out" => {
            app.telegram_pairing = None;
            app.push_display_message(DisplayMessage::system(
                "Telegram pairing stopped because the Rayu account signed out.",
            ));
            app.request_full_repaint();
            true
        }
        _ => {
            if watch.pending_probe.is_none()
                && let Ok(handle) = tokio::runtime::Handle::try_current()
            {
                let (tx, rx) = tokio::sync::oneshot::channel();
                watch.pending_probe = Some(rx);
                handle.spawn(async move {
                    if tx.send(telegram_remote::daemon_status().await).is_err() {
                        crate::logging::debug("Telegram pairing probe receiver dropped");
                    }
                });
            }
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::app::{commands_dispatch::dispatch_local_command, tests::create_test_app};

    #[test]
    fn telegram_command_starts_pairing_while_status_only_reports() -> anyhow::Result<()> {
        let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new()?;
        let prev_socket = std::env::var_os("RAYU_SOCKET");
        crate::env::set_var("RAYU_SOCKET", "/tmp/rayu-nonexistent-telegram-test.sock");
        let mut app = create_test_app();
        // Queue the pairing task without polling it or making network calls.
        let runtime = tokio::runtime::Builder::new_current_thread().build()?;
        let _runtime = runtime.enter();

        assert!(dispatch_local_command(&mut app, "/telegram-bot status"));
        assert!(app.pending_telegram.is_none());
        assert!(
            app.display_messages
                .last()
                .unwrap()
                .content
                .starts_with("Telegram is disconnected.")
        );

        assert!(dispatch_local_command(&mut app, "/telegram-bot"));
        assert!(app.pending_telegram.is_some());

        match prev_socket {
            Some(v) => crate::env::set_var("RAYU_SOCKET", v),
            None => crate::env::remove_var("RAYU_SOCKET"),
        }
        Ok(())
    }

    #[test]
    fn telegram_pairing_confirms_the_same_generation_once() -> anyhow::Result<()> {
        let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new()?;
        let mut app = create_test_app();
        let mut link = telegram_remote::Link::new(
            "fixture_bot".into(),
            crate::telegram::remote::Mode::BotFather {
                bot_id: 42,
                token: "fixture".into(),
            },
        );
        assert!(telegram_remote::replace(None, Some(&link))?);
        let (sender, receiver) = tokio::sync::oneshot::channel();
        app.pending_telegram = Some(receiver);
        assert!(
            sender
                .send(Ok(Completion::Pairing {
                    generation: link.generation.to_string(),
                    url: "https://t.me/fixture_bot?start=fixture_code".into(),
                }))
                .is_ok()
        );
        assert!(poll(&mut app));
        assert!(app.telegram_pairing.is_some());
        assert!(app.force_full_repaint);
        assert_eq!(
            app.display_messages.last().unwrap().title.as_deref(),
            Some("Telegram pairing")
        );

        app.force_full_repaint = false;
        link.owner = Some(7);
        assert!(telegram_remote::replace(
            Some(link.generation),
            Some(&link)
        )?);
        app.telegram_pairing.as_mut().unwrap().next_check = Instant::now();
        assert!(poll(&mut app));
        assert!(app.force_full_repaint);
        assert_eq!(
            app.display_messages.last().unwrap().content,
            "Telegram connected · @fixture_bot"
        );
        assert!(!poll(&mut app));
        Ok(())
    }

    #[test]
    fn expired_pairing_starts_fresh_pairing_directly_from_telegram_bot() -> anyhow::Result<()> {
        let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new()?;
        let mut app = create_test_app();
        let runtime = tokio::runtime::Builder::new_current_thread().build()?;
        let _runtime = runtime.enter();

        let mut expired = telegram_remote::Link::new(
            "rayu_clawbot".into(),
            crate::telegram::remote::Mode::BotFather {
                bot_id: 42,
                token: "fixture".into(),
            },
        );
        expired.pending_until = Some(1);
        assert!(telegram_remote::replace(None, Some(&expired))?);

        assert!(dispatch_local_command(&mut app, "/telegram-bot"));
        assert!(
            app.pending_telegram.is_some(),
            "expired unlinked pairing should directly start a fresh pairing"
        );
        Ok(())
    }

    #[test]
    fn poll_pairing_tolerates_transient_missing_file_before_clearing() -> anyhow::Result<()> {
        let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new()?;
        let mut app = create_test_app();
        let mut link = telegram_remote::Link::new(
            "fixture_bot".into(),
            crate::telegram::remote::Mode::BotFather {
                bot_id: 42,
                token: "fixture".into(),
            },
        );
        assert!(telegram_remote::replace(None, Some(&link))?);
        app.telegram_pairing = Some(PairingWatch::new(link.generation.to_string()));

        // Simulate a brief transient missing-file read (e.g. concurrent write).
        assert!(telegram_remote::replace(Some(link.generation), None)?);
        assert!(!poll(&mut app));
        assert!(
            app.telegram_pairing.is_some(),
            "single transient miss must not drop the pairing watch"
        );

        // File reappears with owner set -> notifies linked!
        link.owner = Some(99);
        assert!(telegram_remote::replace(None, Some(&link))?);
        app.telegram_pairing.as_mut().unwrap().next_check = Instant::now();
        assert!(poll(&mut app));
        assert_eq!(
            app.display_messages.last().unwrap().content,
            "Telegram connected · @fixture_bot"
        );
        assert!(app.telegram_pairing.is_none());
        Ok(())
    }

    #[test]
    fn telegram_pairing_active_prevents_deep_idle_redraw_stall() {
        let mut app = create_test_app();
        app.push_display_message(DisplayMessage::user("hello"));
        // Simulate a dormant session whose last activity/interaction was minutes ago.
        let dormant = Instant::now() - crate::tui::REDRAW_DEEP_IDLE_AFTER - Duration::from_secs(60);
        app.last_stream_activity = Some(dormant);
        app.last_user_interaction = Some(dormant);
        app.client_focused = true;

        let policy = crate::perf::TuiPerfPolicy {
            tier: crate::perf::PerformanceTier::Full,
            enable_decorative_animations: true,
            animation_fps: 60,
            redraw_fps: 60,
            ..crate::perf::tui_policy()
        };

        assert_eq!(
            crate::tui::redraw_interval_with_policy(&app, &policy),
            crate::tui::REDRAW_DEEP_IDLE,
            "dormant idle session without pairing should use deep idle cadence"
        );

        app.telegram_pairing = Some(PairingWatch::new("gen-12345".into()));
        assert_eq!(
            crate::tui::redraw_interval_with_policy(&app, &policy),
            crate::tui::REDRAW_IDLE,
            "active telegram pairing must stay on responsive REDRAW_IDLE cadence"
        );

        app.client_focused = false;
        assert_eq!(
            crate::tui::redraw_interval_with_policy(&app, &policy),
            crate::tui::REDRAW_PASSIVE_LIVENESS,
            "active telegram pairing must stay responsive at passive-liveness cadence (not deep-idle 5s) while user switches to Telegram app"
        );
    }

    #[test]
    fn poll_operation_connected_and_rearmed_status_update_ui_immediately() {
        let mut app = create_test_app();
        let (tx, rx) = tokio::sync::oneshot::channel();
        app.pending_telegram = Some(rx);
        assert!(
            tx.send(Ok(Completion::Connected {
                username: "rayu_clawbot".into(),
                selected_session: Some("ses_existing".into()),
            }))
            .is_ok()
        );

        assert!(poll(&mut app));
        assert!(app.telegram_pairing.is_none());
        assert!(app.force_full_repaint);
        assert_eq!(
            app.display_messages.last().unwrap().content,
            "Telegram connected · @rayu_clawbot"
        );

        // Status returning a pending pairing re-arms the watcher and re-renders the QR card.
        app.force_full_repaint = false;
        let (tx2, rx2) = tokio::sync::oneshot::channel();
        app.pending_telegram = Some(rx2);
        assert!(
            tx2.send(Ok(Completion::Status {
                text: "Waiting for pairing · @rayu_clawbot".into(),
                rearm_pairing: Some((
                    "gen-999".into(),
                    "https://t.me/rayu_clawbot?start=code999".into(),
                )),
            }))
            .is_ok()
        );

        assert!(poll(&mut app));
        assert!(app.telegram_pairing.is_some());
        assert!(app.force_full_repaint);
        assert_eq!(
            app.display_messages.last().unwrap().title.as_deref(),
            Some("Telegram pairing")
        );
    }

    #[test]
    fn poll_pairing_surfaces_daemon_error_once_and_completes_on_linked_probe() {
        let mut app = create_test_app();
        let mut watch = PairingWatch::new("gen-42".into());
        watch.next_check = Instant::now() + Duration::from_secs(60);

        let (tx_err, rx_err) = tokio::sync::oneshot::channel();
        tx_err
            .send(Ok(serde_json::json!({
                "linked": false,
                "expired": false,
                "active_account": true,
                "last_error": "Telegram hosted link check paused: timeout"
            })))
            .unwrap();
        watch.pending_probe = Some(rx_err);
        app.telegram_pairing = Some(watch);

        assert!(poll(&mut app));
        assert!(
            app.display_messages
                .last()
                .unwrap()
                .content
                .contains("timeout")
        );

        // Same error again must be deduplicated (no spam).
        let (tx_dup, rx_dup) = tokio::sync::oneshot::channel();
        tx_dup
            .send(Ok(serde_json::json!({
                "linked": false,
                "expired": false,
                "active_account": true,
                "last_error": "Telegram hosted link check paused: timeout"
            })))
            .unwrap();
        app.telegram_pairing.as_mut().unwrap().pending_probe = Some(rx_dup);
        assert!(!poll(&mut app));

        // Linked response completes pairing and triggers full repaint.
        app.force_full_repaint = false;
        let (tx_ok, rx_ok) = tokio::sync::oneshot::channel();
        tx_ok
            .send(Ok(serde_json::json!({
                "linked": true,
                "username": "rayu_clawbot",
                "selected_session": "ses_active"
            })))
            .unwrap();
        app.telegram_pairing.as_mut().unwrap().pending_probe = Some(rx_ok);
        assert!(poll(&mut app));
        assert!(app.telegram_pairing.is_none());
        assert!(app.force_full_repaint);
        assert_eq!(
            app.display_messages.last().unwrap().content,
            "Telegram connected · @rayu_clawbot"
        );
    }
}
