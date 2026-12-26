use super::truncate_split_messages;
use crate::agent::Agent;
use crate::protocol::ServerEvent;
use crate::session::Session;
use std::sync::Arc;
use std::time::Instant;
use tokio::sync::{Mutex, mpsc};

fn send_client_event(tx: &mpsc::UnboundedSender<ServerEvent>, event: ServerEvent) {
    if let Err(err) = tx.send(event) {
        crate::logging::debug(&format!("session_transfer client_event_tx closed: {err}"));
    }
}

pub(super) fn clone_split_session_with_boundary(
    parent_session_id: &str,
    live_parent: Option<&Session>,
    up_to_message_index: Option<usize>,
    up_to_message_id: Option<&str>,
) -> anyhow::Result<(String, String)> {
    // Keep the persisted snapshot authoritative, including while the parent is
    // busy. A brand-new Agent may not have saved anything yet, however. Only a
    // missing snapshot permits an in-memory fallback, never corrupt/unreadable
    // history or a session belonging to a different client.
    let parent = Session::load(parent_session_id).or_else(|error| {
        let missing = error
            .downcast_ref::<std::io::Error>()
            .is_some_and(|error| error.kind() == std::io::ErrorKind::NotFound);
        match live_parent.filter(|parent| missing && parent.id == parent_session_id) {
            Some(parent) => Ok(parent.clone()),
            None => Err(error),
        }
    })?;

    let sliced_messages =
        truncate_split_messages(&parent.messages, up_to_message_index, up_to_message_id)?;
    let mut child = Session::create(Some(parent_session_id.to_string()), None);
    child.replace_messages(sliced_messages);
    child.compaction = if up_to_message_index.is_some() || up_to_message_id.is_some() {
        parent
            .compaction
            .as_ref()
            .filter(|state| state.compacted_count <= child.messages.len())
            .cloned()
    } else {
        parent.compaction.clone()
    };
    child.keep_new_messages_complete();
    child.system_prompt = parent.system_prompt.clone();
    child.working_dir = parent.working_dir.clone();
    child.model = parent.model.clone();
    // Keep the same provider account. Replayed provider-native blocks (Anthropic
    // web search `encrypted_content`) are bound to the account that produced
    // them, and another account rejects the whole request with a 400.
    child.provider_key = parent.provider_key.clone();
    child.route_api_method = parent.route_api_method.clone();
    child.agent_model_overrides = parent.current_agent_model_overrides();
    child.subagent_model = parent.effective_subagent_model();
    child.status = crate::session::SessionStatus::Closed;
    // The parent agent keeps ownership of any in-flight request; tell the
    // forked agent so it treats the next prompt as fresh work instead of
    // continuing (and duplicating) the parent's current turn.
    child.append_fork_notice(parent_session_id, parent.display_name());
    child.save()?;

    crate::session_env::inherit_session_env(parent_session_id, &child.id);
    let name = child.display_name().to_string();
    Ok((child.id.clone(), name))
}

pub(super) fn transfer_active_messages(session: &Session) -> Vec<crate::message::Message> {
    let start = session
        .compaction
        .as_ref()
        .map(|state| state.compacted_count.min(session.messages.len()))
        .unwrap_or(0);
    session.messages[start..]
        .iter()
        .map(crate::session::StoredMessage::to_message)
        .collect()
}

pub(super) fn create_transfer_child_session(
    parent_session_id: &str,
    parent: &Session,
    compaction: Option<crate::session::StoredCompactionState>,
) -> anyhow::Result<(String, String)> {
    let mut todos = crate::todo::load_todos(parent_session_id)?;
    // Background tasks belong to the source session. A fresh session must
    // reassess those results, not inherit foreign task IDs or their wakes.
    for todo in &mut todos {
        todo.waiting_on.clear();
    }
    let mut child = Session::create(Some(parent_session_id.to_string()), None);
    child.messages.clear();
    child.compaction = compaction;
    child.system_prompt = parent.system_prompt.clone();
    child.working_dir = parent.working_dir.clone();
    child.model = parent.model.clone();
    child.provider_key = parent.provider_key.clone();
    child.route_api_method = parent.route_api_method.clone();
    child.agent_model_overrides = parent.current_agent_model_overrides();
    child.subagent_model = parent.effective_subagent_model();
    child.improve_mode = parent.improve_mode;
    child.autoreview_enabled = parent.autoreview_enabled;
    child.autojudge_enabled = parent.autojudge_enabled;
    child.is_canary = parent.is_canary;
    child.testing_build = parent.testing_build.clone();
    child.provider_session_id = None;
    child.status = crate::session::SessionStatus::Closed;
    child.save()?;
    crate::todo::save_todos(&child.id, &todos)?;
    crate::session_env::inherit_session_env(parent_session_id, &child.id);
    Ok((child.id.clone(), child.display_name().to_string()))
}

#[cfg(test)]
pub(in crate::server) async fn handle_split(
    id: u64,
    client_session_id: &str,
    agent: &Arc<Mutex<Agent>>,
    client_event_tx: &mpsc::UnboundedSender<ServerEvent>,
) {
    handle_split_with_boundary(id, client_session_id, None, None, agent, client_event_tx).await;
}

pub(in crate::server) async fn handle_split_with_boundary(
    id: u64,
    client_session_id: &str,
    up_to_message_index: Option<usize>,
    up_to_message_id: Option<String>,
    agent: &Arc<Mutex<Agent>>,
    client_event_tx: &mpsc::UnboundedSender<ServerEvent>,
) {
    let started = Instant::now();
    crate::logging::event_info(
        "SESSION_LIFECYCLE",
        vec![
            ("phase", "split_start".to_string()),
            ("request_id", id.to_string()),
            ("session_id", client_session_id.to_string()),
        ],
    );
    // Splitting must remain available during a streaming turn. Never await the
    // Agent lock: busy sessions can still fork their last persisted snapshot.
    let result = {
        let idle_agent = match agent.try_lock() {
            Ok(guard) => Some(guard),
            Err(err) => {
                crate::logging::debug(&format!("split session agent busy: {err}"));
                None
            }
        };
        clone_split_session_with_boundary(
            client_session_id,
            idle_agent.as_ref().map(|agent| agent.session_for_split()),
            up_to_message_index,
            up_to_message_id.as_deref(),
        )
    };
    let (new_session_id, new_session_name) = match result {
        Ok(result) => result,
        Err(e) => {
            crate::logging::event_warn(
                "SESSION_LIFECYCLE",
                vec![
                    ("phase", "split_error".to_string()),
                    ("request_id", id.to_string()),
                    ("session_id", client_session_id.to_string()),
                    ("error", crate::util::format_error_chain(&e)),
                    ("elapsed_ms", started.elapsed().as_millis().to_string()),
                ],
            );
            send_client_event(
                client_event_tx,
                ServerEvent::Error {
                    id,
                    message: format!("Failed to save split session: {e}"),
                    retry_after_secs: None,
                },
            );
            return;
        }
    };
    crate::logging::event_info(
        "SESSION_LIFECYCLE",
        vec![
            ("phase", "split_done".to_string()),
            ("request_id", id.to_string()),
            ("session_id", client_session_id.to_string()),
            ("new_session_id", new_session_id.clone()),
            ("elapsed_ms", started.elapsed().as_millis().to_string()),
        ],
    );

    send_client_event(
        client_event_tx,
        ServerEvent::SplitResponse {
            id,
            new_session_id,
            new_session_name,
        },
    );
}

pub(in crate::server) async fn handle_transfer(
    id: u64,
    client_session_id: &str,
    agent: &Arc<Mutex<Agent>>,
    client_event_tx: &mpsc::UnboundedSender<ServerEvent>,
) {
    let started = Instant::now();
    crate::logging::event_info(
        "SESSION_LIFECYCLE",
        vec![
            ("phase", "transfer_start".to_string()),
            ("request_id", id.to_string()),
            ("session_id", client_session_id.to_string()),
        ],
    );
    let parent = match Session::load(client_session_id) {
        Ok(session) => session,
        Err(error) => {
            crate::logging::event_warn(
                "SESSION_LIFECYCLE",
                vec![
                    ("phase", "transfer_load_error".to_string()),
                    ("request_id", id.to_string()),
                    ("session_id", client_session_id.to_string()),
                    ("error", crate::util::format_error_chain(&error)),
                    ("elapsed_ms", started.elapsed().as_millis().to_string()),
                ],
            );
            send_client_event(
                client_event_tx,
                ServerEvent::Error {
                    id,
                    message: format!("Failed to load session for transfer: {error}"),
                    retry_after_secs: None,
                },
            );
            return;
        }
    };

    let provider = {
        let agent_guard = agent.lock().await;
        agent_guard.provider_fork()
    };

    let transfer_compaction = match crate::compaction::build_transfer_compaction_state(
        provider,
        transfer_active_messages(&parent),
        parent.compaction.clone(),
    )
    .await
    {
        Ok(compaction) => compaction,
        Err(error) => {
            crate::logging::event_warn(
                "SESSION_LIFECYCLE",
                vec![
                    ("phase", "transfer_compaction_error".to_string()),
                    ("request_id", id.to_string()),
                    ("session_id", client_session_id.to_string()),
                    ("error", crate::util::format_error_chain(&error)),
                    ("elapsed_ms", started.elapsed().as_millis().to_string()),
                ],
            );
            send_client_event(
                client_event_tx,
                ServerEvent::Error {
                    id,
                    message: format!("Failed to compact session for transfer: {error}"),
                    retry_after_secs: None,
                },
            );
            return;
        }
    };

    let (new_session_id, new_session_name) =
        match create_transfer_child_session(client_session_id, &parent, transfer_compaction) {
            Ok(result) => result,
            Err(error) => {
                crate::logging::event_warn(
                    "SESSION_LIFECYCLE",
                    vec![
                        ("phase", "transfer_create_error".to_string()),
                        ("request_id", id.to_string()),
                        ("session_id", client_session_id.to_string()),
                        ("error", crate::util::format_error_chain(&error)),
                        ("elapsed_ms", started.elapsed().as_millis().to_string()),
                    ],
                );
                send_client_event(
                    client_event_tx,
                    ServerEvent::Error {
                        id,
                        message: format!("Failed to create transfer session: {error}"),
                        retry_after_secs: None,
                    },
                );
                return;
            }
        };
    crate::logging::event_info(
        "SESSION_LIFECYCLE",
        vec![
            ("phase", "transfer_done".to_string()),
            ("request_id", id.to_string()),
            ("session_id", client_session_id.to_string()),
            ("new_session_id", new_session_id.clone()),
            ("elapsed_ms", started.elapsed().as_millis().to_string()),
        ],
    );

    send_client_event(
        client_event_tx,
        ServerEvent::SplitResponse {
            id,
            new_session_id,
            new_session_name,
        },
    );
}
