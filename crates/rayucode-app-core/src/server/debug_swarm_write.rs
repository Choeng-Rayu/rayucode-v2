use super::{
    SharedContext, SwarmMember, SwarmState, VersionedPlan, broadcast_swarm_plan,
    fanout_session_event, persist_swarm_state_for,
};
use crate::plan::PlanItem;
use crate::protocol::{NotificationType, ServerEvent};
use anyhow::Result;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Instant;
use tokio::sync::RwLock;

pub(super) struct DebugSwarmWriteContext<'a> {
    pub(super) session_id: &'a Arc<RwLock<String>>,
    pub(super) swarm_members: &'a Arc<RwLock<HashMap<String, SwarmMember>>>,
    pub(super) swarms_by_id: &'a Arc<RwLock<HashMap<String, HashSet<String>>>>,
    pub(super) shared_context: &'a Arc<RwLock<HashMap<String, HashMap<String, SharedContext>>>>,
    pub(super) swarm_plans: &'a Arc<RwLock<HashMap<String, VersionedPlan>>>,
    pub(super) swarm_coordinators: &'a Arc<RwLock<HashMap<String, String>>>,
}

pub(super) async fn maybe_handle_swarm_write_command(
    cmd: &str,
    ctx: &DebugSwarmWriteContext<'_>,
) -> Result<Option<String>> {
    if cmd.starts_with("swarm:clear_coordinator:") {
        let swarm_id = cmd
            .strip_prefix("swarm:clear_coordinator:")
            .unwrap_or("")
            .trim();
        // Swarm member/coordinator mutations never nest these independent
        // locks. In particular, persistence reads coordinators again, so a
        // retained write guard here self-deadlocks the command.
        let removed = {
            let mut coordinators = ctx.swarm_coordinators.write().await;
            coordinators.remove(swarm_id).is_some()
        };
        if removed {
            {
                let mut members = ctx.swarm_members.write().await;
                for member in members.values_mut() {
                    if member.swarm_id.as_deref() == Some(swarm_id) && member.role == "coordinator"
                    {
                        member.role = "agent".to_string();
                    }
                }
            }
            let swarm_state = SwarmState {
                members: Arc::clone(ctx.swarm_members),
                swarms_by_id: Arc::clone(ctx.swarms_by_id),
                plans: Arc::clone(ctx.swarm_plans),
                coordinators: Arc::clone(ctx.swarm_coordinators),
            };
            persist_swarm_state_for(swarm_id, &swarm_state).await;
            return Ok(Some(format!(
                "Coordinator cleared for swarm '{}'. Any session can now self-promote.",
                swarm_id
            )));
        }
        return Err(anyhow::anyhow!(
            "No coordinator set for swarm '{}'",
            swarm_id
        ));
    }

    if cmd.starts_with("swarm:clear_plan:") {
        let swarm_id = cmd.strip_prefix("swarm:clear_plan:").unwrap_or("").trim();
        if swarm_id.is_empty() {
            return Err(anyhow::anyhow!(
                "swarm:clear_plan requires a swarm_id: swarm:clear_plan:<swarm_id>"
            ));
        }
        let removed = {
            let mut plans = ctx.swarm_plans.write().await;
            plans.remove(swarm_id)
        };
        let Some(removed) = removed else {
            return Err(anyhow::anyhow!("No plan found for swarm '{}'", swarm_id));
        };
        // Re-persist so the on-disk swarm state drops the plan too; otherwise
        // the next server restart resurrects it and every fresh session in
        // this working dir gets the stale plan graph pushed on subscribe.
        let swarm_state = SwarmState {
            members: Arc::clone(ctx.swarm_members),
            swarms_by_id: Arc::clone(ctx.swarms_by_id),
            plans: Arc::clone(ctx.swarm_plans),
            coordinators: Arc::clone(ctx.swarm_coordinators),
        };
        persist_swarm_state_for(swarm_id, &swarm_state).await;
        // Push the cleared state to attached clients. Without this, every
        // connected TUI keeps rendering (and holding resident) the old item
        // graph until its next reconnect; a 1.5k-item stale plan is ~650 KB
        // of JSON pinned per client. Version advances past the removed plan
        // so the client-side stale-regression guard accepts the update.
        let clear_event = ServerEvent::SwarmPlan {
            swarm_id: swarm_id.to_string(),
            version: removed.version.saturating_add(1),
            items: Vec::new(),
            participants: Vec::new(),
            reason: Some("plan_cleared".to_string()),
            summary: None,
        };
        let session_ids: Vec<String> = {
            let swarms = ctx.swarms_by_id.read().await;
            swarms
                .get(swarm_id)
                .map(|s| s.iter().cloned().collect())
                .unwrap_or_default()
        };
        for sid in session_ids {
            let _ = fanout_session_event(ctx.swarm_members, &sid, clear_event.clone()).await;
        }
        return Ok(Some(
            serde_json::json!({
                "swarm_id": swarm_id,
                "cleared_version": removed.version,
                "cleared_item_count": removed.items.len(),
            })
            .to_string(),
        ));
    }

    if cmd.starts_with("swarm:broadcast:") {
        let rest = cmd.strip_prefix("swarm:broadcast:").unwrap_or("").trim();
        let (target_swarm_id, message) = if let Some(space_idx) = rest.find(' ') {
            let potential_id = &rest[..space_idx];
            let msg = rest[space_idx + 1..].trim();
            if potential_id.contains('/') {
                (Some(potential_id.to_string()), msg.to_string())
            } else {
                (None, rest.to_string())
            }
        } else {
            (None, rest.to_string())
        };

        if message.is_empty() {
            return Err(anyhow::anyhow!("swarm:broadcast requires a message"));
        }

        let swarm_id = if let Some(id) = target_swarm_id {
            Some(id)
        } else {
            let members = ctx.swarm_members.read().await;
            let current_session = ctx.session_id.read().await;
            members
                .get(&*current_session)
                .and_then(|member| member.swarm_id.clone())
        };

        if let Some(swarm_id) = swarm_id {
            let current_session = ctx.session_id.read().await.clone();
            let member_ids: Option<Vec<String>> = {
                let swarms = ctx.swarms_by_id.read().await;
                swarms
                    .get(&swarm_id)
                    .map(|ids| ids.iter().cloned().collect())
            };
            let Some(member_ids) = member_ids else {
                return Err(anyhow::anyhow!("No members in swarm '{}'", swarm_id));
            };
            let (from_name, owned_member_ids) = {
                let members = ctx.swarm_members.read().await;
                let from_name = members
                    .get(&current_session)
                    .and_then(|member| member.friendly_name.clone());
                let owned: Vec<String> = member_ids
                    .into_iter()
                    .filter(|mid| {
                        members
                            .get(mid)
                            .is_some_and(|member| member.swarm_id.as_deref() == Some(swarm_id.as_str()))
                    })
                    .collect();
                (from_name, owned)
            };

            let mut sent_count = 0usize;
            for member_id in owned_member_ids {
                let notification = ServerEvent::Notification {
                    from_session: current_session.clone(),
                    from_name: from_name.clone(),
                    notification_type: NotificationType::Message {
                        scope: Some("broadcast".to_string()),
                        channel: None,
                        tldr: None,
                    },
                    message: message.clone(),
                };
                if fanout_session_event(ctx.swarm_members, &member_id, notification).await > 0 {
                    sent_count += 1;
                }
            }
            return Ok(Some(
                serde_json::json!({
                    "swarm_id": swarm_id,
                    "message": message,
                    "sent_to": sent_count,
                })
                .to_string(),
            ));
        }

        return Err(anyhow::anyhow!(
            "No swarm found. Specify swarm_id: swarm:broadcast:<swarm_id> <message>"
        ));
    }

    if cmd.starts_with("swarm:notify:") {
        let rest = cmd.strip_prefix("swarm:notify:").unwrap_or("").trim();
        if let Some(space_idx) = rest.find(' ') {
            let target_session = &rest[..space_idx];
            let message = rest[space_idx + 1..].trim();

            if message.is_empty() {
                return Err(anyhow::anyhow!("swarm:notify requires a message"));
            }

            let current_session = ctx.session_id.read().await.clone();
            let (from_name, target_name) = {
                let members = ctx.swarm_members.read().await;
                let from_name = members
                    .get(&current_session)
                    .and_then(|member| member.friendly_name.clone());
                let Some(target) = members.get(target_session) else {
                    return Err(anyhow::anyhow!("Unknown session '{}'", target_session));
                };
                (from_name, target.friendly_name.clone())
            };

            let notification = ServerEvent::Notification {
                from_session: current_session,
                from_name,
                notification_type: NotificationType::Message {
                    scope: Some("dm".to_string()),
                    channel: None,
                    tldr: None,
                },
                message: message.to_string(),
            };
            if fanout_session_event(ctx.swarm_members, target_session, notification).await > 0 {
                return Ok(Some(
                    serde_json::json!({
                        "sent_to": target_session,
                        "sent_to_name": target_name,
                        "message": message,
                    })
                    .to_string(),
                ));
            }
            return Err(anyhow::anyhow!("Failed to send notification"));
        }

        return Err(anyhow::anyhow!(
            "Usage: swarm:notify:<session_id> <message>"
        ));
    }

    if cmd.starts_with("swarm:set_context:") {
        let rest = cmd.strip_prefix("swarm:set_context:").unwrap_or("").trim();
        let parts: Vec<&str> = rest.splitn(3, ' ').collect();
        if parts.len() < 3 {
            return Err(anyhow::anyhow!(
                "Usage: swarm:set_context:<session_id> <key> <value>"
            ));
        }

        let acting_session = parts[0];
        let key = parts[1].to_string();
        let value = parts[2].to_string();
        if key.starts_with("plan_proposal:") || key.starts_with("__internal:") {
            return Err(anyhow::anyhow!(
                "Shared context key '{}' uses a reserved internal prefix.",
                key
            ));
        }

        let (swarm_id, friendly_name) = {
            let members = ctx.swarm_members.read().await;
            let swarm_id = members
                .get(acting_session)
                .and_then(|member| member.swarm_id.clone());
            let name = members
                .get(acting_session)
                .and_then(|member| member.friendly_name.clone());
            (swarm_id, name)
        };

        if let Some(swarm_id) = swarm_id {
            {
                let mut shared_ctx = ctx.shared_context.write().await;
                let swarm_ctx = shared_ctx
                    .entry(swarm_id.clone())
                    .or_insert_with(HashMap::new);
                let now = Instant::now();
                let created_at = swarm_ctx
                    .get(&key)
                    .map(|context| context.created_at)
                    .unwrap_or(now);
                swarm_ctx.insert(
                    key.clone(),
                    SharedContext {
                        key: key.clone(),
                        value: value.clone(),
                        from_session: acting_session.to_string(),
                        from_name: friendly_name.clone(),
                        created_at,
                        updated_at: now,
                    },
                );
            }

            let swarm_session_ids: Vec<String> = {
                let swarms = ctx.swarms_by_id.read().await;
                swarms
                    .get(&swarm_id)
                    .map(|sessions| sessions.iter().cloned().collect())
                    .unwrap_or_default()
            };
            let notify_targets: Vec<String> = {
                let members = ctx.swarm_members.read().await;
                swarm_session_ids
                    .into_iter()
                    .filter(|sid| sid != acting_session)
                    .filter(|sid| {
                        members
                            .get(sid)
                            .is_some_and(|m| m.swarm_id.as_deref() == Some(swarm_id.as_str()))
                    })
                    .collect()
            };
            for sid in &notify_targets {
                let _ = fanout_session_event(
                    ctx.swarm_members,
                    sid,
                    ServerEvent::Notification {
                        from_session: acting_session.to_string(),
                        from_name: friendly_name.clone(),
                        notification_type: NotificationType::SharedContext {
                            key: key.clone(),
                            value: value.clone(),
                        },
                        message: format!("Shared context: {} = {}", key, value),
                    },
                )
                .await;
            }

            return Ok(Some(
                serde_json::json!({
                    "swarm_id": swarm_id,
                    "key": key,
                    "value": value,
                    "from_session": acting_session,
                })
                .to_string(),
            ));
        }

        return Err(anyhow::anyhow!(
            "Session '{}' is not in a swarm",
            acting_session
        ));
    }

    if cmd.starts_with("swarm:approve_plan:") {
        let rest = cmd.strip_prefix("swarm:approve_plan:").unwrap_or("").trim();
        let parts: Vec<&str> = rest.splitn(2, ' ').collect();
        if parts.len() < 2 {
            return Err(anyhow::anyhow!(
                "Usage: swarm:approve_plan:<coordinator_session> <proposer_session>"
            ));
        }

        let coord_session = parts[0];
        let proposer_session = parts[1];

        let (swarm_id, is_coordinator) = {
            let members = ctx.swarm_members.read().await;
            let swarm_id = members
                .get(coord_session)
                .and_then(|member| member.swarm_id.clone());
            let is_coord = if let Some(ref swarm_id) = swarm_id {
                let coordinators = ctx.swarm_coordinators.read().await;
                coordinators
                    .get(swarm_id)
                    .map(|coordinator| coordinator == coord_session)
                    .unwrap_or(false)
            } else {
                false
            };
            (swarm_id, is_coord)
        };

        if !is_coordinator {
            return Err(anyhow::anyhow!(
                "Only the coordinator can approve plan proposals."
            ));
        }

        if let Some(swarm_id) = swarm_id {
            let proposal_key = format!("plan_proposal:{}", proposer_session);
            let proposal_entry = {
                let shared_ctx = ctx.shared_context.read().await;
                shared_ctx
                    .get(&swarm_id)
                    .and_then(|swarm_ctx| swarm_ctx.get(&proposal_key))
                    .map(|context| (context.from_session.clone(), context.value.clone()))
            };

            let proposal = match proposal_entry {
                None => {
                    return Err(anyhow::anyhow!(
                        "No pending plan proposal from session '{}'",
                        proposer_session
                    ));
                }
                Some((from_session, _)) if from_session != proposer_session => {
                    return Err(anyhow::anyhow!(
                        "Plan proposal '{}' author '{}' does not match proposer '{}'",
                        proposal_key,
                        from_session,
                        proposer_session
                    ));
                }
                Some((_, value)) => value,
            };

            let items = serde_json::from_str::<Vec<PlanItem>>(&proposal)
                .map_err(|_| anyhow::anyhow!("Failed to parse plan proposal as Vec<PlanItem>"))?;

            let version = {
                let mut plans = ctx.swarm_plans.write().await;
                let existing_items = plans
                    .get(&swarm_id)
                    .map(|plan| plan.items.clone())
                    .unwrap_or_default();
                let merged_count = existing_items.len().saturating_add(items.len());
                if merged_count > rayucode_plan::MAX_PLAN_ITEMS {
                    return Err(anyhow::anyhow!(
                        "Plan approval would contain {} items, exceeding the per-swarm limit of {}",
                        merged_count,
                        rayucode_plan::MAX_PLAN_ITEMS
                    ));
                }
                let mut merged = existing_items;
                merged.extend(items.iter().cloned());
                let mut seen_ids = HashSet::with_capacity(merged.len());
                for item in &merged {
                    let trimmed = item.id.trim();
                    if trimmed.is_empty() {
                        return Err(anyhow::anyhow!(
                            "Plan rejected: every plan item must have a non-empty id."
                        ));
                    }
                    if !seen_ids.insert(trimmed.to_string()) {
                        return Err(anyhow::anyhow!(
                            "Plan rejected: duplicate plan item id '{}'.",
                            item.id
                        ));
                    }
                }
                let cycle_ids = crate::plan::cycle_item_ids(&merged);
                if !cycle_ids.is_empty() {
                    return Err(anyhow::anyhow!(
                        "Plan rejected: dependency cycle among item(s): {}",
                        cycle_ids.join(", ")
                    ));
                }
                let versioned_plan = plans
                    .entry(swarm_id.clone())
                    .or_insert_with(VersionedPlan::new);
                versioned_plan.items.extend(items.clone());
                versioned_plan.version += 1;
                versioned_plan
                    .participants
                    .insert(coord_session.to_string());
                versioned_plan
                    .participants
                    .insert(proposer_session.to_string());
                for item in &items {
                    if let Some(owner) = &item.assigned_to {
                        versioned_plan.participants.insert(owner.clone());
                    }
                }
                versioned_plan.version
            };
            {
                let mut shared_ctx = ctx.shared_context.write().await;
                if let Some(swarm_ctx) = shared_ctx.get_mut(&swarm_id) {
                    swarm_ctx.remove(&proposal_key);
                }
            }
            let swarm_state = SwarmState {
                members: Arc::clone(ctx.swarm_members),
                swarms_by_id: Arc::clone(ctx.swarms_by_id),
                plans: Arc::clone(ctx.swarm_plans),
                coordinators: Arc::clone(ctx.swarm_coordinators),
            };
            persist_swarm_state_for(&swarm_id, &swarm_state).await;
            broadcast_swarm_plan(
                &swarm_id,
                Some("proposal_approved".to_string()),
                ctx.swarm_plans,
                ctx.swarm_members,
                ctx.swarms_by_id,
            )
            .await;
            return Ok(Some(
                serde_json::json!({
                    "approved": true,
                    "items_added": items.len(),
                    "plan_version": version,
                    "swarm_id": swarm_id,
                })
                .to_string(),
            ));
        }

        return Err(anyhow::anyhow!("Not in a swarm."));
    }

    if cmd.starts_with("swarm:reject_plan:") {
        let rest = cmd.strip_prefix("swarm:reject_plan:").unwrap_or("").trim();
        let parts: Vec<&str> = rest.splitn(3, ' ').collect();
        if parts.len() < 2 {
            return Err(anyhow::anyhow!(
                "Usage: swarm:reject_plan:<coordinator_session> <proposer_session> [reason]"
            ));
        }

        let coord_session = parts[0];
        let proposer_session = parts[1];
        let reason = if parts.len() >= 3 {
            Some(parts[2].to_string())
        } else {
            None
        };

        let (swarm_id, is_coordinator) = {
            let members = ctx.swarm_members.read().await;
            let swarm_id = members
                .get(coord_session)
                .and_then(|member| member.swarm_id.clone());
            let is_coord = if let Some(ref swarm_id) = swarm_id {
                let coordinators = ctx.swarm_coordinators.read().await;
                coordinators
                    .get(swarm_id)
                    .map(|coordinator| coordinator == coord_session)
                    .unwrap_or(false)
            } else {
                false
            };
            (swarm_id, is_coord)
        };

        if !is_coordinator {
            return Err(anyhow::anyhow!(
                "Only the coordinator can reject plan proposals."
            ));
        }

        if let Some(swarm_id) = swarm_id {
            let proposal_key = format!("plan_proposal:{}", proposer_session);
            let proposal_exists = {
                let shared_ctx = ctx.shared_context.read().await;
                shared_ctx
                    .get(&swarm_id)
                    .and_then(|swarm_ctx| swarm_ctx.get(&proposal_key))
                    .is_some()
            };

            if !proposal_exists {
                return Err(anyhow::anyhow!(
                    "No pending plan proposal from session '{}'",
                    proposer_session
                ));
            }

            {
                let mut shared_ctx = ctx.shared_context.write().await;
                if let Some(swarm_ctx) = shared_ctx.get_mut(&swarm_id) {
                    swarm_ctx.remove(&proposal_key);
                }
            }
            let reason_msg = reason
                .as_ref()
                .map(|reason| format!(": {}", reason))
                .unwrap_or_default();
            return Ok(Some(
                serde_json::json!({
                    "rejected": true,
                    "proposer_session": proposer_session,
                    "reason": reason_msg,
                    "swarm_id": swarm_id,
                })
                .to_string(),
            ));
        }

        return Err(anyhow::anyhow!("Not in a swarm."));
    }

    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    struct EnvGuard {
        _lock: std::sync::MutexGuard<'static, ()>,
        runtime: Option<std::ffi::OsString>,
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            if let Some(value) = self.runtime.take() {
                crate::env::set_var("RAYU_RUNTIME_DIR", value);
            } else {
                crate::env::remove_var("RAYU_RUNTIME_DIR");
            }
        }
    }

    fn isolated_runtime(dir: &tempfile::TempDir) -> EnvGuard {
        let lock = crate::storage::lock_test_env();
        let runtime = std::env::var_os("RAYU_RUNTIME_DIR");
        crate::env::set_var("RAYU_RUNTIME_DIR", dir.path());
        EnvGuard {
            _lock: lock,
            runtime,
        }
    }

    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn clear_coordinator_releases_coordinator_lock_before_waiting_for_members() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let _env = isolated_runtime(&dir);
        let session_id = Arc::new(RwLock::new("session-1".to_string()));
        let swarm_members = Arc::new(RwLock::new(HashMap::new()));
        let swarms_by_id = Arc::new(RwLock::new(HashMap::new()));
        let shared_context = Arc::new(RwLock::new(HashMap::new()));
        let swarm_plans = Arc::new(RwLock::new(HashMap::new()));
        let swarm_coordinators = Arc::new(RwLock::new(HashMap::from([(
            "swarm-lock-order".to_string(),
            "session-1".to_string(),
        )])));
        let ctx = DebugSwarmWriteContext {
            session_id: &session_id,
            swarm_members: &swarm_members,
            swarms_by_id: &swarms_by_id,
            shared_context: &shared_context,
            swarm_plans: &swarm_plans,
            swarm_coordinators: &swarm_coordinators,
        };

        // Force the command to wait at members.write(). A safe path must not
        // retain coordinators.write() while it waits for that independent lock.
        let members_gate = swarm_members.write().await;
        let command =
            maybe_handle_swarm_write_command("swarm:clear_coordinator:swarm-lock-order", &ctx);
        tokio::pin!(command);
        tokio::select! {
            result = &mut command => panic!("command unexpectedly completed: {result:?}"),
            _ = tokio::time::sleep(Duration::from_millis(20)) => {}
        }

        let coordinators =
            tokio::time::timeout(Duration::from_millis(100), swarm_coordinators.read())
                .await
                .expect("coordinator lock was retained while waiting for members");
        assert!(!coordinators.contains_key("swarm-lock-order"));
        drop(coordinators);

        drop(members_gate);
        let response = tokio::time::timeout(Duration::from_secs(1), &mut command)
            .await
            .expect("clear coordinator self-deadlocked")
            .expect("command failed")
            .expect("command was not handled");
        assert!(response.contains("Coordinator cleared"));
    }
}
