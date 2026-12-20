use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Result, bail, ensure};
use rayucode_base::telegram::remote::{Mode, PollFailure, Transport};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::sync::mpsc;
use uuid::Uuid;

use super::question;
use crate::protocol::{Request, ServerEvent};
use crate::transport::{ReadHalf, WriteHalf};
use rayucode_tool_types::questions::QuestionResponse;

const TURN_TIMEOUT: Duration = Duration::from_secs(1800);
const MESSAGE_LIMIT: usize = 3800;

pub(super) enum Control {
    Cancel,
    Answer(String),
    Question {
        request_id: String,
        response: QuestionResponse,
    },
}

pub(super) struct RemoteSessionInfo {
    pub provider_name: Option<String>,
    pub provider_model: Option<String>,
    pub available_model_routes: Vec<rayucode_provider_core::ModelRoute>,
}

struct Socket {
    lines: Lines<BufReader<ReadHalf>>,
    writer: WriteHalf,
}

impl Socket {
    async fn connect(socket: &Path) -> Result<Self> {
        let stream = super::super::connect_socket(socket).await?;
        let (reader, writer) = stream.into_split();
        Ok(Self {
            lines: BufReader::new(reader).lines(),
            writer,
        })
    }

    async fn call(&mut self, request: Request) -> Result<()> {
        let mut line = serde_json::to_vec(&request)?;
        line.push(b'\n');
        self.writer.write_all(&line).await?;
        Ok(())
    }

    async fn event(&mut self) -> Result<ServerEvent> {
        let line = self
            .lines
            .next_line()
            .await?
            .ok_or_else(|| anyhow::anyhow!("Rayu daemon disconnected"))?;
        let event = serde_json::from_str(&line)?;
        Ok(event)
    }
}

fn subscribe_request(session: String) -> Request {
    Request::Subscribe {
        id: 1,
        system_prompt: None,
        supports_pdf_panels: false,
        supports_user_response: false,
        supports_user_questions: true,
        supports_permissions: false,
        default_permission_mode: None,
        supports_server_failover: false,
        supports_turn_identity: false,
        supports_bash_progress: false,
        working_dir: None,
        selfdev: None,
        target_session_id: Some(session),
        client_instance_id: None,
        client_has_local_history: false,
        history_base: None,
        allow_session_takeover: false,
        crash_on_disconnect: false,
        continue_on_disconnect: false,
        terminal_env: Vec::new(),
        client_name: Some("rayu-telegram".into()),
        client_product: crate::telegram_remote::linked_turn_product()
            .map(|product| product.as_str().to_owned()),
    }
}

fn contains_telegram_bot_token(text: &str) -> bool {
    let bytes = text.as_bytes();
    for (idx, &b) in bytes.iter().enumerate() {
        if b != b':' {
            continue;
        }
        // Look backwards for >= 5 ASCII digits (Telegram bot user ID) bounded
        // by start-of-string, non-alphanumeric, or `/bot`.
        let mut digit_start = idx;
        while digit_start > 0 && bytes[digit_start - 1].is_ascii_digit() {
            digit_start -= 1;
        }
        let digit_len = idx - digit_start;
        if digit_len < 5 {
            continue;
        }
        let valid_prefix = digit_start == 0
            || !bytes[digit_start - 1].is_ascii_alphanumeric()
            || (digit_start >= 4
                && text[digit_start - 4..digit_start].eq_ignore_ascii_case("/bot"));
        if !valid_prefix {
            continue;
        }
        // Look forwards for >= 20 BotFather secret characters (`[A-Za-z0-9_-]`).
        let secret_len = bytes[idx + 1..]
            .iter()
            .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
            .count();
        if secret_len >= 20 {
            return true;
        }
    }
    false
}

pub(super) fn sanitize_error_for_telegram(raw: &str) -> String {
    let compact: String = raw
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let trimmed = compact.split_whitespace().collect::<Vec<_>>().join(" ");
    if trimmed.is_empty() {
        return "Check the local Rayu session for details.".into();
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.contains("bearer ")
        || lower.contains("rayu_sk_")
        || lower.contains("sk-ant-")
        || lower.contains("sk-proj-")
        || lower.contains("sk-live-")
        || lower.contains("aiza")
        || lower.contains("ghp_")
        || lower.contains("github_pat_")
        || lower.contains("x-api-key")
        || lower.contains("authorization:")
        || contains_telegram_bot_token(&trimmed)
    {
        return "Authentication error on the local Rayu host. Check local sign-in status.".into();
    }
    let truncated: String = trimmed.chars().take(240).collect();
    if trimmed.chars().count() > 240 {
        format!("{truncated}...")
    } else {
        truncated
    }
}

pub(super) fn format_turn_stopped_for_telegram(
    reason: crate::protocol::TurnStopReason,
    message: &str,
    notice: Option<&crate::protocol::TurnNotice>,
) -> String {
    if let Some(n) = notice {
        let mut lines = Vec::new();
        let icon = match n.severity {
            crate::protocol::TurnNoticeSeverity::Limit => "⏳",
            crate::protocol::TurnNoticeSeverity::Error => "⚠️",
        };
        lines.push(format!("{icon} {}", n.title));
        let body = sanitize_error_for_telegram(&n.message);
        if !body.is_empty() {
            lines.push(body);
        }
        if let Some(secs) = n.reset_seconds.filter(|&s| s > 0) {
            let eta = crate::rayu::format_reset_eta(secs as i64);
            let label = if n.transient {
                format!("Retry {eta}.")
            } else if n.reason.as_deref() == Some("period_limit") {
                format!("Renews {eta}.")
            } else {
                format!("Resets {eta}.")
            };
            lines.push(label);
        }
        if let Some(url) = n.action_url.as_deref().filter(|u| !u.is_empty()) {
            lines.push(url.to_string());
        }
        return lines.join("\n\n");
    }

    match reason {
        crate::protocol::TurnStopReason::Interrupted => "Turn interrupted.".to_string(),
        crate::protocol::TurnStopReason::LimitReached => {
            if !message.trim().is_empty() {
                format!(
                    "⏳ Usage limit reached\n\n{}",
                    sanitize_error_for_telegram(message)
                )
            } else {
                "⏳ Usage limit reached. Check your plan or usage on rayucode.com.".to_string()
            }
        }
        crate::protocol::TurnStopReason::ProviderGuardrail => {
            "Turn stopped by provider safety guardrail.".to_string()
        }
        crate::protocol::TurnStopReason::Crash => {
            "Turn stopped unexpectedly on the host.".to_string()
        }
        crate::protocol::TurnStopReason::Failure | crate::protocol::TurnStopReason::Unknown => {
            if !message.trim().is_empty() {
                format!(
                    "⚠️ Turn stopped\n\n{}",
                    sanitize_error_for_telegram(message)
                )
            } else {
                "Turn stopped due to an error. Check the local session for details.".to_string()
            }
        }
    }
}

/// Inspect provider/model/routes for a session live in another product daemon.
pub(super) async fn fetch_remote_session_info(
    socket: &Path,
    session: &str,
) -> Result<RemoteSessionInfo> {
    let mut client = Socket::connect(socket).await?;
    client.call(subscribe_request(session.to_owned())).await?;
    tokio::time::timeout(Duration::from_secs(6), async {
        loop {
            match client.event().await? {
                ServerEvent::History {
                    session_id,
                    provider_name,
                    provider_model,
                    available_model_routes,
                    ..
                } if session_id == session => {
                    return Ok(RemoteSessionInfo {
                        provider_name,
                        provider_model,
                        available_model_routes,
                    });
                }
                ServerEvent::SessionId { session_id } if session_id != session => {
                    bail!("Selected session is no longer available on this daemon.");
                }
                ServerEvent::Error { id: 1, message, .. } => {
                    bail!("{}", sanitize_error_for_telegram(&message));
                }
                _ => {}
            }
        }
    })
    .await?
}

/// Send `Request::Cancel` to an active turn running on `session` (whether
/// started from CLI, Desktop, VS Code, or Telegram).
pub(super) async fn cancel_remote_turn(socket: &Path, session: &str) -> Result<()> {
    let mut client = Socket::connect(socket).await?;
    client.call(subscribe_request(session.to_owned())).await?;
    tokio::time::timeout(Duration::from_secs(6), async {
        loop {
            match client.event().await? {
                ServerEvent::SessionId { session_id } if session_id == session => return Ok(()),
                ServerEvent::SessionId { .. } => {
                    bail!("Selected session is no longer available on this daemon.");
                }
                ServerEvent::Error { id: 1, message, .. } => {
                    bail!("{}", sanitize_error_for_telegram(&message));
                }
                _ => {}
            }
        }
    })
    .await??;
    client.call(Request::Cancel { id: 2 }).await?;
    let _ = tokio::time::timeout(Duration::from_secs(4), async {
        loop {
            match client.event().await {
                Ok(ServerEvent::Ack { id: 2 })
                | Ok(ServerEvent::Interrupted)
                | Ok(ServerEvent::Error { id: 2, .. })
                | Err(_) => return,
                _ => {}
            }
        }
    })
    .await;
    Ok(())
}

/// Apply a structured route switch to a session live in another product daemon.
pub(super) async fn set_remote_route(
    socket: &Path,
    session: &str,
    selection: crate::provider::RouteSelection,
) -> Result<String> {
    let mut client = Socket::connect(socket).await?;
    client.call(subscribe_request(session.to_owned())).await?;
    tokio::time::timeout(Duration::from_secs(6), async {
        loop {
            match client.event().await? {
                ServerEvent::SessionId { session_id } if session_id == session => return Ok(()),
                ServerEvent::SessionId { .. } => {
                    bail!("Selected session is no longer available on this daemon.");
                }
                ServerEvent::Error { id: 1, message, .. } => {
                    bail!("{}", sanitize_error_for_telegram(&message));
                }
                _ => {}
            }
        }
    })
    .await??;
    client
        .call(Request::SetRoute {
            id: 2,
            selection,
            automatic_failover: false,
        })
        .await?;
    tokio::time::timeout(Duration::from_secs(6), async {
        loop {
            match client.event().await? {
                ServerEvent::ModelChanged {
                    id: 2,
                    model,
                    error,
                    ..
                } => {
                    if let Some(error) = error {
                        bail!("{}", sanitize_error_for_telegram(&error));
                    }
                    return Ok(model);
                }
                ServerEvent::Error { id: 2, message, .. } => {
                    bail!("{}", sanitize_error_for_telegram(&message));
                }
                _ => {}
            }
        }
    })
    .await?
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn run(
    socket: &Path,
    transport: &Transport,
    chat: i64,
    generation: Uuid,
    session: String,
    content: String,
    images: Vec<(String, String)>,
    mut control: mpsc::Receiver<Control>,
    questions: mpsc::UnboundedSender<question::Event>,
    session_working_dir: Option<PathBuf>,
) -> Result<()> {
    let mut client = Socket::connect(socket).await?;
    client.call(subscribe_request(session.clone())).await?;
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            match client.event().await? {
                ServerEvent::SessionId { session_id } if session_id == session => return Ok(()),
                ServerEvent::SessionId { .. } => {
                    bail!("Selected session is no longer available on this daemon.");
                }
                ServerEvent::Error { id: 1, message, .. } => {
                    bail!("{}", sanitize_error_for_telegram(&message))
                }
                _ => {}
            }
        }
    })
    .await??;

    let mut output = Output {
        message: None,
        text: String::new(),
        changed: false,
    };
    let mut next_id = 3;
    let mut prompt = None;
    let mut question_reply = None;
    let mut accepted = false;
    let mut cancel_requested = false;
    let mut timer = tokio::time::interval(Duration::from_millis(1400));
    timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut typing_timer = tokio::time::interval_at(
        tokio::time::Instant::now() + Duration::from_secs(4),
        Duration::from_secs(4),
    );
    typing_timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let deadline = tokio::time::sleep(TURN_TIMEOUT);
    tokio::pin!(deadline);
    let _ = transport.typing(chat).await;
    client
        .call(Request::Message {
            id: 2,
            content,
            images,
            system_reminder: Some(crate::telegram_remote::ticket(&session, generation)),
            active_skill: None,
            no_reply: false,
        })
        .await?;
    loop {
        tokio::select! {
            _ = &mut deadline => {
                if accepted { let _ = client.call(Request::Cancel { id: next_id }).await; }
                bail!("Telegram turn timed out");
            }
            action = control.recv() => {
                match action {
                    Some(Control::Cancel) if accepted => client.call(Request::Cancel { id: next_id }).await?,
                    Some(Control::Cancel) => cancel_requested = true,
                    Some(Control::Answer(input)) => {
                        if let Some(request_id) = prompt.take() {
                            client.call(Request::StdinResponse { id: next_id, request_id, input }).await?;
                        } else {
                            transport.send(chat, "No Rayu question is waiting for an answer.", None).await?;
                        }
                    }
                    Some(Control::Question { request_id, response }) => {
                        client.call(Request::QuestionResponse {
                            id: next_id, session_id: session.clone(), request_id: request_id.clone(), response,
                        }).await?;
                        question_reply = Some((next_id, request_id));
                    }
                    None => bail!("Telegram disconnected"),
                }
                next_id += 1;
            }
            _ = timer.tick() => {
                if let Err(error) = output.flush(transport, chat).await {
                    crate::logging::warn(&format!("Telegram stream update delayed: {error}"));
                }
            }
            _ = typing_timer.tick(), if accepted => {
                if !output.changed {
                    let _ = transport.typing(chat).await;
                }
            }
            event = client.event() => {
                match event? {
                    ServerEvent::RuntimeCommandResult { id: 2, command, .. } if command == "telegram_turn_accepted" => {
                        accepted = true;
                        if cancel_requested {
                            client.call(Request::Cancel { id: next_id }).await?;
                            next_id += 1;
                        }
                    }
                    ServerEvent::Error { id: 2, message, .. } => {
                        if message == "The selected session is busy" {
                            transport.send(chat, &message, None).await?;
                            return Ok(());
                        }
                        output.flush(transport, chat).await?;
                        bail!("{}", sanitize_error_for_telegram(&message));
                    }
                    ServerEvent::Reloading { .. } => {
                        let _ = output.flush(transport, chat).await;
                        transport.send(chat, "Rayu daemon is reloading. Send your message again once it restarts.", None).await?;
                        return Ok(());
                    }
                    _ if !accepted => {},
                    ServerEvent::TextDelta { text } => {
                        output.text.push_str(&text);
                        output.changed = true;
                        if output.text.encode_utf16().count() >= MESSAGE_LIMIT
                            && let Err(error) = output.flush(transport, chat).await
                        {
                            crate::logging::warn(&format!("Telegram stream update delayed: {error}"));
                        }
                    }
                    ServerEvent::TurnStopped {
                        reason,
                        message,
                        notice,
                        ..
                    } => {
                        output.flush(transport, chat).await?;
                        let text = format_turn_stopped_for_telegram(
                            reason,
                            &message,
                            notice.as_deref(),
                        );
                        transport.send(chat, &text, None).await?;
                        return Ok(());
                    }
                    ServerEvent::Done { id: 2 } => {
                        output.flush(transport, chat).await?;
                        if output.message.is_none() {
                            transport.send(chat, "Turn finished.", None).await?;
                        }
                        return Ok(());
                    }
                    ServerEvent::QuestionRequest { session_id, request_id, questions: items, .. }
                        if session_id == session => {
                        let _ = questions.send(question::Event::Open { request_id, questions: items });
                    }
                    ServerEvent::QuestionClosed { session_id, request_id, reason }
                        if session_id == session => {
                        let _ = questions.send(question::Event::Close { request_id, reason });
                    }
                    ServerEvent::Error { id, message, .. }
                        if question_reply.as_ref().is_some_and(|(reply, _)| *reply == id) => {
                        if let Some((_, request_id)) = question_reply.take() {
                            let _ = questions.send(question::Event::Rejected { request_id, message });
                        }
                    }
                    ServerEvent::StdinRequest { request_id, prompt: question, is_password, .. } => {
                        if is_password {
                            transport.send(chat, "A command requested a password. Run that command in a local terminal.", None).await?;
                            client.call(Request::Cancel { id: next_id }).await?;
                            next_id += 1;
                        } else {
                            let question: String = question.chars().take(1600).collect();
                            transport.send(chat, &format!("{question}\nReply with /answer followed by your answer."), None).await?;
                            prompt = Some(request_id);
                        }
                    }
                    ServerEvent::GeneratedImage { path, .. } => {
                        if let Err(error) = send_generated(
                            transport,
                            chat,
                            &path,
                            session_working_dir.as_deref(),
                        )
                        .await
                        {
                            crate::logging::warn(&format!("Telegram generated image delivery: {error}"));
                        }
                    }
                    _ => {}
                }
            }
        }
    }
}

async fn send_generated(
    transport: &Transport,
    chat: i64,
    path: &str,
    session_working_dir: Option<&Path>,
) -> Result<()> {
    if matches!(transport.mode, Mode::Hosted { .. }) {
        transport
            .send(
                chat,
                "Rayu generated an image. View it in the local session.",
                None,
            )
            .await?;
        return Ok(());
    }
    let base_dir = match session_working_dir {
        Some(dir) => dir.to_path_buf(),
        None => std::env::current_dir()?,
    };
    let root = base_dir.join(".rayu/generated-images").canonicalize()?;
    let candidate = if Path::new(path).is_absolute() {
        PathBuf::from(path)
    } else {
        base_dir.join(path)
    };
    let path = candidate.canonicalize()?;
    ensure!(
        path.parent() == Some(&root) && path.is_file(),
        "Image is outside the generated image directory"
    );
    use tokio::io::AsyncReadExt;
    let mut bytes = Vec::new();
    let mut file = tokio::fs::File::open(&path)
        .await?
        .take(10 * 1024 * 1024 + 1);
    file.read_to_end(&mut bytes).await?;
    ensure!(
        bytes.len() <= 10 * 1024 * 1024,
        "Generated image is too large"
    );
    transport
        .upload(chat, bytes, "rayu-generated-image.png", false)
        .await
}

struct Output {
    message: Option<i64>,
    text: String,
    changed: bool,
}

impl Output {
    async fn flush(&mut self, transport: &Transport, chat: i64) -> Result<()> {
        if !self.changed {
            return Ok(());
        }
        while !self.text.is_empty() {
            let length = chunk_end(&self.text, MESSAGE_LIMIT);
            let chunk = &self.text[..length];
            if !chunk.trim().is_empty() {
                if let Some(message) = self.message {
                    if let Err(error) = transport.edit(chat, message, chunk).await {
                        let poll_failure = error.downcast_ref::<PollFailure>();
                        if poll_failure.is_some_and(PollFailure::is_message_not_modified) {
                            // Content already matches Telegram's message; do not duplicate.
                        } else if poll_failure.is_some_and(|failure| failure.status == 400) {
                            self.message = Some(transport.send(chat, chunk, None).await?);
                        } else {
                            return Err(error);
                        }
                    }
                } else {
                    self.message = Some(transport.send(chat, chunk, None).await?);
                }
            }
            if length == self.text.len() {
                break;
            }
            self.text.drain(..length);
            self.message = None;
        }
        self.changed = false;
        Ok(())
    }
}

fn chunk_end(text: &str, limit: usize) -> usize {
    let mut units = 0;
    for (at, character) in text.char_indices() {
        units += character.len_utf16();
        if units > limit {
            return at;
        }
    }
    text.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chunks_use_utf16_units_without_splitting_emoji() {
        assert_eq!(chunk_end("a🙂b", 2), 1);
        assert_eq!(chunk_end("a🙂b", 3), 5);
    }

    #[test]
    fn sanitize_error_for_telegram_strips_controls_and_redacts_secrets() {
        assert_eq!(
            sanitize_error_for_telegram("  Model\n\tbusy  "),
            "Model busy"
        );
        assert!(
            sanitize_error_for_telegram("Failed with Bearer secret-token-xyz")
                .contains("Authentication error")
        );
        assert!(
            sanitize_error_for_telegram("rayu_sk_live_12345 rejected")
                .contains("Authentication error")
        );
        assert!(
            sanitize_error_for_telegram(
                "Failed https://api.telegram.org/bot123456:ABCDEF1234567890abcdef1234/getUpdates"
            )
            .contains("Authentication error")
        );
        assert!(
            sanitize_error_for_telegram("invalid token 123456:ABCDEF1234567890abcdef1234")
                .contains("Authentication error")
        );
        assert_eq!(
            sanitize_error_for_telegram("Missing file /home/user/bot-project/main.rs"),
            "Missing file /home/user/bot-project/main.rs"
        );
        let long = "x".repeat(300);
        let out = sanitize_error_for_telegram(&long);
        assert!(out.ends_with("..."));
        assert!(out.len() <= 243);
    }

    #[test]
    fn subscribe_request_carries_linked_turn_product() {
        let _guard = crate::storage::lock_test_env();
        let temp = tempfile::tempdir().unwrap();
        crate::env::set_var("RAYU_HOME", temp.path());

        let mut link = crate::telegram_remote::Link::new(
            "rayu_clawbot".into(),
            rayucode_base::telegram::remote::Mode::Hosted {
                account: 42,
                auth_product: Some("desktop".into()),
            },
        );
        link.owner = Some(999);
        assert!(crate::telegram_remote::replace(None, Some(&link)).unwrap());

        let Request::Subscribe { client_product, .. } = subscribe_request("sess_1".into()) else {
            panic!("expected Request::Subscribe");
        };
        assert_eq!(client_product.as_deref(), Some("desktop"));

        crate::env::remove_var("RAYU_HOME");
    }

    #[test]
    fn format_turn_stopped_for_telegram_surfaces_limit_notice_instead_of_generic_error() {
        let notice = crate::protocol::TurnNotice {
            severity: crate::protocol::TurnNoticeSeverity::Limit,
            category: "pacing_limit".into(),
            reason: Some("weekly_limit".into()),
            title: "Weekly credit allowance reached".into(),
            message: "You've used this week's credit pacing allowance.".into(),
            scope: Some("personal".into()),
            reset_seconds: Some(172_800),
            transient: false,
            http_status: Some(429),
            request_id: Some("rv2_tg".into()),
            action_url: Some("https://rayucode.com/dashboard/plan".into()),
            secondary_url: None,
            model_code: None,
            credit_limit: None,
            can_enable_use_all_credits: true,
        };
        let rendered = format_turn_stopped_for_telegram(
            crate::protocol::TurnStopReason::LimitReached,
            "raw",
            Some(&notice),
        );
        assert!(
            rendered.starts_with("⏳ Weekly credit allowance reached"),
            "{rendered}"
        );
        assert!(rendered.contains("Resets in about 2 days."), "{rendered}");
        assert!(
            rendered.contains("https://rayucode.com/dashboard/plan"),
            "{rendered}"
        );
        assert!(
            !rendered.contains("Turn stopped due to an error"),
            "{rendered}"
        );
    }
}
