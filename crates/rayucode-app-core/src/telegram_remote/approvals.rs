use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use crate::safety::{PermissionRequest, Urgency, telegram};

pub(crate) const TICKET_PREFIX: &str = "rayu-internal-telegram:";
const TICKET_TTL_MS: i64 = 20_000;
const TOOLS: &[&str] = &[
    "read",
    "glob",
    "grep",
    "agentgrep",
    "bash",
    "write",
    "edit",
    "apply_patch",
    "patch",
    "ask_user",
    "propose_plan",
    "send_media",
];

fn active() -> &'static Mutex<HashMap<String, Uuid>> {
    static ACTIVE: OnceLock<Mutex<HashMap<String, Uuid>>> = OnceLock::new();
    ACTIVE.get_or_init(Default::default)
}

struct Scope(String);

impl Drop for Scope {
    fn drop(&mut self) {
        active()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&self.0);
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct TicketRecord {
    session: String,
    generation: Uuid,
    issued_ms: i64,
}

fn tickets_dir() -> Result<PathBuf> {
    let dir = crate::storage::rayu_dir()?.join("telegram-tickets");
    std::fs::create_dir_all(&dir)?;
    #[cfg(unix)]
    {
        let _ = rayucode_core::fs::set_directory_permissions_owner_only(&dir);
    }
    Ok(dir)
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

fn prune_expired_tickets(dir: &std::path::Path, now: i64) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let stale = std::fs::read_to_string(&path)
            .ok()
            .and_then(|raw| serde_json::from_str::<TicketRecord>(&raw).ok())
            .is_none_or(|record| now.saturating_sub(record.issued_ms) >= TICKET_TTL_MS);
        if stale {
            let _ = std::fs::remove_file(&path);
        }
    }
}

/// Issue a short-lived (20s), single-use turn admission ticket stored on disk
/// (`~/.rayu/telegram-tickets/<uuid>.json`, 0600) so the polling daemon can
/// authorize Telegram turns routed to another product daemon (Desktop/VS Code).
pub(crate) fn ticket(session: &str, generation: Uuid) -> String {
    let id = Uuid::new_v4();
    let key = format!("{TICKET_PREFIX}{id}");
    if let Ok(lock) = super::file_lock("telegram-tickets.lock")
        && lock.lock().is_ok()
        && let Ok(dir) = tickets_dir()
    {
        let now = now_ms();
        prune_expired_tickets(&dir, now);
        let record = TicketRecord {
            session: session.into(),
            generation,
            issued_ms: now,
        };
        let path = dir.join(format!("{id}.json"));
        let _ = crate::storage::write_json_secret(&path, &record);
    }
    key
}

pub(crate) fn is_ticket(reminder: &Option<String>) -> bool {
    reminder
        .as_deref()
        .is_some_and(|value| value.starts_with(TICKET_PREFIX))
}

pub(crate) fn take_ticket(reminder: &mut Option<String>, session: &str) -> Result<Option<Uuid>> {
    let Some(value) = reminder
        .as_deref()
        .filter(|value| value.starts_with(TICKET_PREFIX))
    else {
        return Ok(None);
    };
    let raw_id = value
        .strip_prefix(TICKET_PREFIX)
        .ok_or_else(|| anyhow::anyhow!("Expired Telegram turn authorization"))?;
    let id = Uuid::parse_str(raw_id)
        .map_err(|_| anyhow::anyhow!("Expired Telegram turn authorization"))?;
    let lock = super::file_lock("telegram-tickets.lock")?;
    lock.lock()?;
    let dir = tickets_dir()?;
    let path = dir.join(format!("{id}.json"));
    let ticket = std::fs::read_to_string(&path)
        .ok()
        .and_then(|raw| serde_json::from_str::<TicketRecord>(&raw).ok());
    // Single-use consume immediately under lock before validating expiry/session.
    let _ = std::fs::remove_file(&path);
    let now = now_ms();
    let ticket = ticket
        .filter(|record| {
            record.session == session
                && now >= record.issued_ms
                && now.saturating_sub(record.issued_ms) < TICKET_TTL_MS
        })
        .ok_or_else(|| anyhow::anyhow!("Expired Telegram turn authorization"))?;
    drop(lock);
    ensure!(
        super::load()?
            .is_some_and(|link| link.generation == ticket.generation && link.owner.is_some()),
        "Telegram link has closed"
    );
    *reminder = None;
    Ok(Some(ticket.generation))
}

pub(crate) async fn scope<T>(
    session: String,
    generation: Option<Uuid>,
    turn: impl Future<Output = T>,
) -> T {
    let _scope = generation.map(|generation| {
        active()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(session.clone(), generation);
        Scope(session)
    });
    turn.await
}

pub(super) fn remote_generation(session: &str) -> Option<Uuid> {
    active()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(session)
        .copied()
}

pub(crate) fn is_remote(session: &str) -> bool {
    remote_generation(session).is_some()
}

pub(crate) fn remote_tool_allowed(name: &str) -> bool {
    TOOLS.contains(&name)
}

struct Pending(String);

impl Drop for Pending {
    fn drop(&mut self) {
        telegram::remove(&self.0);
    }
}

pub(crate) fn interaction_definitions() -> [crate::message::ToolDefinition; 3] {
    fn definition(name: &str, description: &str) -> crate::message::ToolDefinition {
        crate::message::ToolDefinition::new(
            name,
            description,
            serde_json::json!({
                "type": "object", "additionalProperties": false, "required": ["text"],
                "properties": { "text": { "type": "string", "maxLength": 3000 } }
            }),
        )
    }
    [
        definition(
            "ask_user",
            "Ask a question and wait for the linked user to answer. Never ask for passwords or credentials.",
        ),
        definition(
            "propose_plan",
            "Present the implementation plan for user approval before starting work.",
        ),
        crate::message::ToolDefinition::new(
            "send_media",
            "Ask permission to send a PNG, JPEG, WebP, or MP4 from the current project to the linked Telegram chat.",
            serde_json::json!({ "type": "object", "additionalProperties": false, "required": ["path"],
                "properties": { "path": { "type": "string" } } }),
        ),
    ]
}

pub(crate) async fn interact(
    name: &str,
    input: Value,
    session: &str,
) -> Result<crate::tool::ToolOutput> {
    let text = input
        .get("text")
        .and_then(Value::as_str)
        .filter(|text| !text.trim().is_empty() && text.encode_utf16().count() <= 3000)
        .ok_or_else(|| anyhow::anyhow!("Expected text of up to 3,000 UTF-16 units"))?;
    let reason = if name == "ask_user" {
        "The agent is waiting for your answer."
    } else {
        "The agent is waiting for your decision on this plan."
    };
    let decision = wait_for_decision(name, text.to_owned(), session, reason).await?;
    let result = match (name, decision.approved, decision.message) {
        ("ask_user", true, Some(answer)) => format!("User answered: {answer}"),
        ("ask_user", _, _) => "The user declined to answer.".into(),
        (_, true, _) => {
            "The user approved this plan. Tool actions still require individual approval.".into()
        }
        (_, false, Some(reason)) => format!("The user declined the plan: {reason}"),
        (_, false, None) => "The user declined the plan.".into(),
    };
    Ok(crate::tool::ToolOutput::new(result))
}

pub(crate) async fn authorize_tool(name: &str, input: &Value, session: &str) -> Result<()> {
    ensure!(
        remote_tool_allowed(name),
        "This tool is unavailable on Telegram"
    );
    let decision = wait_for_decision(
        name,
        serde_json::to_string_pretty(input)?,
        session,
        "A Telegram turn requested this tool.",
    )
    .await?;
    ensure!(decision.approved, "The tool was denied");
    Ok(())
}

async fn wait_for_decision(
    action: &str,
    description: String,
    session: &str,
    rationale: &str,
) -> Result<crate::safety::Decision> {
    let generation =
        remote_generation(session).ok_or_else(|| anyhow::anyhow!("Telegram turn has closed"))?;
    let linked = || {
        super::load().is_ok_and(|link| {
            link.is_some_and(|link| {
                link.generation == generation && link.owner.is_some() && link.active_account()
            })
        })
    };
    ensure!(linked(), "Telegram link has closed");
    let id = telegram::new_id();
    let mut visible = String::with_capacity(description.len());
    for ch in description.chars() {
        if matches!(ch, '\u{200e}' | '\u{200f}' | '\u{061c}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        {
            visible.extend(ch.escape_unicode());
        } else {
            visible.push(ch);
        }
    }
    let request = PermissionRequest {
        id: id.clone(),
        action: action.into(),
        description: visible,
        rationale: rationale.into(),
        urgency: Urgency::Normal,
        wait: true,
        created_at: chrono::Utc::now(),
        context: Some(serde_json::json!({ "session_id": session })),
    };
    telegram::publish(&telegram::Approval {
        request,
        generation,
        decision: None,
    })?;
    let _pending = Pending(id.clone());
    tokio::time::timeout(Duration::from_secs(120), async {
        loop {
            ensure!(linked(), "Telegram link has closed");
            if let Some(decision) = telegram::read(&id)?.decision {
                return Ok(decision);
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    })
    .await
    .map_err(|_| anyhow::anyhow!("Telegram approval expired"))?
}
