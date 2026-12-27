use super::swarm_mutation_state::{
    PersistedSwarmMutationResponse, SwarmMutationRuntime, begin_or_replay, finish_request,
    request_key,
};
use super::{
    SessionInterruptQueues, SharedContext, SwarmEvent, SwarmEventType, SwarmMember, SwarmState,
    VersionedPlan, broadcast_swarm_plan, fanout_session_event, persist_swarm_state_for,
    queue_soft_interrupt_for_session, record_swarm_event, summarize_plan_items,
};
use crate::plan::PlanItem;
use crate::protocol::{NotificationType, ServerEvent};
use rayucode_agent_runtime::SoftInterruptSource;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Instant;
use tokio::sync::{RwLock, broadcast, mpsc};

use super::SessionAgents;

/// Reject plans whose dependency graph contains a cycle. Cyclic items can never
/// become runnable (`summarize_plan_graph` parks them in `blocked_ids` forever),
/// so letting one into a live plan silently wedges all dependent work. Returns
/// a user-facing error naming the
/// cyclic item ids, or `None` when the graph is a valid DAG.
fn validate_plan_items_basic(items: &[PlanItem]) -> Option<String> {
    if items.len() > rayucode_plan::MAX_PLAN_ITEMS {
        return Some(format!(
            "Plan contains {} items, exceeding the per-swarm limit of {}.",
            items.len(),
            rayucode_plan::MAX_PLAN_ITEMS
        ));
    }
    let mut seen_ids = HashSet::with_capacity(items.len());
    for item in items {
        let trimmed = item.id.trim();
        if trimmed.is_empty() {
            return Some("Plan rejected: every plan item must have a non-empty id.".to_string());
        }
        if !seen_ids.insert(trimmed.to_string()) {
            return Some(format!(
                "Plan rejected: duplicate plan item id '{}'. Each item id must be unique.",
                item.id
            ));
        }
    }
    plan_cycle_error(items)
}

fn plan_cycle_error(items: &[PlanItem]) -> Option<String> {
    let cycle_ids = crate::plan::cycle_item_ids(items);
    if cycle_ids.is_empty() {
        return None;
    }
    Some(format!(
        "Plan rejected: dependency cycle among item(s): {}. Fix the blocked_by \
         edges so the plan forms a DAG, then propose again.",
        cycle_ids.join(", ")
    ))
}

#[expect(
    clippy::too_many_arguments,
    reason = "plan proposal updates sessions, swarm coordination, shared context, interrupts, and event history"
)]
pub(super) async fn handle_comm_propose_plan(
    id: u64,
    req_session_id: String,
    items: Vec<PlanItem>,
    client_event_tx: &mpsc::UnboundedSender<ServerEvent>,
    swarm_members: &Arc<RwLock<HashMap<String, SwarmMember>>>,
    swarms_by_id: &Arc<RwLock<HashMap<String, HashSet<String>>>>,
    shared_context: &Arc<RwLock<HashMap<String, HashMap<String, SharedContext>>>>,
    swarm_plans: &Arc<RwLock<HashMap<String, VersionedPlan>>>,
    swarm_coordinators: &Arc<RwLock<HashMap<String, String>>>,
    sessions: &SessionAgents,
    soft_interrupt_queues: &SessionInterruptQueues,
    event_history: &Arc<RwLock<std::collections::VecDeque<SwarmEvent>>>,
    event_counter: &Arc<std::sync::atomic::AtomicU64>,
    swarm_event_tx: &broadcast::Sender<SwarmEvent>,
    _swarm_mutation_runtime: &SwarmMutationRuntime,
) {
    let swarm_id = {
        let members = swarm_members.read().await;
        members
            .get(&req_session_id)
            .and_then(|member| member.swarm_id.clone())
    };

    let swarm_id = match swarm_id.as_ref() {
        Some(swarm_id) => swarm_id.clone(),
        None => {
            let _ = client_event_tx.send(ServerEvent::Error {
                id,
                message: "Not in a swarm.".to_string(),
                retry_after_secs: None,
            });
            return;
        }
    };

    let (from_name, coordinator_id) = {
        let members = swarm_members.read().await;
        let from_name = members
            .get(&req_session_id)
            .and_then(|member| member.friendly_name.clone());
        let coordinators = swarm_coordinators.read().await;
        let coordinator_id = coordinators.get(&swarm_id).cloned();
        (from_name, coordinator_id)
    };
    let from_label = from_name
        .clone()
        .unwrap_or_else(|| req_session_id.chars().take(8).collect());

    let Some(coordinator_id) = coordinator_id else {
        let _ = client_event_tx.send(ServerEvent::Error {
            id,
            message: "No coordinator for this swarm.".to_string(),
            retry_after_secs: None,
        });
        return;
    };

    if coordinator_id == req_session_id {
        if let Some(message) = validate_plan_items_basic(&items) {
            let _ = client_event_tx.send(ServerEvent::Error {
                id,
                message,
                retry_after_secs: None,
            });
            return;
        }
        let (version, participant_ids) = {
            let mut plans = swarm_plans.write().await;
            let plan = plans
                .entry(swarm_id.clone())
                .or_insert_with(VersionedPlan::new);
            plan.participants.insert(req_session_id.clone());
            // A lane plan is re-derived from the todo list on every launch;
            // keep the status and owner of lanes already in flight so the plan
            // mirrors the todos without forgetting running work.
            let mut items = items.clone();
            if !items.is_empty()
                && items
                    .iter()
                    .all(|item| item.id.starts_with(crate::todo::stages::LANE_ID_PREFIX))
            {
                for item in &mut items {
                    if let Some(previous) = plan.items.iter().find(|p| p.id == item.id) {
                        item.status = previous.status.clone();
                        item.assigned_to = previous.assigned_to.clone();
                    }
                }
            }
            for item in &items {
                if let Some(owner) = &item.assigned_to {
                    plan.participants.insert(owner.clone());
                }
            }
            plan.replace_items(items.clone());
            plan.version += 1;
            (plan.version, plan.participants.clone())
        };

        let notification_msg = format!(
            "Plan updated by {} ({} items, v{})",
            from_label,
            items.len(),
            version
        );
        let recipients: Vec<String> = {
            let members = swarm_members.read().await;
            participant_ids
                .into_iter()
                .filter(|sid| {
                    *sid != req_session_id
                        && members
                            .get(sid)
                            .is_some_and(|m| m.swarm_id.as_deref() == Some(swarm_id.as_str()))
                })
                .collect()
        };
        // Never hold swarm_members across the awaits below: fanout, persist,
        // and broadcast each manage their own lock scopes.
        for sid in &recipients {
            let _ = fanout_session_event(
                swarm_members,
                sid,
                ServerEvent::Notification {
                    from_session: req_session_id.clone(),
                    from_name: from_name.clone(),
                    notification_type: NotificationType::Message {
                        scope: Some("plan".to_string()),
                        channel: None,
                        tldr: None,
                    },
                    message: notification_msg.clone(),
                },
            )
            .await;
        }
        for sid in recipients {
            let _ = queue_soft_interrupt_for_session(
                &sid,
                notification_msg.clone(),
                false,
                SoftInterruptSource::System,
                soft_interrupt_queues,
                sessions,
            )
            .await;
        }

        let swarm_state = SwarmState {
            members: Arc::clone(swarm_members),
            swarms_by_id: Arc::clone(swarms_by_id),
            plans: Arc::clone(swarm_plans),
            coordinators: Arc::clone(swarm_coordinators),
        };
        persist_swarm_state_for(&swarm_id, &swarm_state).await;

        broadcast_swarm_plan(
            &swarm_id,
            Some("coordinator_direct_update".to_string()),
            swarm_plans,
            swarm_members,
            swarms_by_id,
        )
        .await;
        record_swarm_event(
            event_history,
            event_counter,
            swarm_event_tx,
            req_session_id.clone(),
            from_name.clone(),
            Some(swarm_id.clone()),
            SwarmEventType::PlanUpdate {
                swarm_id: swarm_id.clone(),
                item_count: items.len(),
            },
        )
        .await;

        let _ = client_event_tx.send(ServerEvent::Done { id });
        return;
    }

    // Non-coordinator proposal path. Reject oversized plans, duplicate IDs,
    // and internal cycles before storing.
    if let Some(message) = validate_plan_items_basic(&items) {
        let _ = client_event_tx.send(ServerEvent::Error {
            id,
            message,
            retry_after_secs: None,
        });
        return;
    }

    let proposal_key = format!("plan_proposal:{req_session_id}");
    let proposal_value = serde_json::to_string(&items).unwrap_or_else(|_| "[]".to_string());
    {
        let mut context = shared_context.write().await;
        let swarm_context = context.entry(swarm_id.clone()).or_insert_with(HashMap::new);
        let now = Instant::now();
        swarm_context.insert(
            proposal_key.clone(),
            SharedContext {
                key: proposal_key.clone(),
                value: proposal_value,
                from_session: req_session_id.clone(),
                from_name: from_name.clone(),
                created_at: now,
                updated_at: now,
            },
        );
    }
    record_swarm_event(
        event_history,
        event_counter,
        swarm_event_tx,
        req_session_id.clone(),
        from_name.clone(),
        Some(swarm_id.clone()),
        SwarmEventType::PlanProposal {
            swarm_id: swarm_id.clone(),
            proposer_session: req_session_id.clone(),
            item_count: items.len(),
        },
    )
    .await;

    super::swarm_board::open_proposal(
        &swarm_id,
        &req_session_id,
        &coordinator_id,
        &items,
        swarm_members,
    )
    .await;

    let summary = summarize_plan_items(&items, 3);
    let notification_msg = format!(
        "Plan proposal from {} ({} items). Summary: {}. Review with communicate read key '{}'.",
        from_label,
        items.len(),
        summary,
        proposal_key
    );

    let proposer_confirmation = "Plan proposal sent to coordinator (not yet applied).".to_string();
    let _ = fanout_session_event(
        swarm_members,
        &coordinator_id,
        ServerEvent::Notification {
            from_session: req_session_id.clone(),
            from_name: from_name.clone(),
            notification_type: NotificationType::Message {
                scope: Some("plan_proposal".to_string()),
                channel: None,
                tldr: None,
            },
            message: notification_msg.clone(),
        },
    )
    .await;
    let _ = fanout_session_event(
        swarm_members,
        &coordinator_id,
        ServerEvent::SwarmPlanProposal {
            swarm_id: swarm_id.clone(),
            proposer_session: req_session_id.clone(),
            proposer_name: from_name.clone(),
            items: items.clone(),
            summary: summary.clone(),
            proposal_key: proposal_key.clone(),
        },
    )
    .await;
    let _ = fanout_session_event(
        swarm_members,
        &req_session_id,
        ServerEvent::Notification {
            from_session: req_session_id.clone(),
            from_name: from_name.clone(),
            notification_type: NotificationType::Message {
                scope: Some("plan_proposal".to_string()),
                channel: None,
                tldr: None,
            },
            message: proposer_confirmation.clone(),
        },
    )
    .await;
    let _ = queue_soft_interrupt_for_session(
        &coordinator_id,
        notification_msg.clone(),
        false,
        SoftInterruptSource::System,
        soft_interrupt_queues,
        sessions,
    )
    .await;
    let _ = queue_soft_interrupt_for_session(
        &req_session_id,
        proposer_confirmation,
        false,
        SoftInterruptSource::System,
        soft_interrupt_queues,
        sessions,
    )
    .await;

    let _ = client_event_tx.send(ServerEvent::Done { id });
}

#[expect(
    clippy::too_many_arguments,
    reason = "plan approval updates sessions, swarm coordination, interrupts, and event history"
)]
pub(super) async fn handle_comm_approve_plan(
    id: u64,
    req_session_id: String,
    proposer_session: String,
    client_event_tx: &mpsc::UnboundedSender<ServerEvent>,
    swarm_members: &Arc<RwLock<HashMap<String, SwarmMember>>>,
    swarms_by_id: &Arc<RwLock<HashMap<String, HashSet<String>>>>,
    shared_context: &Arc<RwLock<HashMap<String, HashMap<String, SharedContext>>>>,
    swarm_plans: &Arc<RwLock<HashMap<String, VersionedPlan>>>,
    swarm_coordinators: &Arc<RwLock<HashMap<String, String>>>,
    sessions: &SessionAgents,
    soft_interrupt_queues: &SessionInterruptQueues,
    event_history: &Arc<RwLock<std::collections::VecDeque<SwarmEvent>>>,
    event_counter: &Arc<std::sync::atomic::AtomicU64>,
    swarm_event_tx: &broadcast::Sender<SwarmEvent>,
    swarm_mutation_runtime: &SwarmMutationRuntime,
) {
    let swarm_id = match require_coordinator_swarm(
        id,
        &req_session_id,
        "Only the coordinator can approve plan proposals.",
        client_event_tx,
        swarm_members,
        swarm_coordinators,
    )
    .await
    {
        Some(swarm_id) => swarm_id,
        None => return,
    };

    let mutation_key = request_key(
        &req_session_id,
        "approve_plan",
        &[swarm_id.clone(), proposer_session.clone()],
    );
    let Some(mutation_state) = begin_or_replay(
        swarm_mutation_runtime,
        &mutation_key,
        "approve_plan",
        &req_session_id,
        id,
        client_event_tx,
    )
    .await
    else {
        return;
    };

    let proposal_key = format!("plan_proposal:{proposer_session}");
    let proposal_entry = {
        let context = shared_context.read().await;
        context
            .get(&swarm_id)
            .and_then(|swarm_context| swarm_context.get(&proposal_key))
            .map(|entry| (entry.from_session.clone(), entry.value.clone()))
    };

    let proposal = match proposal_entry {
        Some((from_session, proposal)) if from_session == proposer_session => proposal,
        Some((from_session, _)) => {
            finish_request(
                swarm_mutation_runtime,
                &mutation_state,
                PersistedSwarmMutationResponse::Error {
                    message: format!(
                        "Plan proposal '{}' author '{}' does not match proposer '{}'",
                        proposal_key, from_session, proposer_session
                    ),
                    retry_after_secs: None,
                },
            )
            .await;
            return;
        }
        None => {
            finish_request(
                swarm_mutation_runtime,
                &mutation_state,
                PersistedSwarmMutationResponse::Error {
                    message: format!("No pending plan proposal from session '{proposer_session}'"),
                    retry_after_secs: None,
                },
            )
            .await;
            return;
        }
    };

    let items = match serde_json::from_str::<Vec<PlanItem>>(&proposal) {
        Ok(items) => items,
        Err(error) => {
            finish_request(
                swarm_mutation_runtime,
                &mutation_state,
                PersistedSwarmMutationResponse::Error {
                    message: format!(
                        "Pending plan proposal from '{proposer_session}' is malformed JSON: {error}"
                    ),
                    retry_after_secs: None,
                },
            )
            .await;
            return;
        }
    };

    // Validate item cap, duplicate IDs, and cycles atomically inside a single
    // `swarm_plans.write()` critical section so concurrent approvals cannot race
    // past the limit or introduce conflicting item IDs/cycles.
    let merge_result: Result<HashSet<String>, String> = {
        let mut plans = swarm_plans.write().await;
        let existing_items = plans
            .get(&swarm_id)
            .map(|plan| plan.items.clone())
            .unwrap_or_default();
        let merged_count = existing_items.len().saturating_add(items.len());
        if merged_count > rayucode_plan::MAX_PLAN_ITEMS {
            Err(format!(
                "Plan approval would contain {merged_count} items, exceeding the per-swarm limit of {}; finish or clear stale plan nodes first.",
                rayucode_plan::MAX_PLAN_ITEMS
            ))
        } else {
            let mut merged = existing_items;
            merged.extend(items.iter().cloned());
            if let Some(message) = validate_plan_items_basic(&merged) {
                Err(message)
            } else {
                let plan = plans
                    .entry(swarm_id.clone())
                    .or_insert_with(VersionedPlan::new);
                plan.items.extend(items.clone());
                plan.version += 1;
                plan.participants.insert(req_session_id.clone());
                plan.participants.insert(proposer_session.clone());
                for item in &items {
                    if let Some(owner) = &item.assigned_to {
                        plan.participants.insert(owner.clone());
                    }
                }
                Ok(plan.participants.clone())
            }
        }
    };

    let participant_ids = match merge_result {
        Ok(participants) => participants,
        Err(message) => {
            finish_request(
                swarm_mutation_runtime,
                &mutation_state,
                PersistedSwarmMutationResponse::Error {
                    message,
                    retry_after_secs: None,
                },
            )
            .await;
            return;
        }
    };

    {
        let mut context = shared_context.write().await;
        if let Some(swarm_context) = context.get_mut(&swarm_id) {
            swarm_context.remove(&proposal_key);
        }
    }

    super::swarm_board::close_proposal(
        &swarm_id,
        &req_session_id,
        &proposer_session,
        "The plan is accepted.",
        swarm_members,
    )
    .await;

    broadcast_swarm_plan(
        &swarm_id,
        Some("proposal_approved".to_string()),
        swarm_plans,
        swarm_members,
        swarms_by_id,
    )
    .await;
    record_swarm_event(
        event_history,
        event_counter,
        swarm_event_tx,
        req_session_id.clone(),
        None,
        Some(swarm_id.clone()),
        SwarmEventType::PlanUpdate {
            swarm_id: swarm_id.clone(),
            item_count: items.len(),
        },
    )
    .await;

    let coordinator_name = {
        let members = swarm_members.read().await;
        members
            .get(&req_session_id)
            .and_then(|member| member.friendly_name.clone())
    };

    let message = format!(
        "Plan approved by coordinator: {} items added from {}",
        items.len(),
        proposer_session
    );
    let recipients: Vec<String> = {
        let members = swarm_members.read().await;
        participant_ids
            .into_iter()
            .filter(|sid| {
                members
                    .get(sid)
                    .is_some_and(|m| m.swarm_id.as_deref() == Some(swarm_id.as_str()))
            })
            .collect()
    };
    for sid in &recipients {
        let _ = fanout_session_event(
            swarm_members,
            sid,
            ServerEvent::Notification {
                from_session: req_session_id.clone(),
                from_name: coordinator_name.clone(),
                notification_type: NotificationType::Message {
                    scope: Some("plan".to_string()),
                    channel: None,
                    tldr: None,
                },
                message: message.clone(),
            },
        )
        .await;
    }
    for sid in recipients {
        let _ = queue_soft_interrupt_for_session(
            &sid,
            message.clone(),
            false,
            SoftInterruptSource::System,
            soft_interrupt_queues,
            sessions,
        )
        .await;
    }

    let swarm_state = SwarmState {
        members: Arc::clone(swarm_members),
        swarms_by_id: Arc::clone(swarms_by_id),
        plans: Arc::clone(swarm_plans),
        coordinators: Arc::clone(swarm_coordinators),
    };
    persist_swarm_state_for(&swarm_id, &swarm_state).await;

    finish_request(
        swarm_mutation_runtime,
        &mutation_state,
        PersistedSwarmMutationResponse::Done,
    )
    .await;
}

#[expect(
    clippy::too_many_arguments,
    reason = "plan rejection updates sessions, swarm coordination, interrupts, and event history"
)]
pub(super) async fn handle_comm_reject_plan(
    id: u64,
    req_session_id: String,
    proposer_session: String,
    reason: Option<String>,
    client_event_tx: &mpsc::UnboundedSender<ServerEvent>,
    swarm_members: &Arc<RwLock<HashMap<String, SwarmMember>>>,
    shared_context: &Arc<RwLock<HashMap<String, HashMap<String, SharedContext>>>>,
    swarm_coordinators: &Arc<RwLock<HashMap<String, String>>>,
    sessions: &SessionAgents,
    soft_interrupt_queues: &SessionInterruptQueues,
    event_history: &Arc<RwLock<std::collections::VecDeque<SwarmEvent>>>,
    event_counter: &Arc<std::sync::atomic::AtomicU64>,
    swarm_event_tx: &broadcast::Sender<SwarmEvent>,
    swarm_mutation_runtime: &SwarmMutationRuntime,
) {
    let swarm_id = match require_coordinator_swarm(
        id,
        &req_session_id,
        "Only the coordinator can reject plan proposals.",
        client_event_tx,
        swarm_members,
        swarm_coordinators,
    )
    .await
    {
        Some(swarm_id) => swarm_id,
        None => return,
    };

    let mutation_key = request_key(
        &req_session_id,
        "reject_plan",
        &[
            swarm_id.clone(),
            proposer_session.clone(),
            reason.clone().unwrap_or_default(),
        ],
    );
    let Some(mutation_state) = begin_or_replay(
        swarm_mutation_runtime,
        &mutation_key,
        "reject_plan",
        &req_session_id,
        id,
        client_event_tx,
    )
    .await
    else {
        return;
    };

    let proposal_key = format!("plan_proposal:{proposer_session}");
    let proposal_exists = {
        let context = shared_context.read().await;
        context
            .get(&swarm_id)
            .and_then(|swarm_context| swarm_context.get(&proposal_key))
            .is_some()
    };

    if !proposal_exists {
        finish_request(
            swarm_mutation_runtime,
            &mutation_state,
            PersistedSwarmMutationResponse::Error {
                message: format!("No pending plan proposal from session '{proposer_session}'"),
                retry_after_secs: None,
            },
        )
        .await;
        return;
    }

    {
        let mut context = shared_context.write().await;
        if let Some(swarm_context) = context.get_mut(&swarm_id) {
            swarm_context.remove(&proposal_key);
        }
    }

    let answer = match reason.as_deref().map(str::trim).filter(|r| !r.is_empty()) {
        Some(reason) => format!("The plan is not accepted: {reason}"),
        None => "The plan is not accepted.".to_string(),
    };
    super::swarm_board::close_proposal(
        &swarm_id,
        &req_session_id,
        &proposer_session,
        &answer,
        swarm_members,
    )
    .await;

    let coordinator_name = {
        let members = swarm_members.read().await;
        members
            .get(&req_session_id)
            .and_then(|member| member.friendly_name.clone())
    };

    let proposer_exists = swarm_members
        .read()
        .await
        .get(&proposer_session)
        .is_some_and(|m| m.swarm_id.as_deref() == Some(swarm_id.as_str()));
    if proposer_exists {
        let reason_msg = reason
            .as_ref()
            .map(|reason| format!(": {reason}"))
            .unwrap_or_default();
        let message = format!("Your plan proposal was rejected by the coordinator{reason_msg}");
        let _ = fanout_session_event(
            swarm_members,
            &proposer_session,
            ServerEvent::Notification {
                from_session: req_session_id.clone(),
                from_name: coordinator_name.clone(),
                notification_type: NotificationType::Message {
                    scope: Some("dm".to_string()),
                    channel: None,
                    tldr: None,
                },
                message: message.clone(),
            },
        )
        .await;

        let _ = queue_soft_interrupt_for_session(
            &proposer_session,
            message,
            false,
            SoftInterruptSource::System,
            soft_interrupt_queues,
            sessions,
        )
        .await;
    }
    record_swarm_event(
        event_history,
        event_counter,
        swarm_event_tx,
        req_session_id.clone(),
        coordinator_name,
        Some(swarm_id.clone()),
        SwarmEventType::Notification {
            notification_type: "plan_rejected".to_string(),
            message: proposer_session.clone(),
            to_session: Some(proposer_session.clone()),
            to_name: None,
            channel: None,
            tldr: None,
        },
    )
    .await;

    finish_request(
        swarm_mutation_runtime,
        &mutation_state,
        PersistedSwarmMutationResponse::Done,
    )
    .await;
}

#[cfg(test)]
#[path = "comm_plan_tests.rs"]
mod tests;

async fn require_coordinator_swarm(
    id: u64,
    req_session_id: &str,
    permission_error: &str,
    client_event_tx: &mpsc::UnboundedSender<ServerEvent>,
    swarm_members: &Arc<RwLock<HashMap<String, SwarmMember>>>,
    swarm_coordinators: &Arc<RwLock<HashMap<String, String>>>,
) -> Option<String> {
    let (swarm_id, is_coordinator) = {
        let members = swarm_members.read().await;
        let swarm_id = members
            .get(req_session_id)
            .and_then(|member| member.swarm_id.clone());
        let is_coordinator = if let Some(ref swarm_id) = swarm_id {
            let coordinators = swarm_coordinators.read().await;
            coordinators
                .get(swarm_id)
                .map(|coordinator| coordinator == req_session_id)
                .unwrap_or(false)
        } else {
            false
        };
        (swarm_id, is_coordinator)
    };

    if !is_coordinator {
        let _ = client_event_tx.send(ServerEvent::Error {
            id,
            message: permission_error.to_string(),
            retry_after_secs: None,
        });
        return None;
    }

    match swarm_id {
        Some(swarm_id) => Some(swarm_id),
        None => {
            let _ = client_event_tx.send(ServerEvent::Error {
                id,
                message: "Not in a swarm.".to_string(),
                retry_after_secs: None,
            });
            None
        }
    }
}
