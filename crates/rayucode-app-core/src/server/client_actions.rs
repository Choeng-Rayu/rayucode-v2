#![cfg_attr(test, allow(clippy::items_after_test_module))]

use super::client_lifecycle::process_reserved_message_streaming_mpsc;
use super::{
    ClientConnectionInfo, SessionInterruptQueues, SwarmEvent, SwarmMember, SwarmState,
    VersionedPlan, broadcast_swarm_status, fanout_session_event, persist_swarm_state_for,
    queue_soft_interrupt_for_session, remove_session_channel_subscriptions,
    remove_session_from_swarm, swarm_id_for_session, truncate_detail, update_member_status,
};
use crate::agent::Agent;
use crate::protocol::{FeatureToggle, NotificationType, ServerEvent};
use crate::session::Session;
use crate::util::truncate_str;
use rayucode_agent_runtime::{SoftInterruptSource, StreamError};
use std::collections::{HashMap, HashSet};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Instant;
use tokio::process::Command;
use tokio::sync::{Mutex, RwLock, broadcast, mpsc};

use super::SessionAgents;
type ChannelSubscriptions = Arc<RwLock<HashMap<String, HashMap<String, HashSet<String>>>>>;

const INPUT_SHELL_MAX_OUTPUT_LEN: usize = 30_000;

fn derive_subagent_description(prompt: &str) -> String {
    let words: Vec<&str> = prompt.split_whitespace().take(4).collect();
    if words.is_empty() {
        "Manual subagent".to_string()
    } else {
        words.join(" ")
    }
}

#[path = "input_shell_output.rs"]
mod input_shell_output;
use input_shell_output::{build_input_shell_command, combine_input_shell_output};
pub(super) struct NotifySessionContext<'a> {
    pub sessions: &'a SessionAgents,
    pub soft_interrupt_queues: &'a SessionInterruptQueues,
    pub client_connections: &'a Arc<RwLock<HashMap<String, ClientConnectionInfo>>>,
    pub swarm_members: &'a Arc<RwLock<HashMap<String, SwarmMember>>>,
    pub swarms_by_id: &'a Arc<RwLock<HashMap<String, HashSet<String>>>>,
    pub event_history: &'a Arc<RwLock<std::collections::VecDeque<SwarmEvent>>>,
    pub event_counter: &'a Arc<std::sync::atomic::AtomicU64>,
    pub swarm_event_tx: &'a broadcast::Sender<SwarmEvent>,
    pub client_event_tx: &'a mpsc::UnboundedSender<ServerEvent>,
}

pub(super) async fn handle_notify_session(
    id: u64,
    session_id: String,
    message: String,
    ctx: NotifySessionContext<'_>,
) {
    let target_has_client = {
        let connections = ctx.client_connections.read().await;
        connections
            .values()
            .any(|connection| connection.session_id == session_id)
    };

    let ran_immediately = if target_has_client {
        super::live_turn::run_live_system_turn_if_idle(
            &session_id,
            &message,
            ctx.sessions,
            super::live_turn::LiveTurnSwarmContext::new(
                ctx.swarm_members,
                ctx.swarms_by_id,
                ctx.event_history,
                ctx.event_counter,
                ctx.swarm_event_tx,
            ),
        )
        .await
    } else {
        false
    };

    let notified = if ran_immediately {
        false
    } else {
        let members = ctx.swarm_members.read().await;
        if members.contains_key(&session_id) {
            drop(members);
            fanout_session_event(
                ctx.swarm_members,
                &session_id,
                ServerEvent::Notification {
                    from_session: "schedule".to_string(),
                    from_name: Some("scheduled task".to_string()),
                    notification_type: NotificationType::Message {
                        scope: Some("scheduled".to_string()),
                        channel: None,
                        tldr: None,
                    },
                    message: message.clone(),
                },
            )
            .await
                > 0
        } else {
            false
        }
    };

    let queued_interrupt = if ran_immediately {
        false
    } else {
        queue_soft_interrupt_for_session(
            &session_id,
            message.clone(),
            false,
            SoftInterruptSource::System,
            ctx.soft_interrupt_queues,
            ctx.sessions,
        )
        .await
    };

    if ran_immediately || notified || queued_interrupt {
        let _ = ctx.client_event_tx.send(ServerEvent::Done { id });
    } else {
        let _ = ctx.client_event_tx.send(ServerEvent::Error {
            id,
            message: format!("Session '{}' is not currently live", session_id),
            retry_after_secs: None,
        });
    }
}

/// A user pressed something in an agent applet: store its state, publish, then
/// resolve a waiting `applet` tool call or wake the agent like a notification.
pub(super) async fn handle_applet_action(
    id: u64,
    session_id: String,
    instance: String,
    action: rayucode_applet_types::Action,
    state: serde_json::Value,
    source_key: Option<String>,
    ctx: NotifySessionContext<'_>,
) {
    let stored = match crate::applets::set_state(&session_id, &instance, state) {
        Ok(stored) => stored,
        Err(error) => {
            let _ = ctx.client_event_tx.send(ServerEvent::Error {
                id,
                message: error.to_string(),
                retry_after_secs: None,
            });
            return;
        }
    };
    let (snapshot, inst) = stored;
    crate::tool::applet::publish(&session_id, snapshot);
    let message = crate::tool::applet::format_action_message(
        &instance,
        &inst.document.title,
        &action,
        &inst.document.state,
        source_key.as_deref(),
    );
    if crate::tool::applet::deliver_to_waiter(&session_id, &instance, message.clone()) {
        let _ = ctx.client_event_tx.send(ServerEvent::Done { id });
        return;
    }
    handle_notify_session(id, session_id, message, ctx).await;
}

/// The user closed an agent applet. No agent wake.
pub(super) fn handle_close_applet(
    id: u64,
    session_id: String,
    instance: String,
    client_event_tx: &mpsc::UnboundedSender<ServerEvent>,
) {
    match crate::applets::close(&session_id, &instance) {
        Ok((snapshot, _)) => {
            crate::tool::applet::publish(&session_id, snapshot);
            let _ = client_event_tx.send(ServerEvent::Done { id });
        }
        Err(error) => {
            let _ = client_event_tx.send(ServerEvent::Error {
                id,
                message: error.to_string(),
                retry_after_secs: None,
            });
        }
    }
}

pub(super) fn handle_input_shell(
    id: u64,
    command: String,
    agent: &Arc<Mutex<Agent>>,
    client_event_tx: &mpsc::UnboundedSender<ServerEvent>,
) {
    let agent = Arc::downgrade(agent);
    let tx = client_event_tx.clone();

    crate::runtime_activity::spawn(async move {
        let cwd = if let Some(agent_arc) = agent.upgrade() {
            let agent_guard = agent_arc.lock().await;
            agent_guard.working_dir().map(|dir| dir.to_string())
        } else {
            return;
        };

        let started = Instant::now();
        let mut cmd = build_input_shell_command(&command);
        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(dir) = cwd.as_ref() {
            cmd.current_dir(dir);
        }

        let result = match cmd.output().await {
            Ok(output) => {
                let (combined_output, truncated) =
                    combine_input_shell_output(&output.stdout, &output.stderr);
                crate::message::InputShellResult {
                    command,
                    cwd,
                    output: combined_output,
                    exit_code: output.status.code(),
                    duration_ms: started.elapsed().as_millis().min(u64::MAX as u128) as u64,
                    truncated,
                    failed_to_start: false,
                }
            }
            Err(error) => crate::message::InputShellResult {
                command,
                cwd,
                output: format!("Failed to run command: {}", error),
                exit_code: None,
                duration_ms: started.elapsed().as_millis().min(u64::MAX as u128) as u64,
                truncated: false,
                failed_to_start: true,
            },
        };

        let _ = tx.send(ServerEvent::InputShellResult { result });
        let _ = tx.send(ServerEvent::Done { id });
    });
}

fn normalize_saved_agent_model(model: Option<String>) -> Option<String> {
    let trimmed = model
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty() && !super::comm_session::is_clear_default_sentinel(value))?;
    if super::comm_session::is_inherit_sentinel(&trimmed) {
        Some("inherit".to_string())
    } else {
        Some(trimmed)
    }
}

/// Broadcast updated session agent-model overrides to every client attached to
/// `session_id` (falling back to `client_event_tx` if the session is not yet
/// registered in `swarm_members`).
pub(super) async fn broadcast_agent_models_changed(
    swarm_members: &Arc<RwLock<HashMap<String, SwarmMember>>>,
    session_id: &str,
    id: u64,
    overrides: crate::session::AgentModelOverrides,
    client_event_tx: Option<&mpsc::UnboundedSender<ServerEvent>>,
) {
    let event = ServerEvent::AgentModelsChanged {
        id,
        session_id: session_id.to_string(),
        overrides,
    };
    let delivered = fanout_session_event(swarm_members, session_id, event.clone()).await;
    if delivered == 0
        && let Some(tx) = client_event_tx
        && let Err(error) = tx.send(event)
    {
        crate::logging::debug(&format!(
            "Client disconnected before event delivery: {error}"
        ));
    }
}

/// Routing for future workers is metadata, so it can be updated during a turn.
pub(super) async fn set_session_agent_model(
    agent: &Arc<Mutex<Agent>>,
    session_id: &str,
    target: &str,
    model: Option<String>,
) -> anyhow::Result<crate::session::AgentModelOverrides> {
    let normalized = normalize_saved_agent_model(model);
    if let Ok(mut guard) = agent.try_lock() {
        guard.set_agent_model_override(target, normalized)?;
        Ok(guard.session_for_split().current_agent_model_overrides())
    } else {
        let mut session = Session::load_startup_stub(session_id)
            .unwrap_or_else(|_| Session::create_with_id(session_id.to_string(), None, None));
        session.set_agent_model_override(target, normalized)?;
        Ok(session.agent_model_overrides)
    }
}

/// Save a worker-model default in the server's own configuration, so remote
/// clients change the default that server-side workers actually use.
pub(super) async fn set_global_agent_model(
    agent: &Arc<Mutex<Agent>>,
    session_id: &str,
    target: &str,
    model: Option<String>,
) -> anyhow::Result<crate::session::AgentModelOverrides> {
    let normalized = normalize_saved_agent_model(model);
    crate::config::Config::set_agent_model_default(target, normalized.as_deref())?;
    // Report the session's current overrides so the client view stays exact.
    if let Ok(guard) = agent.try_lock() {
        Ok(guard.session_for_split().current_agent_model_overrides())
    } else {
        Ok(Session::load_startup_stub(session_id)
            .map(|s| s.current_agent_model_overrides())
            .unwrap_or_else(|_| Session::read_agent_model_overrides(session_id)))
    }
}

/// Legacy `Request::SetSubagentModel` boundary: writes into canonical
/// `agent_model_overrides["swarm"]` lock-free, synchronizes/clears legacy
/// `Session.subagent_model`, replies `Done { id }` for older clients, and
/// broadcasts `AgentModelsChanged` to all attached clients on this session.
pub(super) async fn handle_set_subagent_model(
    id: u64,
    session_id: &str,
    model: Option<String>,
    agent: &Arc<Mutex<Agent>>,
    swarm_members: &Arc<RwLock<HashMap<String, SwarmMember>>>,
    client_event_tx: &mpsc::UnboundedSender<ServerEvent>,
) {
    match set_session_agent_model(agent, session_id, "swarm", model).await {
        Ok(overrides) => {
            let _ = client_event_tx.send(ServerEvent::Done { id });
            broadcast_agent_models_changed(swarm_members, session_id, 0, overrides, None).await;
        }
        Err(error) => {
            let _ = client_event_tx.send(ServerEvent::Error {
                id,
                message: crate::util::format_error_chain(&error),
                retry_after_secs: None,
            });
        }
    }
}

/// Owned server swarm handles allowing detached human `/subagent` tasks to
/// invoke `spawn_human_subagent_direct` directly on the server without routing
/// back through the agent-facing `Request::CommSpawn` socket path.
#[derive(Clone)]
pub(super) struct OwnedSwarmControlContext {
    pub(super) sessions: super::SessionAgents,
    pub(super) global_session_id: Arc<RwLock<String>>,
    pub(super) provider_template: Arc<dyn crate::provider::Provider>,
    pub(super) mcp_pool: Arc<crate::mcp::SharedMcpPool>,
    pub(super) swarm_members: Arc<RwLock<HashMap<String, SwarmMember>>>,
    pub(super) swarms_by_id: Arc<RwLock<HashMap<String, HashSet<String>>>>,
    pub(super) swarm_coordinators: Arc<RwLock<HashMap<String, String>>>,
    pub(super) swarm_plans: Arc<RwLock<HashMap<String, VersionedPlan>>>,
    pub(super) channel_subscriptions: super::ChannelSubscriptions,
    pub(super) channel_subscriptions_by_session: super::ChannelSubscriptions,
    pub(super) event_history: Arc<RwLock<std::collections::VecDeque<super::SwarmEvent>>>,
    pub(super) event_counter: Arc<std::sync::atomic::AtomicU64>,
    pub(super) swarm_event_tx: tokio::sync::broadcast::Sender<super::SwarmEvent>,
    pub(super) soft_interrupt_queues: super::SessionInterruptQueues,
    pub(super) client_connections: Arc<RwLock<HashMap<String, super::ClientConnectionInfo>>>,
    pub(super) swarm_mutation_runtime: super::SwarmMutationRuntime,
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(super) fn handle_run_subagent(
    id: u64,
    prompt: String,
    subagent_type: String,
    model: Option<String>,
    session_id: Option<String>,
    agent: &Arc<Mutex<Agent>>,
    swarm_members: &Arc<RwLock<HashMap<String, SwarmMember>>>,
    client_event_tx: &mpsc::UnboundedSender<ServerEvent>,
) {
    handle_run_subagent_with_swarm_context(
        id,
        prompt,
        subagent_type,
        model,
        session_id,
        agent,
        swarm_members,
        None,
        client_event_tx,
    );
}

#[allow(clippy::too_many_arguments)]
pub(super) fn handle_run_subagent_with_swarm_context(
    id: u64,
    prompt: String,
    subagent_type: String,
    model: Option<String>,
    session_id: Option<String>,
    agent: &Arc<Mutex<Agent>>,
    swarm_members: &Arc<RwLock<HashMap<String, SwarmMember>>>,
    swarm_ctx: Option<OwnedSwarmControlContext>,
    client_event_tx: &mpsc::UnboundedSender<ServerEvent>,
) {
    let agent_weak = Arc::downgrade(agent);
    let swarm_members = Arc::clone(swarm_members);
    let tx = client_event_tx.clone();

    crate::runtime_activity::spawn(async move {
        let Some(agent) = agent_weak.upgrade() else {
            return;
        };
        let description = derive_subagent_description(&prompt);
        let tool_call_id = crate::id::new_id("call");
        let tool_name = "subagent".to_string();
        let continue_session_id = session_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        // Preserve user intent: only an explicit human `--model` travels as a
        // one-run override. Never prefill session/global defaults into `model`.
        let explicit_human_model = model
            .as_deref()
            .map(str::trim)
            .filter(|m| !m.is_empty())
            .map(str::to_string);
        let tool_input = serde_json::json!({
            "description": description,
            "prompt": prompt,
            "subagent_type": subagent_type,
            "model": explicit_human_model,
            "session_id": continue_session_id,
            "command": "/subagent",
        });

        let (
            turn_lease,
            message_id,
            registry,
            session_id,
            working_dir,
            shutdown_signal,
        ) = {
            let mut agent_guard =
                match tokio::time::timeout(std::time::Duration::from_millis(250), agent.lock())
                    .await
                {
                    Ok(guard) => guard,
                    Err(_) => {
                        let _ = tx.send(ServerEvent::Error {
                            id,
                            message: "Already processing a message".to_string(),
                            retry_after_secs: None,
                        });
                        return;
                    }
                };
            if Arc::strong_count(&agent) == 1 {
                return;
            }
            let turn_lease = match agent_guard.claim_server_turn() {
                Ok(lease) => lease,
                Err(error) => {
                    let _ = tx.send(ServerEvent::Error {
                        id,
                        message: error.to_string(),
                        retry_after_secs: None,
                    });
                    return;
                }
            };
            let message_id = match agent_guard.add_manual_tool_use(
                tool_call_id.clone(),
                tool_name.clone(),
                tool_input.clone(),
            ) {
                Ok(message_id) => message_id,
                Err(error) => {
                    let _ = tx.send(ServerEvent::Error {
                        id,
                        message: crate::util::format_error_chain(&error),
                        retry_after_secs: None,
                    });
                    return;
                }
            };
            (
                turn_lease,
                message_id,
                agent_guard.registry(),
                agent_guard.session_id().to_string(),
                agent_guard.working_dir().map(std::path::PathBuf::from),
                agent_guard.graceful_shutdown_signal(),
            )
        };
        // Drop the strong reference before executing the potentially long-running
        // subagent so disconnecting during execution does not pin the retired Agent.
        drop(agent);

        let label = if subagent_type.trim().is_empty() {
            "subagent".to_string()
        } else {
            subagent_type.trim().to_string()
        };

        shutdown_signal.reset_user_cancel();
        let _turn_cancel_guard =
            crate::turn_cancel_registry::register_active_turn(&session_id, shutdown_signal.clone());
        let events = super::state::TurnEventChannel::new(
            session_id.clone(),
            swarm_members,
            tx.clone(),
            &turn_lease,
        );
        let event_tx = events.sender();

        let _ = event_tx.send(ServerEvent::ToolStart {
            id: tool_call_id.clone(),
            name: tool_name.clone(),
        });
        let _ = event_tx.send(ServerEvent::ToolInput {
            id: Some(tool_call_id.clone()),
            delta: tool_input.to_string(),
        });
        let _ = event_tx.send(ServerEvent::ToolExec {
            id: tool_call_id.clone(),
            name: tool_name.clone(),
        });

        let subagent_guard = super::subagent_registry::register(
            tool_call_id.clone(),
            session_id.clone(),
            "subagent",
            description,
            subagent_type,
        );

        let started = Instant::now();
        let result = if let Some(swarm_ctx) = swarm_ctx {
            if let Some(target_sid) = continue_session_id {
                // Resume targets the existing worker directly without reselecting its model.
                let session_id_clone = session_id.clone();
                let prompt_clone = prompt.clone();
                match crate::runtime_activity::spawn(async move {
                    let (tx, mut rx) = mpsc::unbounded_channel();
                    super::client_comm_message::handle_comm_message(
                        0,
                        session_id_clone,
                        prompt_clone.clone(),
                        Some(target_sid.clone()),
                        None,
                        None,
                        Some(true),
                        None,
                        None,
                        false,
                        &tx,
                        &swarm_ctx.sessions,
                        &swarm_ctx.soft_interrupt_queues,
                        &swarm_ctx.swarm_members,
                        &swarm_ctx.swarms_by_id,
                        &swarm_ctx.channel_subscriptions,
                        &swarm_ctx.event_history,
                        &swarm_ctx.event_counter,
                        &swarm_ctx.swarm_event_tx,
                        &swarm_ctx.client_connections,
                    )
                    .await;
                    while let Ok(event) = rx.try_recv() {
                        if let ServerEvent::Error { message, .. } = event {
                            anyhow::bail!(message);
                        }
                    }
                    Ok(crate::tool::ToolOutput::new(format!(
                        "Direct message sent to {target_sid}: {prompt_clone}"
                    ))
                    .with_metadata(serde_json::json!({
                        "session_id": target_sid,
                        "resumed": true,
                    })))
                }) {
                    Some(handle) => match handle.await {
                        Ok(result) => result,
                        Err(error) => Err(anyhow::anyhow!("Tool task panicked: {}", error)),
                    },
                    None => Err(anyhow::anyhow!(
                        "Tool task was not admitted because the runtime is shutting down"
                    )),
                }
            } else {
                let working_dir_str = working_dir.as_ref().map(|d| d.display().to_string());
                let session_id_clone = session_id.clone();
                match crate::runtime_activity::spawn(async move {
                    let outcome = super::comm_session::spawn_human_subagent_direct(
                        &session_id_clone,
                        &label,
                        &prompt,
                        working_dir_str,
                        explicit_human_model,
                        None,
                        &swarm_ctx.sessions,
                        &swarm_ctx.global_session_id,
                        &swarm_ctx.provider_template,
                        &swarm_ctx.swarm_members,
                        &swarm_ctx.swarms_by_id,
                        &swarm_ctx.swarm_coordinators,
                        &swarm_ctx.swarm_plans,
                        &swarm_ctx.channel_subscriptions,
                        &swarm_ctx.channel_subscriptions_by_session,
                        &swarm_ctx.event_history,
                        &swarm_ctx.event_counter,
                        &swarm_ctx.swarm_event_tx,
                        &swarm_ctx.mcp_pool,
                        &swarm_ctx.soft_interrupt_queues,
                        &swarm_ctx.swarm_mutation_runtime,
                        &swarm_ctx.client_connections,
                    )
                    .await?;
                    Ok(crate::tool::ToolOutput::new(format!(
                        "Spawned new agent: {}",
                        outcome.session_id
                    ))
                    .with_metadata(serde_json::json!({
                        "session_id": outcome.session_id,
                    })))
                }) {
                    Some(handle) => match handle.await {
                        Ok(result) => result,
                        Err(error) => Err(anyhow::anyhow!("Tool task panicked: {}", error)),
                    },
                    None => Err(anyhow::anyhow!(
                        "Tool task was not admitted because the runtime is shutting down"
                    )),
                }
            }
        } else {
            let swarm_input = if let Some(target_sid) = continue_session_id {
                // Resume targets the existing worker directly without reselecting its model.
                serde_json::json!({
                    "action": "message",
                    "to_session": target_sid,
                    "message": prompt,
                    "wake": true,
                })
            } else {
                serde_json::json!({
                    "action": "spawn",
                    "label": label,
                    "prompt": prompt,
                    "model": explicit_human_model,
                })
            };
            let ctx = crate::tool::ToolContext {
                session_id: session_id.clone(),
                message_id,
                tool_call_id: tool_call_id.clone(),
                working_dir,
                stdin_request_tx: None,
                graceful_shutdown_signal: Some(shutdown_signal),
                execution_mode: crate::tool::ToolExecutionMode::Direct,
            };
            match crate::runtime_activity::spawn(async move {
                registry.execute("swarm", swarm_input, ctx).await
            }) {
                Some(handle) => match handle.await {
                    Ok(result) => result,
                    Err(error) => Err(anyhow::anyhow!("Tool task panicked: {}", error)),
                },
                None => Err(anyhow::anyhow!(
                    "Tool task was not admitted because the runtime is shutting down"
                )),
            }
        };
        let duration_ms = started.elapsed().as_millis().min(u64::MAX as u128) as u64;

        let terminal_event = match result {
            Ok(output) => {
                subagent_guard.finish("completed");
                let output_text = output.output.clone();
                let _ = event_tx.send(ServerEvent::ToolDone {
                    tool_duration_ms: Some(duration_ms),
                    id: tool_call_id.clone(),
                    name: tool_name,
                    output: output_text,
                    error: None,
                });
                if let Some(agent_arc) = agent_weak.upgrade() {
                    let persist = {
                        let mut agent_guard = agent_arc.lock().await;
                        agent_guard.add_manual_tool_result(tool_call_id, output, duration_ms)
                    };
                    match persist {
                        Ok(()) => ServerEvent::Done { id },
                        Err(error) => ServerEvent::Error {
                            id,
                            message: crate::util::format_error_chain(&error),
                            retry_after_secs: None,
                        },
                    }
                } else {
                    ServerEvent::Done { id }
                }
            }
            Err(error) => {
                subagent_guard.finish("failed");
                let error_msg = format!("Error: {}", error);
                let _ = event_tx.send(ServerEvent::ToolDone {
                    tool_duration_ms: Some(duration_ms),
                    id: tool_call_id.clone(),
                    name: tool_name,
                    output: error_msg.clone(),
                    error: Some(error_msg.clone()),
                });
                if let Some(agent_arc) = agent_weak.upgrade() {
                    let persist = {
                        let mut agent_guard = agent_arc.lock().await;
                        agent_guard.add_manual_tool_error(tool_call_id, error_msg, duration_ms)
                    };
                    match persist {
                        Ok(()) => ServerEvent::Done { id },
                        Err(persist_error) => ServerEvent::Error {
                            id,
                            message: crate::util::format_error_chain(&persist_error),
                            retry_after_secs: None,
                        },
                    }
                } else {
                    ServerEvent::Done { id }
                }
            }
        };
        let _ = event_tx.send(terminal_event);
        events.finish().await;
        drop(turn_lease);
    });
}

#[expect(
    clippy::too_many_arguments,
    reason = "set feature mutates agent state, persistence, swarm/session metadata, and client notifications together"
)]
pub(super) async fn handle_set_feature(
    id: u64,
    feature: FeatureToggle,
    enabled: bool,
    agent: &Arc<Mutex<Agent>>,
    client_session_id: &str,
    _friendly_name: &Option<String>,
    swarm_enabled: &mut bool,
    swarm_members: &Arc<RwLock<HashMap<String, SwarmMember>>>,
    swarms_by_id: &Arc<RwLock<HashMap<String, HashSet<String>>>>,
    swarm_coordinators: &Arc<RwLock<HashMap<String, String>>>,
    channel_subscriptions: &ChannelSubscriptions,
    channel_subscriptions_by_session: &ChannelSubscriptions,
    swarm_plans: &Arc<RwLock<HashMap<String, VersionedPlan>>>,
    client_event_tx: &mpsc::UnboundedSender<ServerEvent>,
) {
    match feature {
        FeatureToggle::Memory => {
            let mut agent_guard = agent.lock().await;
            agent_guard.set_memory_enabled(enabled);
            drop(agent_guard);
            if !enabled {
                crate::memory::clear_pending_memory(client_session_id);
            }
            crate::runtime_memory_log::emit_event(
                crate::runtime_memory_log::RuntimeMemoryLogEvent::new(
                    "memory_feature_toggled",
                    if enabled {
                        "memory_feature_enabled"
                    } else {
                        "memory_feature_disabled"
                    },
                )
                .with_session_id(client_session_id.to_string())
                .force_attribution(),
            );
            let _ = client_event_tx.send(ServerEvent::Done { id });
        }
        FeatureToggle::Autoreview => {
            let mut agent_guard = agent.lock().await;
            match agent_guard.set_autoreview_enabled(enabled) {
                Ok(()) => {
                    let _ = client_event_tx.send(ServerEvent::Done { id });
                }
                Err(error) => {
                    let _ = client_event_tx.send(ServerEvent::Error {
                        id,
                        message: crate::util::format_error_chain(&error),
                        retry_after_secs: None,
                    });
                }
            }
        }
        FeatureToggle::Autojudge => {
            let mut agent_guard = agent.lock().await;
            match agent_guard.set_autojudge_enabled(enabled) {
                Ok(()) => {
                    let _ = client_event_tx.send(ServerEvent::Done { id });
                }
                Err(error) => {
                    let _ = client_event_tx.send(ServerEvent::Error {
                        id,
                        message: crate::util::format_error_chain(&error),
                        retry_after_secs: None,
                    });
                }
            }
        }
        FeatureToggle::Swarm => {
            if *swarm_enabled == enabled {
                let _ = client_event_tx.send(ServerEvent::Done { id });
                return;
            }
            *swarm_enabled = enabled;

            let (old_swarm_id, working_dir) = {
                let mut members = swarm_members.write().await;
                if let Some(member) = members.get_mut(client_session_id) {
                    let old = member.swarm_id.clone();
                    let wd = member.working_dir.clone();
                    member.swarm_enabled = enabled;
                    if !enabled {
                        member.swarm_id = None;
                        member.role = "agent".to_string();
                    }
                    (old, wd)
                } else {
                    (None, None)
                }
            };

            if let Some(ref old_id) = old_swarm_id {
                remove_session_from_swarm(
                    client_session_id,
                    old_id,
                    swarm_members,
                    swarms_by_id,
                    swarm_coordinators,
                    swarm_plans,
                )
                .await;
                remove_session_channel_subscriptions(
                    client_session_id,
                    channel_subscriptions,
                    channel_subscriptions_by_session,
                )
                .await;
            }

            if enabled {
                let _ = working_dir;
                let new_swarm_id = swarm_id_for_session(client_session_id);
                if let Some(ref id) = new_swarm_id {
                    {
                        let mut swarms = swarms_by_id.write().await;
                        swarms
                            .entry(id.clone())
                            .or_insert_with(HashSet::new)
                            .insert(client_session_id.to_string());
                    }

                    {
                        let mut members = swarm_members.write().await;
                        if let Some(member) = members.get_mut(client_session_id) {
                            member.swarm_id = Some(id.clone());
                            member.role = "agent".to_string();
                        }
                    }

                    broadcast_swarm_status(id, swarm_members, swarms_by_id).await;
                    let swarm_state = SwarmState {
                        members: Arc::clone(swarm_members),
                        swarms_by_id: Arc::clone(swarms_by_id),
                        plans: Arc::clone(swarm_plans),
                        coordinators: Arc::clone(swarm_coordinators),
                    };
                    persist_swarm_state_for(id, &swarm_state).await;
                } else {
                    let _ = client_event_tx.send(ServerEvent::SwarmStatus {
                        members: Vec::new(),
                    });
                }
            } else {
                let _ = client_event_tx.send(ServerEvent::SwarmStatus {
                    members: Vec::new(),
                });
            }

            let _ = client_event_tx.send(ServerEvent::Done { id });
        }
    }
}

/// Bookmark or unbookmark the session. A save label is the name the user chose,
/// so it doubles as the session title and is announced like a rename.
pub(super) async fn handle_set_session_saved(
    id: u64,
    saved: bool,
    label: Option<String>,
    agent: &Arc<Mutex<Agent>>,
    client_session_id: &str,
    swarm_members: &Arc<RwLock<HashMap<String, SwarmMember>>>,
    client_event_tx: &mpsc::UnboundedSender<ServerEvent>,
) {
    let result = agent.lock().await.set_session_saved(saved, label.clone());
    if let Err(error) = result {
        let _ = client_event_tx.send(ServerEvent::Error {
            id,
            message: crate::util::format_error_chain(&error),
            retry_after_secs: None,
        });
        return;
    }
    crate::session_list_cache::invalidate();
    let label = label
        .as_deref()
        .map(str::trim)
        .filter(|label| !label.is_empty());
    if saved && label.is_some() {
        let (session_id, display_title) = {
            let agent = agent.lock().await;
            (
                agent.session_id().to_string(),
                agent.session_display_title_or_name(),
            )
        };
        broadcast_session_renamed(
            swarm_members,
            client_session_id,
            client_event_tx,
            ServerEvent::SessionRenamed {
                session_id,
                title: label.map(ToOwned::to_owned),
                display_title,
            },
        )
        .await;
    }
    let _ = client_event_tx.send(ServerEvent::Done { id });
}

async fn broadcast_session_renamed(
    swarm_members: &Arc<RwLock<HashMap<String, SwarmMember>>>,
    client_session_id: &str,
    client_event_tx: &mpsc::UnboundedSender<ServerEvent>,
    event: ServerEvent,
) -> usize {
    let ServerEvent::SessionRenamed { session_id, .. } = &event else {
        return 0;
    };
    let renamed_session_id = session_id.clone();
    let mut delivered =
        fanout_session_event(swarm_members, &renamed_session_id, event.clone()).await;
    if renamed_session_id != client_session_id {
        delivered += fanout_session_event(swarm_members, client_session_id, event.clone()).await;
    }
    if delivered == 0 {
        let _ = client_event_tx.send(event);
    }
    delivered
}

pub(super) async fn handle_rename_session(
    id: u64,
    title: Option<String>,
    agent: &Arc<Mutex<Agent>>,
    client_session_id: &str,
    swarm_members: &Arc<RwLock<HashMap<String, SwarmMember>>>,
    client_event_tx: &mpsc::UnboundedSender<ServerEvent>,
) {
    let started = Instant::now();
    let normalized_title = title
        .as_deref()
        .map(str::trim)
        .filter(|title| !title.is_empty())
        .map(ToOwned::to_owned);
    crate::logging::event_info(
        "SESSION_LIFECYCLE",
        vec![
            ("phase", "rename_start".to_string()),
            ("request_id", id.to_string()),
            ("session_id", client_session_id.to_string()),
            (
                "title_chars",
                normalized_title
                    .as_ref()
                    .map(|title| title.chars().count().to_string())
                    .unwrap_or_else(|| "0".to_string()),
            ),
        ],
    );

    let (renamed_session_id, display_title) = {
        let mut agent_guard = agent.lock().await;
        match agent_guard.rename_session_title(normalized_title.clone()) {
            Ok(display_title) => (agent_guard.session_id().to_string(), display_title),
            Err(error) => {
                crate::logging::event_warn(
                    "SESSION_LIFECYCLE",
                    vec![
                        ("phase", "rename_error".to_string()),
                        ("request_id", id.to_string()),
                        ("session_id", client_session_id.to_string()),
                        ("error", crate::util::format_error_chain(&error)),
                        ("elapsed_ms", started.elapsed().as_millis().to_string()),
                    ],
                );
                let _ = client_event_tx.send(ServerEvent::Error {
                    id,
                    message: crate::util::format_error_chain(&error),
                    retry_after_secs: None,
                });
                return;
            }
        }
    };

    crate::session_list_cache::invalidate();
    let event = ServerEvent::SessionRenamed {
        session_id: renamed_session_id.clone(),
        title: normalized_title,
        display_title,
    };
    let delivered =
        broadcast_session_renamed(swarm_members, client_session_id, client_event_tx, event).await;
    let _ = client_event_tx.send(ServerEvent::Done { id });
    crate::logging::event_info(
        "SESSION_LIFECYCLE",
        vec![
            ("phase", "rename_done".to_string()),
            ("request_id", id.to_string()),
            ("session_id", renamed_session_id),
            ("client_session_id", client_session_id.to_string()),
            ("delivered", delivered.to_string()),
            ("elapsed_ms", started.elapsed().as_millis().to_string()),
        ],
    );
}

pub(super) async fn handle_trigger_memory_extraction(
    id: u64,
    agent: &Arc<Mutex<Agent>>,
    client_event_tx: &mpsc::UnboundedSender<ServerEvent>,
) {
    let extraction = {
        let agent_guard = agent.lock().await;
        if !agent_guard.memory_enabled() {
            None
        } else {
            let transcript = agent_guard.build_transcript_for_extraction();
            if transcript.len() < 200 {
                None
            } else {
                Some((
                    transcript,
                    agent_guard.session_id().to_string(),
                    agent_guard.working_dir().map(|dir| dir.to_string()),
                ))
            }
        }
    };

    if let Some((transcript, session_id, working_dir)) = extraction {
        crate::memory_agent::trigger_final_extraction_with_dir(transcript, session_id, working_dir);
    }

    let _ = client_event_tx.send(ServerEvent::Done { id });
}

#[cfg(test)]
fn clone_split_session(
    parent_session_id: &str,
    live_parent: Option<&Session>,
) -> anyhow::Result<(String, String)> {
    clone_split_session_with_boundary(parent_session_id, live_parent, None, None)
}

pub(super) fn truncate_split_messages(
    messages: &[crate::session::StoredMessage],
    up_to_message_index: Option<usize>,
    up_to_message_id: Option<&str>,
) -> anyhow::Result<Vec<crate::session::StoredMessage>> {
    if let Some(target_id) = up_to_message_id.map(str::trim).filter(|id| !id.is_empty()) {
        let pos = messages
            .iter()
            .position(|msg| msg.id == target_id)
            .ok_or_else(|| anyhow::anyhow!("Fork boundary message `{target_id}` was not found"))?;
        return Ok(messages[..=pos].to_vec());
    }
    if let Some(idx) = up_to_message_index {
        if idx >= messages.len() {
            anyhow::bail!(
                "Fork boundary index {idx} out of range for session with {} message(s)",
                messages.len()
            );
        }
        return Ok(messages[..=idx].to_vec());
    }
    Ok(messages.to_vec())
}

fn clone_split_session_with_boundary(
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

fn transfer_active_messages(session: &Session) -> Vec<crate::message::Message> {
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

fn create_transfer_child_session(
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
pub(super) async fn handle_split(
    id: u64,
    client_session_id: &str,
    agent: &Arc<Mutex<Agent>>,
    client_event_tx: &mpsc::UnboundedSender<ServerEvent>,
) {
    handle_split_with_boundary(id, client_session_id, None, None, agent, client_event_tx).await;
}

pub(super) async fn handle_split_with_boundary(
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
        let idle_agent = agent.try_lock().ok();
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
            let _ = client_event_tx.send(ServerEvent::Error {
                id,
                message: format!("Failed to save split session: {e}"),
                retry_after_secs: None,
            });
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

    let _ = client_event_tx.send(ServerEvent::SplitResponse {
        id,
        new_session_id,
        new_session_name,
    });
}

pub(super) async fn handle_transfer(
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
            let _ = client_event_tx.send(ServerEvent::Error {
                id,
                message: format!("Failed to load session for transfer: {error}"),
                retry_after_secs: None,
            });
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
            let _ = client_event_tx.send(ServerEvent::Error {
                id,
                message: format!("Failed to compact session for transfer: {error}"),
                retry_after_secs: None,
            });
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
                let _ = client_event_tx.send(ServerEvent::Error {
                    id,
                    message: format!("Failed to create transfer session: {error}"),
                    retry_after_secs: None,
                });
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

    let _ = client_event_tx.send(ServerEvent::SplitResponse {
        id,
        new_session_id,
        new_session_name,
    });
}

#[cfg(test)]
#[path = "client_actions_tests.rs"]
mod tests;

/// Decide whether an idle live session still owes the model a continuation.
///
/// This is the live-session analog of `restored_session_was_interrupted`: a
/// session "would continue if resumed" when it has a pending reload-recovery
/// directive, when it carries reload-interruption markers, or when its last
/// model-visible message is a user/tool turn the assistant never answered
/// (e.g. the turn errored or the process was interrupted mid-generation).
fn live_session_owes_continuation(agent: &Agent) -> bool {
    // Never continue an empty/fresh session.
    if agent.visible_conversation_message_count() == 0 {
        return false;
    }

    if super::reload_recovery::peek_for_session(agent.session_id())
        .ok()
        .flatten()
        .map(|record| record.status == super::reload_recovery::ReloadRecoveryStatus::Pending)
        .unwrap_or(false)
    {
        return true;
    }

    if super::client_session::session_was_interrupted_by_reload(agent) {
        return true;
    }

    matches!(
        agent.last_visible_conversation_role(),
        Some(crate::message::Role::User)
    )
}

/// Continue every live, idle session that would auto-resume on a reload.
///
/// This is the on-demand equivalent of the post-reload recovery sweep: it walks
/// the currently-live sessions, and for each idle one that still owes the model
/// a continuation, injects the standard "continue where you left off" reminder
/// so the session picks back up without the user having to open each one.
#[expect(
    clippy::too_many_arguments,
    reason = "resuming live sessions needs session, swarm membership, and status event state"
)]
pub(super) async fn handle_resume_all_sessions(
    id: u64,
    sessions: &SessionAgents,
    swarm_members: &Arc<RwLock<HashMap<String, SwarmMember>>>,
    swarms_by_id: &Arc<RwLock<HashMap<String, HashSet<String>>>>,
    event_history: &Arc<RwLock<std::collections::VecDeque<SwarmEvent>>>,
    event_counter: &Arc<std::sync::atomic::AtomicU64>,
    swarm_event_tx: &broadcast::Sender<SwarmEvent>,
    client_event_tx: &mpsc::UnboundedSender<ServerEvent>,
) {
    // Snapshot live sessions (those with at least one live client attachment).
    let live_session_ids: Vec<String> = {
        let members = swarm_members.read().await;
        members
            .iter()
            .filter(|(_, member)| !member.event_txs.is_empty() || !member.event_tx.is_closed())
            .map(|(session_id, _)| session_id.clone())
            .collect()
    };

    let mut resumed_sessions: Vec<String> = Vec::new();
    let mut skipped = 0usize;

    for session_id in live_session_ids {
        let agent = {
            let guard = sessions.read().await;
            guard.get(&session_id).cloned()
        };
        let Some(agent) = agent else {
            continue;
        };

        // Only act on idle sessions; a busy session is already making progress.
        // The owned guard doubles as the turn reservation (#1152).
        let Ok(agent_guard) = Arc::clone(&agent).try_lock_owned() else {
            skipped += 1;
            continue;
        };

        if !live_session_owes_continuation(&agent_guard) {
            drop(agent_guard);
            skipped += 1;
            continue;
        }

        let reminder = match super::reload_recovery::pending_directive_for_session(&session_id) {
            Ok(Some(directive)) => directive.continuation_message,
            _ => crate::tool::selfdev::ReloadContext::interrupted_session_continuation_message(),
        };
        let display_name = agent_guard
            .session_short_name()
            .map(str::to_string)
            .unwrap_or_else(|| session_id[..8.min(session_id.len())].to_string());

        // Best-effort: record that the durable recovery intent was delivered.
        if let Err(error) = super::reload_recovery::mark_delivered_if_matching_continuation(
            &session_id,
            &reminder,
            "resume_all_sessions",
        ) {
            crate::logging::warn(&format!(
                "resume_all_sessions: failed to mark recovery intent delivered for {}: {}",
                session_id, error
            ));
        }

        super::live_turn::spawn_tracked_live_turn(
            &session_id,
            agent_guard,
            String::new(),
            Some(reminder),
            None,
            Some("resuming interrupted session".to_string()),
            super::live_turn::LiveTurnSwarmContext::new(
                swarm_members,
                swarms_by_id,
                event_history,
                event_counter,
                swarm_event_tx,
            ),
        )
        .await;

        resumed_sessions.push(display_name);
    }

    let resumed = resumed_sessions.len();
    let message = if resumed == 0 {
        "No interrupted sessions to resume. All live sessions are idle or already complete."
            .to_string()
    } else if resumed == 1 {
        format!("Resuming 1 interrupted session: {}.", resumed_sessions[0])
    } else {
        format!(
            "Resuming {} interrupted sessions: {}.",
            resumed,
            resumed_sessions.join(", ")
        )
    };

    crate::logging::info(&format!(
        "resume_all_sessions: resumed={} skipped={} sessions={:?}",
        resumed, skipped, resumed_sessions
    ));

    let _ = client_event_tx.send(ServerEvent::ResumeAllResult {
        id,
        resumed,
        skipped,
        resumed_sessions,
        message,
    });
}

pub(super) fn handle_compact(
    id: u64,
    agent: &Arc<Mutex<Agent>>,
    client_event_tx: &mpsc::UnboundedSender<ServerEvent>,
) {
    let agent_weak = Arc::downgrade(agent);
    let tx = client_event_tx.clone();
    crate::runtime_activity::spawn(async move {
        let Some(agent) = agent_weak.upgrade() else {
            return;
        };
        let mut agent_guard = agent.lock().await;
        if Arc::strong_count(&agent) == 1 {
            return;
        }
        let session_id = agent_guard.session_id().to_string();
        let (message, success) = agent_guard.request_manual_compaction();
        drop(agent_guard);
        drop(agent);

        if success {
            crate::runtime_memory_log::emit_event(
                crate::runtime_memory_log::RuntimeMemoryLogEvent::new(
                    "manual_compaction_requested",
                    "manual_compaction_started",
                )
                .with_session_id(session_id)
                .force_attribution(),
            );
        }

        let result = ServerEvent::CompactResult {
            id,
            message,
            success,
        };
        let _ = tx.send(result);
    });
}

pub(super) async fn handle_stdin_response(
    id: u64,
    request_id: String,
    input: String,
    stdin_responses: &Arc<Mutex<HashMap<String, tokio::sync::oneshot::Sender<String>>>>,
    client_event_tx: &mpsc::UnboundedSender<ServerEvent>,
) {
    if let Some(tx) = stdin_responses.lock().await.remove(&request_id) {
        let _ = tx.send(input);
    }
    let _ = client_event_tx.send(ServerEvent::Done { id });
}

pub(super) struct AgentTaskContext<'a> {
    pub(super) client_event_tx: &'a mpsc::UnboundedSender<ServerEvent>,
    pub(super) swarm_members: &'a Arc<RwLock<HashMap<String, SwarmMember>>>,
    pub(super) swarms_by_id: &'a Arc<RwLock<HashMap<String, HashSet<String>>>>,
    pub(super) event_history: &'a Arc<RwLock<std::collections::VecDeque<SwarmEvent>>>,
    pub(super) event_counter: &'a Arc<std::sync::atomic::AtomicU64>,
    pub(super) swarm_event_tx: &'a broadcast::Sender<SwarmEvent>,
}

pub(super) fn handle_agent_task(
    id: u64,
    task: String,
    client_session_id: &str,
    agent: &Arc<Mutex<Agent>>,
    ctx: &AgentTaskContext<'_>,
) {
    let session_id = client_session_id.to_string();
    let agent = Arc::clone(agent);
    let client_event_tx = ctx.client_event_tx.clone();
    let swarm_members = Arc::clone(ctx.swarm_members);
    let swarms_by_id = Arc::clone(ctx.swarms_by_id);
    let event_history = Arc::clone(ctx.event_history);
    let event_counter = Arc::clone(ctx.event_counter);
    let swarm_event_tx = ctx.swarm_event_tx.clone();
    let fallback_tx = ctx.client_event_tx.clone();

    if crate::runtime_activity::spawn_session(client_session_id, async move {
        let mut agent = match agent.try_lock() {
            Ok(guard) => guard,
            Err(_) if crate::turn_cancel_registry::has_active_turn(&session_id) => {
                let _ = client_event_tx.send(ServerEvent::Error {
                    id,
                    message: "Already processing a message".to_string(),
                    retry_after_secs: None,
                });
                return;
            }
            Err(_) => {
                match tokio::time::timeout(std::time::Duration::from_millis(250), agent.lock())
                    .await
                {
                    Ok(guard) => guard,
                    Err(_) => {
                        let _ = client_event_tx.send(ServerEvent::Error {
                            id,
                            message: "Already processing a message".to_string(),
                            retry_after_secs: None,
                        });
                        return;
                    }
                }
            }
        };
        let lease = match agent.claim_server_turn() {
            Ok(lease) => lease,
            Err(error) => {
                let _ = client_event_tx.send(ServerEvent::Error {
                    id,
                    message: error.to_string(),
                    retry_after_secs: None,
                });
                return;
            }
        };
        let events = super::state::TurnEventChannel::new(
            session_id.clone(),
            Arc::clone(&swarm_members),
            client_event_tx.clone(),
            &lease,
        );
        update_member_status(
            &session_id,
            "running",
            Some(truncate_detail(&task, 120)),
            &swarm_members,
            &swarms_by_id,
            Some(&event_history),
            Some(&event_counter),
            Some(&swarm_event_tx),
        )
        .await;

        let result = process_reserved_message_streaming_mpsc(
            &mut agent,
            &lease,
            &task,
            vec![],
            None,
            events.sender(),
        )
        .await;
        match result {
            Ok(()) => {
                update_member_status(
                    &session_id,
                    "completed",
                    None,
                    &swarm_members,
                    &swarms_by_id,
                    Some(&event_history),
                    Some(&event_counter),
                    Some(&swarm_event_tx),
                )
                .await;
                let _ = events.sender().send(ServerEvent::Done { id });
            }
            Err(e) => {
                update_member_status(
                    &session_id,
                    "failed",
                    Some(truncate_detail(&e.to_string(), 120)),
                    &swarm_members,
                    &swarms_by_id,
                    Some(&event_history),
                    Some(&event_counter),
                    Some(&swarm_event_tx),
                )
                .await;
                let retry_after_secs = e
                    .downcast_ref::<StreamError>()
                    .and_then(|stream_error| stream_error.retry_after_secs);
                let _ = events.sender().send(ServerEvent::Error {
                    id,
                    message: crate::util::format_error_chain(&e),
                    retry_after_secs,
                });
            }
        }
        drop(agent);
        events.finish().await;
        drop(lease);
    })
    .is_none()
    {
        let _ = fallback_tx.send(ServerEvent::Error {
            id,
            message: "Runtime is shutting down".to_string(),
            retry_after_secs: None,
        });
    }
}
