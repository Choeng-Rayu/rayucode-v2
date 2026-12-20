//! Runs one interactive Telegram poller for the profile's shared daemon.

mod question;
mod turn;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

static BRIDGE_TASK_SPAWNED: AtomicBool = AtomicBool::new(false);
static BRIDGE_POLLING_ACTIVE: AtomicBool = AtomicBool::new(false);
static BRIDGE_WAKE: LazyLock<tokio::sync::Notify> = LazyLock::new(tokio::sync::Notify::new);
static BRIDGE_LAST_ERROR: LazyLock<Mutex<Option<String>>> = LazyLock::new(|| Mutex::new(None));

pub(super) fn mark_bridge_spawned() {
    BRIDGE_TASK_SPAWNED.store(true, Ordering::Relaxed);
}

pub(super) fn clear_bridge_spawned() {
    BRIDGE_TASK_SPAWNED.store(false, Ordering::Relaxed);
    BRIDGE_POLLING_ACTIVE.store(false, Ordering::Relaxed);
}

pub(super) fn notify_bridge() {
    BRIDGE_WAKE.notify_one();
}

pub(super) fn set_last_error(error: Option<String>) {
    if let Ok(mut guard) = BRIDGE_LAST_ERROR.lock() {
        *guard = error;
    }
}

pub(super) fn last_error() -> Option<String> {
    BRIDGE_LAST_ERROR
        .lock()
        .ok()
        .and_then(|guard| guard.clone())
}

struct BridgeTaskGuard;

impl Drop for BridgeTaskGuard {
    fn drop(&mut self) {
        clear_bridge_spawned();
    }
}

use anyhow::{Result, ensure};
use rayucode_base::telegram::remote::{Callback, Delivery, Message, Mode, PollFailure, Transport};
use serde_json::json;
use tokio::sync::{RwLock, mpsc};
use tokio::task::JoinSet;

use super::{ClientConnectionInfo, SessionAgents, SwarmMember};
use crate::safety::telegram as permissions;
use crate::telegram_remote::{self, Cursor, Link};
use turn::Control;

const HELP: &str = "/sessions — choose a session\n/status — show the selected session\n/model — choose a model\n/provider — inspect providers\n/connect — set up a provider on the host\n/interrupt — cancel the current turn\n/disconnect — unlink Telegram from this host";
const INBOUND_WAIT: Duration = Duration::from_secs(2);

pub(super) async fn run(
    socket: PathBuf,
    sessions: SessionAgents,
    client_connections: Arc<RwLock<HashMap<String, ClientConnectionInfo>>>,
    swarm_members: Arc<RwLock<HashMap<String, SwarmMember>>>,
    server_name: String,
) {
    let _guard = BridgeTaskGuard;
    mark_bridge_spawned();
    crate::logging::info("Telegram remote bridge started");
    let mut last_skip_reason: Option<&'static str> = None;
    loop {
        let outcome = async {
            let Some(link) = telegram_remote::load()? else {
                BRIDGE_POLLING_ACTIVE.store(false, Ordering::Relaxed);
                set_last_error(None);
                last_skip_reason = None;
                return Ok(());
            };
            if link.expired() {
                BRIDGE_POLLING_ACTIVE.store(false, Ordering::Relaxed);
                if last_skip_reason != Some("expired") {
                    crate::logging::info(
                        "Telegram remote bridge idle: pending pairing expired",
                    );
                    last_skip_reason = Some("expired");
                }
                return Ok(());
            }
            if !link.active_account() {
                // Never hold `telegram-remote.poll.lock` when this daemon
                // cannot authenticate for the active link, so a signed-in
                // product daemon can take leadership promptly.
                BRIDGE_POLLING_ACTIVE.store(false, Ordering::Relaxed);
                if last_skip_reason != Some("inactive_account") {
                    crate::logging::info(
                        "Telegram remote bridge idle: linked Rayu account is not signed in",
                    );
                    last_skip_reason = Some("inactive_account");
                }
                return Ok(());
            }
            let Some(_leader) = telegram_remote::claim_polling()? else {
                BRIDGE_POLLING_ACTIVE.store(false, Ordering::Relaxed);
                if last_skip_reason != Some("lock_held") {
                    crate::logging::info(
                        "Telegram remote bridge standby: another daemon holds telegram-remote.poll.lock",
                    );
                    last_skip_reason = Some("lock_held");
                }
                return Ok(());
            };
            last_skip_reason = None;
            BRIDGE_POLLING_ACTIVE.store(true, Ordering::Relaxed);
            let res = Bridge::run(
                socket.clone(),
                sessions.clone(),
                client_connections.clone(),
                swarm_members.clone(),
                link,
                server_name.clone(),
            )
            .await;
            BRIDGE_POLLING_ACTIVE.store(false, Ordering::Relaxed);
            res
        }
        .await;
        if let Err(error) = outcome {
            let msg = format!("{error}");
            set_last_error(Some(msg.clone()));
            crate::logging::warn(&format!("Telegram remote: {msg}"));
        }
        tokio::select! {
            _ = tokio::time::sleep(INBOUND_WAIT) => {}
            _ = BRIDGE_WAKE.notified() => {}
        }
    }
}

/// True when the Telegram polling bridge is spawned on this daemon process,
/// actively polling in this process, or actively polling in another daemon
/// sharing the same `RAYU_HOME` (advisory `telegram-remote.poll.lock` held).
pub(super) fn is_polling_active_or_spawned() -> bool {
    if BRIDGE_TASK_SPAWNED.load(Ordering::Relaxed) || BRIDGE_POLLING_ACTIVE.load(Ordering::Relaxed)
    {
        return true;
    }
    matches!(telegram_remote::claim_polling(), Ok(None))
}

struct Bridge {
    socket: PathBuf,
    server_name: String,
    sessions: SessionAgents,
    client_connections: Arc<RwLock<HashMap<String, ClientConnectionInfo>>>,
    swarm_members: Arc<RwLock<HashMap<String, SwarmMember>>>,
    link: Link,
    transport: Transport,
    outbound: JoinSet<Result<()>>,
    control: Option<mpsc::Sender<Control>>,
    question_events: Option<mpsc::UnboundedReceiver<question::Event>>,
    question: Option<question::Card>,
    shown: HashMap<String, Option<ApprovalCard>>,
    resolved_outcomes: HashMap<String, &'static str>,
    album: Vec<Message>,
    album_at: Option<tokio::time::Instant>,
    cursor: Cursor,
    session_choices: Vec<String>,
    model_choices: Vec<crate::provider::RouteSelection>,
    model_menu: String,
    uninstall: Option<Confirmation>,
}

struct ApprovalCard {
    message_id: i64,
    text: String,
}

impl Bridge {
    async fn run(
        socket: PathBuf,
        sessions: SessionAgents,
        client_connections: Arc<RwLock<HashMap<String, ClientConnectionInfo>>>,
        swarm_members: Arc<RwLock<HashMap<String, SwarmMember>>>,
        mut link: Link,
        server_name: String,
    ) -> Result<()> {
        if link.expired() || !link.active_account() {
            tokio::time::sleep(Duration::from_secs(10)).await;
            return Ok(());
        }
        if let Mode::BotFather { bot_id, .. } = &link.mode {
            telegram_remote::validate_bot(*bot_id)?;
        }
        let transport = Transport::new(link.mode.clone())?;
        if matches!(link.mode, Mode::Hosted { .. }) {
            // Keep holding `poll.lock` (and `BRIDGE_POLLING_ACTIVE = true`)
            // while waiting for the user to scan the QR code and tap Start in
            // Telegram. Dropping the lock every 2s caused `bridge_running` to
            // flap false during QR pairing and let another daemon race for it.
            if link.owner.is_none() {
                crate::logging::info(&format!(
                    "Telegram hosted pairing watch active for @{}",
                    link.username
                ));
            }
            let mut backoff_secs = 2u64;
            loop {
                let Some(latest) = telegram_remote::load()?.filter(|current| {
                    current.generation == link.generation
                        && !current.expired()
                        && current.active_account()
                }) else {
                    return Ok(());
                };
                link = latest;
                match transport.link().await {
                    Ok(remote) => {
                        backoff_secs = 2;
                        set_last_error(None);
                        let owner = remote
                            .chat_id
                            .as_deref()
                            .filter(|_| remote.linked)
                            .and_then(|id| id.parse::<i64>().ok())
                            .filter(|id| *id > 0);
                        match (link.owner, owner) {
                            (None, Some(owner)) => {
                                link.owner = Some(owner);
                                link.clear_pending_pairing();
                                if !telegram_remote::replace(Some(link.generation), Some(&link))? {
                                    return Ok(());
                                }
                                crate::logging::info(&format!(
                                    "Telegram hosted pairing completed for @{} (chat {owner})",
                                    link.username
                                ));
                                let _ = transport
                                    .send(
                                        owner,
                                        "Rayu is linked. Use /sessions to choose a session.",
                                        None,
                                    )
                                    .await;
                                break;
                            }
                            (None, None) => {
                                tokio::select! {
                                    _ = tokio::time::sleep(Duration::from_secs(2)) => {}
                                    _ = BRIDGE_WAKE.notified() => {}
                                }
                            }
                            (Some(local), Some(remote)) if local == remote => break,
                            (Some(_), _) => {
                                crate::logging::info(&format!(
                                    "Telegram hosted link for @{} was disconnected remotely",
                                    link.username
                                ));
                                telegram_remote::replace(Some(link.generation), None)?;
                                return Ok(());
                            }
                        }
                    }
                    Err(error) => {
                        let wait = error
                            .downcast_ref::<PollFailure>()
                            .and_then(|failure| failure.retry_after)
                            .unwrap_or(backoff_secs)
                            .clamp(2, 60);
                        let msg = format!("Telegram hosted link check paused: {error}");
                        set_last_error(Some(msg.clone()));
                        crate::logging::warn(&msg);
                        tokio::select! {
                            _ = tokio::time::sleep(Duration::from_secs(wait)) => {}
                            _ = BRIDGE_WAKE.notified() => {}
                        }
                        backoff_secs = (backoff_secs * 2).min(30);
                    }
                }
            }
        }
        let cursor = Cursor::load(&link)?;
        let mut bridge = Self {
            socket,
            server_name,
            sessions,
            client_connections,
            swarm_members,
            link,
            transport,
            outbound: JoinSet::new(),
            control: None,
            question_events: None,
            question: None,
            shown: HashMap::new(),
            resolved_outcomes: HashMap::new(),
            album: Vec::new(),
            album_at: None,
            cursor,
            session_choices: Vec::new(),
            model_choices: Vec::new(),
            model_menu: String::new(),
            uninstall: None,
        };
        bridge.service().await
    }

    fn sync_link_from_disk(&mut self, generation: uuid::Uuid) -> Result<bool> {
        let Some(latest) = telegram_remote::load()?.filter(|link| {
            link.generation == generation && !link.expired() && link.active_account()
        }) else {
            return Ok(false);
        };
        if self.link.selected != latest.selected {
            self.link.selected = latest.selected;
            self.model_choices.clear();
        }
        Ok(true)
    }

    async fn service(&mut self) -> Result<()> {
        let (updates_tx, mut updates_rx) = mpsc::channel(1);
        let transport = Transport::new(self.link.mode.clone())?;
        let generation = self.link.generation;
        let polling = poll(transport, self.cursor.clone(), updates_tx);
        tokio::pin!(polling);
        let mut clock = tokio::time::interval(Duration::from_millis(400));
        let mut snapshot = tokio::time::interval(Duration::from_secs(55));
        let mut registered = false;
        loop {
            tokio::select! {
                result = &mut polling => return result,
                _ = clock.tick() => {
                    if !self.sync_link_from_disk(generation)? {
                        return Ok(());
                    }
                    if self.album_at.is_some_and(|at| at.elapsed() >= Duration::from_millis(900)) {
                        self.finish_album().await?;
                    }
                    if self.link.owner.is_some() {
                        self.approvals().await?;
                    }
                }
                _ = snapshot.tick(), if matches!(self.link.mode, Mode::Hosted { .. }) => {
                    if let Err(error) = self.snapshot(&mut registered).await {
                        crate::logging::warn(&format!("Telegram Mini App snapshot: {error}"));
                    }
                }
                Some(Batch { linked, updates, cursor, ack }) = updates_rx.recv() => {
                    if !linked || !self.sync_link_from_disk(generation)? {
                        return Ok(());
                    }
                    self.cursor = cursor;
                    for delivery in updates {
                        if !self.sync_link_from_disk(generation)? {
                            return Ok(());
                        }
                        if delivery.id <= self.cursor.after {
                            continue;
                        }
                        self.cursor.advance(delivery.id)?;
                        if let Err(error) = self.dispatch(delivery).await {
                            crate::logging::warn(&format!("Telegram update: {error}"));
                            if let Some(chat) = self.link.owner {
                                let _ = self.transport.send(chat, "Rayu could not handle that request. See the daemon log.", None).await;
                            }
                        }
                    }
                    let _ = ack.send(self.cursor.clone());
                }
                Some(event) = async {
                    match &mut self.question_events {
                        Some(events) => events.recv().await,
                        None => std::future::pending().await,
                    }
                } => {
                    if let Some(chat) = self.link.owner
                        && let Err(error) = self.render_question_event(chat, event).await
                    {
                        crate::logging::warn(&format!("Telegram question card: {error}"));
                    }
                }
                Some(result) = self.outbound.join_next(), if !self.outbound.is_empty() => {
                    self.control = None;
                    // Read any final disposition before clearing the card.
                    if let Some(mut events) = self.question_events.take() {
                        while let Ok(event) = events.try_recv() {
                            if let Some(chat) = self.link.owner {
                                let _ = self.render_question_event(chat, event).await;
                            }
                        }
                    }
                    if let Some(chat) = self.link.owner {
                        self.close_question(chat, rayucode_tool_types::questions::QuestionCloseReason::Cancelled).await;
                    }
                    if let Some(chat) = self.link.owner {
                        match result {
                            Ok(Ok(())) => {}
                            Ok(Err(error)) => {
                                crate::logging::warn(&format!("Telegram turn: {error}"));
                                let detail = turn::sanitize_error_for_telegram(&error.to_string());
                                let _ = self
                                    .transport
                                    .send(chat, &format!("Telegram turn failed: {detail}"), None)
                                    .await;
                            }
                            Err(error) => crate::logging::warn(&format!("Telegram turn task ended: {error}")),
                        }
                    }
                }
            }
        }
    }

    async fn dispatch(&mut self, delivery: Delivery) -> Result<()> {
        let Some(update) = delivery.update else {
            return Ok(());
        };
        if let Some(message) = update.message {
            if let Some(chat) = self.link.owner {
                if message.chat.admits(message.from.as_ref(), chat) {
                    self.handle_message(message).await?;
                }
            } else if message.chat.admits(message.from.as_ref(), message.chat.id)
                && let Some(code) = message.text.as_deref().and_then(parse_pairing_command)
            {
                let chat = message.chat.id;
                if self.link.accepts_code(code) {
                    self.link.owner = Some(chat);
                    self.link.clear_pending_pairing();
                    if telegram_remote::replace(Some(self.link.generation), Some(&self.link))? {
                        self.transport
                            .send(
                                chat,
                                "Rayu is linked. Use /sessions to choose a session.",
                                None,
                            )
                            .await?;
                    } else {
                        self.link.owner = None;
                    }
                } else if self.link.pending.is_some() {
                    let burned = self.link.record_failed_code_attempt();
                    let _ = telegram_remote::replace(Some(self.link.generation), Some(&self.link));
                    if burned {
                        let _ = self
                            .transport
                            .send(
                                chat,
                                "Pairing code invalidated after too many invalid attempts. Generate a new pairing link on the host.",
                                None,
                            )
                            .await;
                    }
                }
            }
        } else if let Some(callback) = update.callback_query
            && let Some(chat) = self.link.owner
            && callback
                .message
                .as_ref()
                .is_some_and(|message| message.chat.admits(Some(&callback.from), chat))
        {
            let _ = self.transport.answer(&callback.id).await;
            self.handle_callback(chat, callback).await?;
        }
        Ok(())
    }

    async fn handle_message(&mut self, message: Message) -> Result<()> {
        let chat = message.chat.id;
        if let Some(text) = message
            .text
            .as_deref()
            .map(str::trim)
            .filter(|text| text.starts_with('/'))
        {
            let (command, arg) = text.split_once(char::is_whitespace).unwrap_or((text, ""));
            let command = command.split('@').next().unwrap_or(command);
            let arg = arg.trim();
            return match command {
                "/uninstall" => self.uninstall(chat, arg).await,
                "/start" | "/link" | "/help" => self.say(chat, HELP).await,
                "/sessions" | "/session" | "/switch" if arg.is_empty() => self.picker(chat).await,
                "/session" | "/switch" => {
                    let id = arg.parse::<usize>().ok()
                        .and_then(|n| n.checked_sub(1))
                        .and_then(|index| self.session_choices.get(index)).cloned();
                    self.select(chat, id.as_deref().unwrap_or(arg)).await
                },
                "/status" => self.status(chat).await,
                "/model" | "/models" if arg.is_empty() => self.models(chat, None).await,
                "/model" => self.model(chat, arg).await,
                "/provider" | "/providers" => self.models(chat, Some(arg)).await,
                "/connect" | "/login" => self.say(chat, "On the linked host, run rayu login and select a provider. Enter credentials in the local prompt. Do not send keys or tokens in Telegram.").await,
                "/stop" | "/disconnect" | "/disconnect-telegram" | "/disconnect_telegram" => {
                    self.outbound.abort_all();
                    self.control = None;
                    self.close_question(chat, rayucode_tool_types::questions::QuestionCloseReason::Cancelled).await;
                    self.say(chat, "Telegram is disconnecting from this Rayu host.").await?;
                    telegram_remote::disconnect(&self.link).await
                }
                "/cancel" | "/interrupt" => self.interrupt(chat).await,
                "/answer" if !arg.is_empty() && self.question_text(chat, arg).await? => Ok(()),
                "/answer" if !arg.is_empty() => self.answer(chat, arg).await,
                "/answer" => self.say(chat, "Usage: /answer followed by your answer.").await,
                _ => self.say(chat, "Unknown command. Use /help to see Telegram controls.").await,
            };
        }
        if let Some(text) = &message.text
            && self.question_text(chat, text).await?
        {
            return Ok(());
        }
        if let Some(group) = &message.media_group_id {
            if self
                .album
                .first()
                .and_then(|message| message.media_group_id.as_ref())
                .is_some_and(|id| id != group)
            {
                self.finish_album().await?;
            }
            if self.album.len() < 10 {
                self.album.push(message);
            }
            self.album_at = Some(tokio::time::Instant::now());
            return Ok(());
        }
        self.start_turn(chat, vec![message]).await
    }

    async fn handle_callback(&mut self, chat: i64, callback: Callback) -> Result<()> {
        let Some(data) = callback.data.as_deref() else {
            return Ok(());
        };
        if data.starts_with("question:") {
            if let Some(card) = &mut self.question
                && callback
                    .message
                    .as_ref()
                    .is_some_and(|message| message.message_id == card.message_id)
            {
                let action = card.callback(data);
                self.question_action(chat, action).await?;
            }
            return Ok(());
        }
        if let Some(session) = data.strip_prefix("session:") {
            return self.select(chat, session).await;
        }
        if let Some(raw_idx) = data.strip_prefix("session_idx:") {
            if let Ok(index) = raw_idx.parse::<usize>()
                && let Some(session) = self.session_choices.get(index).cloned()
            {
                return self.select(chat, &session).await;
            }
            return self
                .say(chat, "That session picker expired. Open /sessions again.")
                .await;
        }
        if let Some(raw) = data.strip_prefix("model:") {
            if let Some((menu, index)) = raw.split_once(':')
                && menu == self.model_menu
                && let Ok(index) = index.parse::<usize>()
                && let Some(route) = self.model_choices.get(index).cloned()
            {
                return self.apply_route(chat, route).await;
            }
            return self
                .say(chat, "That model picker expired. Open /model again.")
                .await;
        }
        if let Some(raw) = data.strip_prefix("provider:") {
            if let Some((menu, index)) = raw.split_once(':')
                && menu == self.model_menu
                && let Ok(index) = index.parse::<usize>()
                && let Some(route) = self.model_choices.get(index).cloned()
            {
                return self.models(chat, Some(&route.provider_label)).await;
            }
            return self
                .say(chat, "That provider picker expired. Open /provider again.")
                .await;
        }
        if let Some((decision, id)) = data.split_once(':')
            && matches!(decision, "allow" | "deny")
            && permissions::manages(id)
        {
            let card = self.shown.get(id).and_then(Option::as_ref);
            if !callback.message.as_ref().is_some_and(|message| {
                card.is_some_and(|card| card.message_id == message.message_id)
            }) {
                return self
                    .say(chat, "This permission request has already closed.")
                    .await;
            }
            let approved = decision == "allow";
            let outcome =
                permissions::decide(id, approved, "telegram", None, Some(self.link.generation));
            if outcome.is_ok() {
                self.resolved_outcomes.insert(
                    id.to_owned(),
                    if approved {
                        "✅ Approved."
                    } else {
                        "❌ Denied."
                    },
                );
            }
            return self
                .say(
                    chat,
                    if outcome.is_ok() {
                        if approved { "Approved." } else { "Denied." }
                    } else {
                        "This permission request has already closed."
                    },
                )
                .await;
        }
        Ok(())
    }

    async fn uninstall(&mut self, chat: i64, argument: &str) -> Result<()> {
        use telegram_remote::uninstall::Plan;

        if !telegram_remote::uninstall::enabled() {
            self.uninstall = None;
            return self.say(chat, "Remote uninstall is disabled. Enable it on the linked host with rayu telegram uninstall enable.").await;
        }
        let device = format!("rayu-{}", self.link.generation.simple());
        if let Some(code) = argument.strip_prefix("confirm ") {
            let Some(pending) = self.uninstall.as_mut() else {
                return self
                    .say(chat, "No uninstall confirmation is pending.")
                    .await;
            };
            if pending.chat != chat || pending.created.elapsed() > Duration::from_secs(90) {
                self.uninstall = None;
                return self.say(chat, "This uninstall confirmation expired.").await;
            }
            if pending.code != code.trim() {
                pending.attempts += 1;
                if pending.attempts >= 3 {
                    self.uninstall = None;
                }
                return self
                    .say(chat, "Incorrect uninstall confirmation code.")
                    .await;
            }
            let Some(pending) = self.uninstall.take() else {
                return Ok(());
            };
            let guard = telegram_remote::file_lock("telegram-remote.uninstall.lock")?;
            guard.try_lock()?;
            if !self.outbound.is_empty()
                || self
                    .sessions
                    .read()
                    .await
                    .keys()
                    .any(|id| crate::turn_cancel_registry::has_active_turn(id))
            {
                return self.say(chat, "An active Rayu turn is still running. Start a new uninstall request when it finishes.").await;
            }
            ensure!(
                telegram_remote::load()?.is_some_and(|link| link.owner == Some(chat)
                    && link.generation == self.link.generation
                    && link.active_account()),
                "Telegram link has closed"
            );
            let Some(_idle) = crate::runtime_activity::global().try_idle() else {
                return self
                    .say(
                        chat,
                        "Rayu became busy. Request a new uninstall confirmation when it is idle.",
                    )
                    .await;
            };
            self.say(chat, "Removing the confirmed Rayu CLI installation. Session data and project files will be kept.").await?;
            pending.plan.execute()?;
            let _ = telegram_remote::uninstall::set_enabled(false);
            let _ = telegram_remote::disconnect(&self.link).await;
            let _ = telegram_remote::replace(Some(self.link.generation), None);
            super::lifecycle::drain_session_saves_before_exit().await;
            let _ = crate::registry::unregister_server(&self.server_name).await;
            crate::storage::unregister_product_socket(std::process::id());
            super::socket::cleanup_socket_pair(&self.socket);
            super::socket::cleanup_held_daemon_lock();
            std::process::exit(0);
        }
        if argument == "cancel" {
            self.uninstall = None;
            return self.say(chat, "Uninstall cancelled.").await;
        }
        if argument != device {
            return self
                .say(
                    chat,
                    &format!("To request uninstall of this host, send /uninstall {device}"),
                )
                .await;
        }
        let plan = match Plan::current() {
            Ok(plan) => plan,
            Err(error) => return self.say(chat, &error.to_string()).await,
        };
        let code = format!("{:08X}", rand::random::<u32>());
        let message = format!(
            "Remove {} Send /uninstall confirm {code} within 90 seconds, or /uninstall cancel.",
            plan.label()
        );
        self.uninstall = Some(Confirmation {
            chat,
            code,
            created: tokio::time::Instant::now(),
            attempts: 0,
            plan,
        });
        self.say(chat, &message).await
    }

    async fn answer(&self, chat: i64, text: &str) -> Result<()> {
        let pending = permissions::pending();
        let mut questions = pending.iter().filter(|entry| {
            entry.generation == self.link.generation
                && entry.request.action == "ask_user"
                && self.shown.contains_key(&entry.request.id)
        });
        let Some(question) = questions.next() else {
            return self.control(chat, Control::Answer(text.into())).await;
        };
        let (id, answer) = if let Some((id, answer)) = text.split_once(' ')
            && permissions::manages(id)
        {
            (id, answer.trim())
        } else if questions.next().is_none() {
            (question.request.id.as_str(), text)
        } else {
            return self.say(chat, "More than one question is pending. Include the question ID from its Telegram message.").await;
        };
        if answer.is_empty()
            || !pending.iter().any(|entry| {
                entry.generation == self.link.generation
                    && entry.request.action == "ask_user"
                    && entry.request.id == id
                    && self.shown.contains_key(id)
            })
        {
            return self
                .say(chat, "That question is closed or the answer is empty.")
                .await;
        }
        let recorded = permissions::decide(
            id,
            true,
            "telegram",
            Some(answer.into()),
            Some(self.link.generation),
        );
        self.say(
            chat,
            if recorded.is_ok() {
                "Answer sent."
            } else {
                "The question has closed."
            },
        )
        .await
    }

    async fn interrupt(&self, chat: i64) -> Result<()> {
        if let Some(send) = &self.control
            && send.try_send(Control::Cancel).is_ok()
        {
            return Ok(());
        }
        let Some(selected) = self.link.selected.as_deref() else {
            return self.say(chat, "No turn is currently running.").await;
        };
        let has_local_turn = crate::turn_cancel_registry::has_active_turn(selected);
        let has_streaming_marker = crate::storage::streaming_session_ids()
            .iter()
            .any(|id| id == selected);
        if !has_local_turn && !has_streaming_marker {
            return self
                .say(chat, "No active turn is running on the selected session.")
                .await;
        }
        match self.resolve_session_socket(selected).await {
            Ok(socket) => match turn::cancel_remote_turn(&socket, selected).await {
                Ok(()) => {
                    self.say(chat, "Interrupt signal sent to the selected session.")
                        .await
                }
                Err(error) => {
                    self.say(
                        chat,
                        &format!(
                            "Could not interrupt the selected session: {}",
                            turn::sanitize_error_for_telegram(&error.to_string())
                        ),
                    )
                    .await
                }
            },
            Err(error) => self.say(chat, &error.to_string()).await,
        }
    }

    async fn control(&self, chat: i64, control: Control) -> Result<()> {
        match &self.control {
            Some(send) if send.try_send(control).is_ok() => Ok(()),
            _ => self.say(chat, "No Telegram turn is accepting input.").await,
        }
    }

    async fn say(&self, chat: i64, text: &str) -> Result<()> {
        self.transport.send(chat, text, None).await?;
        Ok(())
    }

    async fn resolve_session_socket(&self, session_id: &str) -> Result<PathBuf> {
        if self.sessions.read().await.contains_key(session_id) {
            return Ok(self.socket.clone());
        }
        // Only fall back to another product's legacy socket when a different
        // live daemon PID owns the session; sessions belonging to this shared
        // daemon (regardless of client product) always route locally.
        if let Some((owner, _pid)) = crate::storage::session_owned_by_other_daemon(session_id) {
            if let Some(remote_socket) = crate::storage::product_socket_for(owner) {
                return Ok(remote_socket);
            }
            anyhow::bail!(
                "Session is currently open in {}, but its daemon socket could not be reached. Bring {} online or pick another session with /sessions.",
                product_badge(owner),
                product_badge(owner)
            );
        }
        Ok(self.socket.clone())
    }

    async fn resolve_session_working_dir(&self, session_id: &str) -> Option<PathBuf> {
        if let Some(agent) = self.sessions.read().await.get(session_id).cloned()
            && let Ok(guard) = agent.try_lock()
            && let Some(dir) = guard.working_dir()
        {
            return Some(PathBuf::from(dir));
        }
        let id = session_id.to_owned();
        let join = tokio::task::spawn_blocking(move || {
            match crate::session::Session::load_startup_stub(&id) {
                Ok(session) => session.working_dir.map(PathBuf::from),
                Err(err) => {
                    crate::logging::debug(&format!(
                        "telegram_bridge startup stub lookup failed for {id}: {err}"
                    ));
                    None
                }
            }
        })
        .await;
        match join {
            Ok(dir) => dir,
            Err(err) => {
                crate::logging::debug(&format!(
                    "telegram_bridge working_dir task join failed: {err}"
                ));
                None
            }
        }
    }

    async fn eligible(&self, id: &str) -> bool {
        if !safe_session_id(id) {
            return false;
        }
        let agent = self.sessions.read().await.get(id).cloned();
        if let Some(agent) = agent {
            if let Ok(agent) = agent.try_lock() {
                return SessionRow::new(agent.session_for_history(), true, None).is_some();
            }
            // Busy mid-turn unsaved session: never reject just because try_lock contended.
            return !crate::storage::session_is_internal(id);
        }
        let live_other = crate::storage::session_owner_product(id).is_some()
            && !crate::storage::session_is_internal(id);
        let id = id.to_owned();
        tokio::task::spawn_blocking(
            move || match crate::session::Session::load_startup_stub(&id) {
                Ok(session) => SessionRow::new(&session, live_other, None).is_some(),
                Err(_) => live_other && !crate::session::session_exists(&id),
            },
        )
        .await
        .unwrap_or(false)
    }

    async fn select(&mut self, chat: i64, session: &str) -> Result<()> {
        if !self.outbound.is_empty() {
            return self
                .say(
                    chat,
                    "Finish or interrupt the current turn before switching sessions.",
                )
                .await;
        }
        if !self.eligible(session).await {
            return self
                .say(
                    chat,
                    "Session not found. Use /sessions to choose a session on this host.",
                )
                .await;
        }
        self.link.selected = Some(session.into());
        self.model_choices.clear();
        ensure!(
            telegram_remote::replace(Some(self.link.generation), Some(&self.link))?,
            "Telegram link has closed"
        );
        self.say(
            chat,
            &format!("Selected {session}. Send a message to begin a turn."),
        )
        .await
    }

    async fn picker(&mut self, chat: i64) -> Result<()> {
        let sessions = self.session_rows().await?;
        if sessions.is_empty() {
            return self
                .say(
                    chat,
                    "No sessions found. Open a Rayu session on this host first.",
                )
                .await;
        }
        self.session_choices = sessions.iter().take(12).map(|row| row.id.clone()).collect();
        let buttons: Vec<_> = sessions.iter().take(self.session_choices.len()).enumerate().map(|(index, row)| {
            let title: String = row.title.chars().take(44).collect();
            let callback_data = session_picker_callback_data(index, &row.id);
            json!([{ "text": format!("{}. {title}", index + 1), "callback_data": callback_data }])
        }).collect();
        self.transport
            .send(
                chat,
                "Choose a Rayu session on this host.",
                Some(json!(buttons)),
            )
            .await?;
        Ok(())
    }

    async fn status(&self, chat: i64) -> Result<()> {
        let selected = self.link.selected.as_deref().unwrap_or("none");
        let state = if self.outbound.is_empty() {
            "idle"
        } else {
            "running"
        };
        let target = self.selected_agent().await;
        let current_model = if let Some(agent) = target.as_ref() {
            agent
                .try_lock()
                .ok()
                .map(|agent| {
                    format!(
                        "\nProvider: {}\nModel: {}",
                        agent.provider_name(),
                        agent.provider_model()
                    )
                })
                .unwrap_or_default()
        } else if let Some(selected_id) = self.link.selected.as_deref() {
            match self.resolve_session_socket(selected_id).await {
                Ok(socket) => match turn::fetch_remote_session_info(&socket, selected_id).await {
                    Ok(info) => match (info.provider_name, info.provider_model) {
                        (Some(provider), Some(model)) => {
                            format!("\nProvider: {provider}\nModel: {model}")
                        }
                        (None, Some(model)) => format!("\nModel: {model}"),
                        _ => String::new(),
                    },
                    Err(_) => String::new(),
                },
                Err(_) => String::new(),
            }
        } else {
            String::new()
        };
        self.say(chat, &format!("Rayu is linked.\nSession: {selected}\nTelegram turn: {state}{current_model}\nDevice: rayu-{device}", device = self.link.generation.simple())).await
    }

    async fn selected_agent(
        &self,
    ) -> Option<std::sync::Arc<tokio::sync::Mutex<crate::agent::Agent>>> {
        let selected = self.link.selected.as_deref()?;
        self.sessions.read().await.get(selected).cloned()
    }

    async fn load_selected_model_state(
        &self,
    ) -> std::result::Result<(String, Vec<rayucode_provider_core::ModelRoute>), String> {
        let Some(selected) = self.link.selected.as_deref() else {
            return Err("Select an open session with /sessions to change its model.".into());
        };
        if let Some(agent) = self.selected_agent().await {
            return match agent.try_lock() {
                Ok(agent) => Ok((agent.provider_model(), agent.model_routes())),
                Err(_) => Err("The session is busy. Try again after the turn.".into()),
            };
        }
        let socket = match self.resolve_session_socket(selected).await {
            Ok(socket) => socket,
            Err(error) => return Err(error.to_string()),
        };
        match turn::fetch_remote_session_info(&socket, selected).await {
            Ok(info) => Ok((
                info.provider_model.unwrap_or_else(|| "default".into()),
                info.available_model_routes,
            )),
            Err(error) => Err(format!(
                "Could not inspect the selected session: {}",
                turn::sanitize_error_for_telegram(&error.to_string())
            )),
        }
    }

    async fn models(&mut self, chat: i64, provider: Option<&str>) -> Result<()> {
        let (current, mut routes) = match self.load_selected_model_state().await {
            Ok(data) => data,
            Err(message) => return self.say(chat, &message).await,
        };
        routes.retain(|route| route.available);
        let providers = provider == Some("");
        if let Some(provider) = provider.filter(|value| !value.is_empty()) {
            routes.retain(|route| route.provider.eq_ignore_ascii_case(provider));
        }
        if providers {
            let mut seen = HashSet::new();
            routes.retain(|route| seen.insert(route.provider.clone()));
        }
        self.model_choices = routes
            .iter()
            .take(16)
            .map(crate::provider::RouteSelection::from_model_route)
            .collect();
        self.model_menu = uuid::Uuid::new_v4().simple().to_string();
        if self.model_choices.is_empty() {
            return self
                .say(
                    chat,
                    "No configured routes match. Use /connect to configure a provider locally.",
                )
                .await;
        }
        let buttons: Vec<_> = self.model_choices.iter().enumerate().map(|(index, route)| {
            let label = if providers { route.provider_label.clone() } else { format!("{} · {}", route.model, route.provider_label) };
            let label: String = label.chars().take(55).collect();
            let kind = if providers { "provider" } else { "model" };
            json!([{ "text": label, "callback_data": format!("{kind}:{}:{index}", self.model_menu) }])
        }).collect();
        let text = if providers {
            "Choose a provider to see its models. Use /connect to add a provider.".into()
        } else {
            format!("Current model: {current}\nChoose a configured model.")
        };
        self.transport
            .send(chat, &text, Some(json!(buttons)))
            .await?;
        Ok(())
    }

    async fn model(&self, chat: i64, name: &str) -> Result<()> {
        let (_, routes) = match self.load_selected_model_state().await {
            Ok(data) => data,
            Err(message) => return self.say(chat, &message).await,
        };
        let route = routes
            .into_iter()
            .find(|route| route.available && route.model == name);
        if let Some(route) = route {
            self.apply_route(
                chat,
                crate::provider::RouteSelection::from_model_route(&route),
            )
            .await
        } else {
            self.say(
                chat,
                "This model is unavailable. Use /model for configured models.",
            )
            .await
        }
    }

    async fn apply_route(
        &self,
        chat: i64,
        selection: crate::provider::RouteSelection,
    ) -> Result<()> {
        let Some(selected) = self.link.selected.as_deref() else {
            return self.say(chat, "Select an open session first.").await;
        };
        if let Some(agent) = self.selected_agent().await
            && agent.try_lock().is_err()
        {
            return self
                .say(chat, "The session is busy. Try again after the turn.")
                .await;
        }
        let socket = match self.resolve_session_socket(selected).await {
            Ok(socket) => socket,
            Err(error) => return self.say(chat, &error.to_string()).await,
        };
        let status = match turn::set_remote_route(&socket, selected, selection).await {
            Ok(model) => format!("Model: {model}"),
            Err(error) => format!(
                "Could not switch model: {}",
                turn::sanitize_error_for_telegram(&error.to_string())
            ),
        };
        self.say(chat, &status).await
    }

    async fn approvals(&mut self) -> Result<()> {
        let Some(chat) = self.link.owner else {
            return Ok(());
        };
        let pending: Vec<_> = permissions::pending()
            .into_iter()
            .filter(|entry| entry.generation == self.link.generation)
            .collect();
        let mut closed_cards = Vec::new();
        self.shown.retain(|id, card| {
            if pending.iter().any(|entry| &entry.request.id == id) {
                return true;
            }
            if let Some(card) = card.take() {
                closed_cards.push((id.clone(), card));
            }
            false
        });
        for (id, card) in closed_cards {
            let outcome = self
                .resolved_outcomes
                .remove(&id)
                .or_else(|| {
                    permissions::read(&id)
                        .ok()
                        .and_then(|approval| approval.decision)
                        .map(|decision| {
                            if decision.approved {
                                "✅ Approved."
                            } else {
                                "❌ Denied."
                            }
                        })
                })
                .unwrap_or("Request closed.");
            let text = format!("{}\n\n{outcome}", card.text);
            if let Err(error) = self.transport.edit(chat, card.message_id, &text).await {
                crate::logging::warn(&format!("Could not close Telegram approval card: {error}"));
            }
        }
        for entry in pending {
            let request = entry.request;
            if self.shown.contains_key(&request.id) {
                continue;
            }
            let visible_input = request.description.encode_utf16().count() <= 3200;
            let (text, buttons) = if request.action == "ask_user" {
                (
                    format!(
                        "{}\n\nUse /answer {} <your answer> to reply. Keep passwords and credentials local.",
                        request.description, request.id
                    ),
                    Some(
                        json!([[{"text": "Decline to answer", "callback_data": format!("deny:{}", request.id)}]]),
                    ),
                )
            } else if visible_input {
                (
                    format!(
                        "Rayu requests permission for {}\n\n{}",
                        request.action, request.description
                    ),
                    Some(
                        json!([[{"text": "Allow once", "callback_data": format!("allow:{}", request.id)},
                    {"text": "Deny", "callback_data": format!("deny:{}", request.id)}]]),
                    ),
                )
            } else {
                (
                    format!(
                        "Rayu requests permission for {}. Review the full input locally with rayu permissions.",
                        request.action
                    ),
                    None,
                )
            };
            let has_buttons = buttons.is_some();
            let message_id = self.transport.send(chat, &text, buttons).await?;
            self.shown.insert(
                request.id,
                has_buttons.then_some(ApprovalCard { message_id, text }),
            );
        }
        Ok(())
    }

    async fn finish_album(&mut self) -> Result<()> {
        self.album_at = None;
        let messages = std::mem::take(&mut self.album);
        if let Some(chat) = self.link.owner {
            self.start_turn(chat, messages).await?;
        }
        Ok(())
    }

    async fn start_turn(&mut self, chat: i64, messages: Vec<Message>) -> Result<()> {
        if !self.outbound.is_empty() {
            return self
                .say(
                    chat,
                    "A Telegram turn is running. Use /interrupt to stop it.",
                )
                .await;
        }
        let Some(session) = self.link.selected.clone() else {
            return self.picker(chat).await;
        };
        if !self.eligible(&session).await {
            return self.picker(chat).await;
        }
        let mut content = String::new();
        let mut images = Vec::new();
        for message in messages {
            if let Some(text) = message.text.or(message.caption) {
                if !content.is_empty() {
                    content.push('\n');
                }
                content.push_str(&text);
            }
            if let Some(photo) = message.photo.last().or_else(|| {
                message.document.as_ref().filter(|doc| {
                    doc.mime_type
                        .as_deref()
                        .is_some_and(|mime| mime.starts_with("image/"))
                })
            }) {
                images.push(self.transport.image(photo).await?);
            }
        }
        if content.trim().is_empty() && images.is_empty() {
            return self
                .say(chat, "Send text or a supported image to start a turn.")
                .await;
        }
        if content.trim().is_empty() {
            content = "Please look at the attached images.".into();
        }
        let socket = match self.resolve_session_socket(&session).await {
            Ok(socket) => socket,
            Err(error) => return self.say(chat, &error.to_string()).await,
        };
        let (tx, rx) = mpsc::channel(8);
        let (question_tx, question_rx) = mpsc::unbounded_channel();
        self.question_events = Some(question_rx);
        let transport = Transport::new(self.link.mode.clone())?;
        let generation = self.link.generation;
        let working_dir = self.resolve_session_working_dir(&session).await;
        self.outbound.spawn(async move {
            turn::run(
                &socket,
                &transport,
                chat,
                generation,
                session,
                content,
                images,
                rx,
                question_tx,
                working_dir,
            )
            .await
        });
        self.control = Some(tx);
        Ok(())
    }

    async fn question_text(&mut self, chat: i64, text: &str) -> Result<bool> {
        let Some(card) = &mut self.question else {
            return Ok(false);
        };
        let action = card.text(text);
        if matches!(action, question::Action::Ignore) {
            return Ok(false);
        }
        self.question_action(chat, action).await?;
        Ok(true)
    }

    async fn question_action(&mut self, chat: i64, action: question::Action) -> Result<()> {
        let Some(card) = &mut self.question else {
            return Ok(());
        };
        match action {
            question::Action::Ignore => {}
            question::Action::Redraw => {
                let (text, buttons) = card.render();
                self.transport
                    .edit_with_buttons(chat, card.message_id, &text, buttons)
                    .await?;
            }
            question::Action::Submit(response) => {
                let Some(control) = &self.control else {
                    return Ok(());
                };
                control.try_send(Control::Question {
                    request_id: card.request_id.clone(),
                    response,
                })?;
                card.submitting = true;
            }
        }
        Ok(())
    }

    async fn render_question_event(&mut self, chat: i64, event: question::Event) -> Result<()> {
        use question::Event;
        match event {
            Event::Open {
                request_id,
                questions,
            } => {
                let mut card = question::Card::new(request_id, questions);
                let (text, buttons) = card.render();
                match self.transport.send(chat, &text, Some(buttons)).await {
                    Ok(message_id) => {
                        card.message_id = message_id;
                        self.question = Some(card);
                    }
                    Err(error) => {
                        // Release the waiting turn if Telegram cannot present the form.
                        if let Some(control) = &self.control {
                            let _ = control.try_send(Control::Cancel);
                        }
                        return Err(error);
                    }
                }
            }
            Event::Close { request_id, reason } => {
                if self
                    .question
                    .as_ref()
                    .is_some_and(|card| card.request_id == request_id)
                {
                    self.close_question(chat, reason).await;
                }
            }
            Event::Rejected {
                request_id,
                message,
            } => {
                if let Some(card) = &mut self.question
                    && card.request_id == request_id
                {
                    card.submitting = false;
                    self.say(chat, &message).await?;
                }
            }
        }
        Ok(())
    }

    async fn close_question(
        &mut self,
        chat: i64,
        reason: rayucode_tool_types::questions::QuestionCloseReason,
    ) {
        use rayucode_tool_types::questions::QuestionCloseReason;
        if let Some(card) = self.question.take() {
            let text = match reason {
                QuestionCloseReason::Answered => format!("Answers sent\n\n{}", card.summary()),
                QuestionCloseReason::Declined => "Question declined.".into(),
                QuestionCloseReason::Cancelled => "Question closed.".into(),
            };
            if let Err(error) = self.transport.edit(chat, card.message_id, &text).await {
                crate::logging::warn(&format!("Telegram question close: {error}"));
            }
        }
    }

    async fn session_rows(&self) -> Result<Vec<SessionRow>> {
        eligible_sessions_with_connections(
            Some(&self.sessions),
            Some(&self.client_connections),
            Some(&self.swarm_members),
        )
        .await
    }

    async fn snapshot(&self, registered: &mut bool) -> Result<()> {
        let device = stable_device_id(&self.link);
        if !*registered {
            let device_name: String = resolve_device_hostname().chars().take(100).collect();
            self.transport
                .device(&device_name, &device, env!("CARGO_PKG_VERSION"))
                .await?;
            *registered = true;
        }
        let rows = self.session_rows().await?;
        let payload: Vec<_> = rows
            .into_iter()
            .map(|row| {
                json!({
                    "sessionId": row.id,
                    "title": row.title,
                    "cwd": row.cwd,
                    "status": row.status,
                    "startedAt": row.started_at,
                    "attached": row.attached,
                })
            })
            .collect();
        if let Err(error) = self.transport.snapshot(&device, payload).await {
            *registered = false;
            return Err(error);
        }
        Ok(())
    }
}

struct Confirmation {
    chat: i64,
    code: String,
    created: tokio::time::Instant,
    attempts: u8,
    plan: telegram_remote::uninstall::Plan,
}

pub(super) struct SessionRow {
    pub id: String,
    pub title: String,
    pub cwd: String,
    pub attached: bool,
    pub status: String,
    pub product: Option<String>,
    pub started_at: i64,
    pub updated_at: i64,
}

impl SessionRow {
    fn new(
        session: &crate::session::Session,
        attached: bool,
        product: Option<String>,
    ) -> Option<Self> {
        if !safe_session_id(&session.id) || session.is_debug || session.parent_id.is_some() {
            return None;
        }
        Some(Self {
            id: session.id.clone(),
            title: session.display_title_or_name().chars().take(180).collect(),
            cwd: session
                .working_dir
                .as_deref()
                .unwrap_or_default()
                .chars()
                .take(500)
                .collect(),
            attached,
            status: session.status.display().chars().take(24).collect(),
            product,
            started_at: session.created_at.timestamp_millis().max(0),
            updated_at: session.updated_at.timestamp_millis(),
        })
    }
}

/// Build the unified, eligible session list across all running products (CLI,
/// Desktop, VS Code) plus recent saved Rayu sessions on disk. Shared by
/// `/sessions` in Telegram, Mini App snapshots, and `telegram sessions`.
pub(super) async fn eligible_sessions(sessions: Option<&SessionAgents>) -> Result<Vec<SessionRow>> {
    eligible_sessions_with_connections(sessions, None, None).await
}

fn format_products_badge(products: &[rayucode_core::product::Product]) -> Option<String> {
    if products.is_empty() {
        return None;
    }
    if products.len() == 1 && products[0] == rayucode_core::product::Product::current() {
        return None;
    }
    let labels: Vec<&'static str> = products.iter().map(|p| product_badge(*p)).collect();
    Some(labels.join(", "))
}

pub(super) async fn eligible_sessions_with_connections(
    sessions: Option<&SessionAgents>,
    client_connections: Option<&Arc<RwLock<HashMap<String, ClientConnectionInfo>>>>,
    swarm_members: Option<&Arc<RwLock<HashMap<String, SwarmMember>>>>,
) -> Result<Vec<SessionRow>> {
    let mut live_rows = Vec::new();
    let live_active_map = if let Some(connections) = client_connections {
        let guard = connections.read().await;
        if let Some(members) = swarm_members {
            let members_guard = members.read().await;
            super::session_connections::session_active_products_map(&guard, &members_guard)
        } else {
            let empty_members = HashMap::new();
            super::session_connections::session_active_products_map(&guard, &empty_members)
        }
    } else {
        HashMap::new()
    };
    if let Some(sessions) = sessions {
        let live: Vec<(String, _)> = sessions
            .read()
            .await
            .iter()
            .map(|(id, agent)| (id.clone(), Arc::clone(agent)))
            .collect();
        for (id, agent) in live {
            if let Ok(agent) = agent.try_lock() {
                let mut products: Vec<rayucode_core::product::Product> = live_active_map
                    .get(&id)
                    .map(|raw| {
                        raw.iter()
                            .filter_map(|p| rayucode_core::product::Product::parse(p))
                            .collect()
                    })
                    .unwrap_or_default();
                if products.is_empty() {
                    products = crate::storage::session_active_products(&id);
                }
                if products.is_empty() {
                    products.push(rayucode_core::product::Product::current());
                }
                let primary_product = products.first().map(|p| p.as_str().to_string());
                if let Some(mut row) =
                    SessionRow::new(agent.session_for_history(), true, primary_product)
                {
                    if let Some(badge) = format_products_badge(&products) {
                        row.title = format!("[{badge}] {}", row.title)
                            .chars()
                            .take(180)
                            .collect();
                    }
                    live_rows.push(row);
                }
            }
        }
    }
    tokio::task::spawn_blocking(move || recent_rows(live_rows)).await?
}

fn parse_pairing_command(text: &str) -> Option<&str> {
    let trimmed = text.trim();
    let (cmd, rest) = trimmed.split_once(char::is_whitespace)?;
    let cmd = cmd.split('@').next().unwrap_or(cmd);
    if !matches!(cmd, "/start" | "/link") {
        return None;
    }
    let code = rest.trim();
    (!code.is_empty()).then_some(code)
}

fn product_badge(product: rayucode_core::product::Product) -> &'static str {
    match product {
        rayucode_core::product::Product::Desktop => "Desktop",
        rayucode_core::product::Product::Vscode => "VS Code",
        rayucode_core::product::Product::Cli => "CLI",
    }
}

fn recent_rows(mut rows: Vec<SessionRow>) -> Result<Vec<SessionRow>> {
    let live_products: HashMap<String, rayucode_core::product::Product> =
        crate::storage::live_product_sessions()
            .into_iter()
            .filter(|(id, _)| safe_session_id(id) && !crate::storage::session_is_internal(id))
            .collect();

    // Ensure sessions live in other product daemons (including newly opened
    // unsaved Desktop/VS Code sessions) appear in /sessions even before their
    // first disk flush.
    let now_ms = chrono::Utc::now().timestamp_millis();
    for (id, product) in &live_products {
        if rows.iter().any(|row| row.id == *id) {
            continue;
        }
        let badge = product_badge(*product);
        let product_key = Some(product.as_str().to_string());
        match crate::session::Session::load_startup_stub(id) {
            Ok(session) => {
                if let Some(mut row) = SessionRow::new(&session, true, product_key.clone()) {
                    if *product != rayucode_core::product::Product::current() {
                        row.title = format!("[{badge}] {}", row.title)
                            .chars()
                            .take(180)
                            .collect();
                    }
                    rows.push(row);
                }
            }
            Err(_) if !crate::session::session_exists(id) => {
                rows.push(SessionRow {
                    id: id.clone(),
                    title: format!("[{badge}] {id}"),
                    cwd: String::new(),
                    attached: true,
                    status: "active".into(),
                    product: product_key,
                    started_at: now_ms.max(0),
                    updated_at: now_ms,
                });
            }
            Err(_) => {}
        }
    }

    let directory = crate::storage::rayu_dir()?.join("sessions");
    if let Ok(entries) = std::fs::read_dir(directory) {
        let mut entries: Vec<_> = entries
            .flatten()
            .filter_map(|entry| {
                let path = entry.path();
                if path.extension()?.to_str()? != "json" {
                    return None;
                }
                Some((entry.metadata().ok()?.modified().ok()?, path))
            })
            .collect();
        entries.sort_by_key(|entry| std::cmp::Reverse(entry.0));
        for (_, path) in entries.into_iter().take(50) {
            if let Some(id) = path
                .file_stem()
                .and_then(|s| s.to_str())
                .filter(|id| safe_session_id(id))
                && !rows.iter().any(|row| row.id == id)
                && let Ok(session) = crate::session::Session::load_startup_stub(id)
                && let Some(mut row) = SessionRow::new(
                    &session,
                    live_products.contains_key(id),
                    live_products.get(id).map(|p| p.as_str().to_string()),
                )
            {
                if let Some(product) = live_products.get(id)
                    && *product != rayucode_core::product::Product::current()
                {
                    let badge = product_badge(*product);
                    row.title = format!("[{badge}] {}", row.title)
                        .chars()
                        .take(180)
                        .collect();
                }
                rows.push(row);
            }
        }
    }
    rows.sort_by_key(|row| std::cmp::Reverse(row.updated_at));
    rows.truncate(50);
    Ok(rows)
}

fn safe_session_id(id: &str) -> bool {
    rayucode_base::telegram::remote::is_valid_session_id(id)
}

struct Batch {
    linked: bool,
    updates: Vec<Delivery>,
    cursor: Cursor,
    ack: tokio::sync::oneshot::Sender<Cursor>,
}

async fn poll(transport: Transport, mut cursor: Cursor, send: mpsc::Sender<Batch>) -> Result<()> {
    let mut backoff = 1;
    loop {
        cursor = cursor.for_poll(&transport.mode, chrono::Utc::now().timestamp());
        match transport.updates(cursor.after, 18).await {
            Ok((linked, mut updates)) => {
                set_last_error(None);
                updates.sort_by_key(|update| update.id);
                let (ack, received) = tokio::sync::oneshot::channel();
                if send
                    .send(Batch {
                        linked,
                        updates,
                        cursor,
                        ack,
                    })
                    .await
                    .is_err()
                {
                    return Ok(());
                }
                let Ok(next) = received.await else {
                    return Ok(());
                };
                cursor = next;
                backoff = 1;
            }
            Err(error) => {
                let response = error.downcast_ref::<PollFailure>();
                let wait = response
                    .and_then(|response| response.retry_after)
                    .unwrap_or_else(|| {
                        if response.is_some_and(|error| error.status == 409) {
                            60
                        } else {
                            backoff
                        }
                    });
                let msg = format!("Telegram polling paused: {error}");
                set_last_error(Some(msg.clone()));
                crate::logging::warn(&msg);
                tokio::select! {
                    _ = tokio::time::sleep(Duration::from_secs(wait.clamp(1, 300))) => {}
                    _ = BRIDGE_WAKE.notified() => {}
                }
                backoff = (backoff * 2).min(30);
            }
        }
    }
}

pub(super) fn keeps_daemon_alive() -> bool {
    telegram_remote::load()
        .is_ok_and(|link| link.is_some_and(|link| !link.expired() && link.active_account()))
}

pub(super) fn enabled(socket: &Path) -> bool {
    super::socket::is_shared_socket(socket)
        && super::lifecycle::temporary_server_policy_from_env().is_none()
}

/// Resolve a human-readable host name for Mini App device registration across
/// Linux (systemd often unsets `HOSTNAME`), macOS, and Windows (`COMPUTERNAME`).
fn resolve_device_hostname() -> String {
    #[cfg(unix)]
    {
        let mut buf = [0u8; 256];
        // SAFETY: `buf` is valid writable storage of `buf.len()` bytes.
        let rc = unsafe { libc::gethostname(buf.as_mut_ptr().cast(), buf.len()) };
        if rc == 0 {
            let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
            if let Ok(name) = std::str::from_utf8(&buf[..end]) {
                let trimmed = name.trim();
                if !trimmed.is_empty() {
                    return trimmed.to_owned();
                }
            }
        }
    }
    for key in ["HOSTNAME", "COMPUTERNAME"] {
        if let Ok(val) = std::env::var(key) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return trimmed.to_owned();
            }
        }
    }
    #[cfg(unix)]
    if let Ok(content) = std::fs::read_to_string("/etc/hostname") {
        let trimmed = content.trim();
        if !trimmed.is_empty() {
            return trimmed.to_owned();
        }
    }
    "RayuCode".into()
}

/// Stable per-(host, account) device ID matching `^[A-Za-z0-9_-]{8,64}$`.
/// Reusing the same ID across re-pairs prevents orphaned `RayuDevice` rows in
/// `rayu-backend`, while scoping by Rayu account avoids 409 conflicts when two
/// accounts sign in on the same machine.
fn stable_device_id(link: &Link) -> String {
    let host_token =
        load_or_create_host_device_token().unwrap_or_else(|| link.generation.simple().to_string());
    let suffix = match link.mode {
        Mode::Hosted { account, .. } => format!("-u{account}"),
        Mode::BotFather { .. } => String::new(),
    };
    let max_host_len = 64usize.saturating_sub("rayu-".len() + suffix.len());
    let host_part: String = host_token.chars().take(max_host_len).collect();
    format!("rayu-{host_part}{suffix}")
}

fn load_or_create_host_device_token() -> Option<String> {
    let path = crate::storage::rayu_dir()
        .ok()?
        .join("telegram-remote.device-id");
    if let Ok(existing) = std::fs::read_to_string(&path) {
        let trimmed = existing.trim();
        if trimmed.len() >= 8
            && trimmed.len() <= 40
            && trimmed
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        {
            return Some(trimmed.to_owned());
        }
    }
    let token = uuid::Uuid::new_v4().simple().to_string();
    let _ = crate::storage::write_text_secret(&path, &token);
    Some(token)
}

/// Telegram Bot API restricts inline-keyboard `callback_data` to 64 bytes.
/// Keep direct `session:<id>` when it fits for backwards compatibility, and
/// fall back to `session_idx:<index>` for longer (57..=128 char) session IDs.
fn session_picker_callback_data(index: usize, session_id: &str) -> String {
    const PREFIX: &str = "session:";
    if PREFIX.len() + session_id.len() <= 64 {
        format!("{PREFIX}{session_id}")
    } else {
        format!("session_idx:{index}")
    }
}

#[cfg(test)]
mod picker_tests {
    use super::*;

    #[test]
    fn session_picker_callback_data_respects_telegram_64_byte_limit() {
        let normal = "session_hamster_1796203484821_2d5852c8925e051e";
        assert_eq!(
            session_picker_callback_data(0, normal),
            format!("session:{normal}")
        );
        assert!(session_picker_callback_data(0, normal).len() <= 64);

        let long_id = "s".repeat(128);
        let fallback = session_picker_callback_data(3, &long_id);
        assert_eq!(fallback, "session_idx:3");
        assert!(fallback.len() <= 64);
    }

    #[test]
    fn parse_pairing_command_handles_bot_mentions_and_whitespace() {
        assert_eq!(parse_pairing_command("/start abc123"), Some("abc123"));
        assert_eq!(
            parse_pairing_command("  /start@my_bot   abc123  "),
            Some("abc123")
        );
        assert_eq!(
            parse_pairing_command("/link@my_bot\tcode_xyz"),
            Some("code_xyz")
        );
        assert_eq!(parse_pairing_command("/start"), None);
        assert_eq!(parse_pairing_command("/other abc"), None);
    }

    #[test]
    fn recent_rows_skips_cross_product_subagents_and_debug_sessions() {
        use rayucode_core::product::RAYU_PRODUCT_ENV;
        let _guard = crate::storage::lock_test_env();
        let temp = tempfile::tempdir().unwrap();
        crate::env::set_var("RAYU_HOME", temp.path());

        let me = std::process::id();

        // Register three live sessions owned by Desktop while current product is CLI.
        crate::env::set_var(RAYU_PRODUCT_ENV, "desktop");
        let mut child_session = crate::session::Session::create_with_id(
            "session_child_worker".into(),
            Some("session_parent".into()),
            Some("Worker".into()),
        );
        child_session.save().unwrap();
        crate::storage::register_active_pid("session_child_worker", me);

        let mut debug_session = crate::session::Session::create_with_id(
            "session_debug_only".into(),
            None,
            Some("Debug".into()),
        );
        debug_session.is_debug = true;
        debug_session.save().unwrap();
        crate::storage::register_active_pid("session_debug_only", me);

        // Brand-new unsaved Desktop session (not on disk yet) MUST appear.
        crate::storage::register_active_pid("session_desktop_unsaved", me);

        // Switch current product to CLI and inspect recent_rows.
        crate::env::set_var(RAYU_PRODUCT_ENV, "cli");
        let rows = recent_rows(Vec::new()).unwrap();
        let ids: Vec<&str> = rows.iter().map(|r| r.id.as_str()).collect();
        assert!(
            ids.contains(&"session_desktop_unsaved"),
            "unsaved live Desktop user session must be listed: {ids:?}"
        );
        assert!(
            !ids.contains(&"session_child_worker"),
            "subagent session with parent_id must not leak into Telegram picker: {ids:?}"
        );
        assert!(
            !ids.contains(&"session_debug_only"),
            "debug session must not leak into Telegram picker: {ids:?}"
        );

        crate::storage::unregister_active_pid("session_child_worker");
        crate::storage::unregister_active_pid("session_debug_only");
        crate::storage::unregister_active_pid("session_desktop_unsaved");
        crate::env::remove_var(RAYU_PRODUCT_ENV);
        crate::env::remove_var("RAYU_HOME");
    }

    #[test]
    fn is_polling_active_or_spawned_stays_true_right_after_link_written() {
        let _guard = crate::storage::lock_test_env();
        let temp = tempfile::tempdir().unwrap();
        crate::env::set_var("RAYU_HOME", temp.path());

        let prev_spawned = BRIDGE_TASK_SPAWNED.swap(true, Ordering::Relaxed);
        let prev_active = BRIDGE_POLLING_ACTIVE.swap(false, Ordering::Relaxed);

        let link = Link::new(
            "rayu_clawbot".into(),
            Mode::Hosted {
                account: 42,
                auth_product: Some("cli".into()),
            },
        );
        assert!(telegram_remote::replace(None, Some(&link)).unwrap());

        // Right after link_hosted writes telegram-remote.json and before the
        // background task wakes to claim poll.lock, bridge_running must stay true.
        assert!(is_polling_active_or_spawned());

        BRIDGE_TASK_SPAWNED.store(false, Ordering::Relaxed);
        assert!(!is_polling_active_or_spawned());

        BRIDGE_TASK_SPAWNED.store(prev_spawned, Ordering::Relaxed);
        BRIDGE_POLLING_ACTIVE.store(prev_active, Ordering::Relaxed);
        crate::env::remove_var("RAYU_HOME");
    }

    #[test]
    fn stable_device_id_reuses_host_across_generations_and_isolates_accounts() {
        let _guard = crate::storage::lock_test_env();
        let temp = tempfile::tempdir().unwrap();
        crate::env::set_var("RAYU_HOME", temp.path());

        let first = Link::new(
            "rayu_clawbot".into(),
            Mode::Hosted {
                account: 101,
                auth_product: Some("cli".into()),
            },
        );
        let second = Link::new(
            "rayu_clawbot".into(),
            Mode::Hosted {
                account: 101,
                auth_product: Some("desktop".into()),
            },
        );
        let other_account = Link::new(
            "rayu_clawbot".into(),
            Mode::Hosted {
                account: 202,
                auth_product: Some("cli".into()),
            },
        );

        let id1 = stable_device_id(&first);
        let id2 = stable_device_id(&second);
        let id_other = stable_device_id(&other_account);

        assert_eq!(id1, id2, "re-pairing same account must reuse deviceId");
        assert_ne!(
            id1, id_other,
            "different accounts on same host must not collide on deviceId"
        );
        for id in [&id1, &id_other] {
            assert!((8..=64).contains(&id.len()), "length out of bounds: {id}");
            assert!(
                id.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')),
                "invalid deviceId characters: {id}"
            );
        }

        crate::env::remove_var("RAYU_HOME");
    }

    #[test]
    fn resolve_device_hostname_works_when_hostname_env_unset() {
        let _guard = crate::storage::lock_test_env();
        let prev = std::env::var_os("HOSTNAME");
        crate::env::remove_var("HOSTNAME");
        let name = resolve_device_hostname();
        assert!(!name.trim().is_empty());
        if let Some(val) = prev {
            crate::env::set_var("HOSTNAME", val);
        }
    }

    #[test]
    fn last_error_roundtrips_and_clears() {
        set_last_error(Some("Telegram connection failed: dns error".into()));
        assert_eq!(
            last_error().as_deref(),
            Some("Telegram connection failed: dns error")
        );
        set_last_error(None);
        assert_eq!(last_error(), None);
    }
}
