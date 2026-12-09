use super::{
    SwarmEvent, SwarmEventType, SwarmMember, record_swarm_event, subscribe_session_to_channel,
    unsubscribe_session_from_channel,
};
use crate::protocol::{AgentInfo, ServerEvent, SwarmChannelInfo};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use tokio::sync::{RwLock, broadcast, mpsc};

const MAX_CHANNEL_NAME_BYTES: usize = 64;
const MAX_CHANNELS_PER_SWARM: usize = 64;
const MAX_CHANNELS_PER_SESSION: usize = 32;

fn validate_channel_name(channel: &str) -> Result<(), String> {
    if channel.is_empty() || channel.len() > MAX_CHANNEL_NAME_BYTES {
        return Err(format!(
            "Channel name must be between 1 and {MAX_CHANNEL_NAME_BYTES} characters."
        ));
    }
    if !channel
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err(format!(
            "Invalid channel name '{channel}': only ASCII letters, digits, '.', '_', and '-' are allowed."
        ));
    }
    Ok(())
}

type ChannelSubscriptions = Arc<RwLock<HashMap<String, HashMap<String, HashSet<String>>>>>;

async fn swarm_id_for_session(
    session_id: &str,
    swarm_members: &Arc<RwLock<HashMap<String, SwarmMember>>>,
) -> Option<String> {
    let members = swarm_members.read().await;
    members.get(session_id).and_then(|m| m.swarm_id.clone())
}

pub(super) async fn handle_comm_list_channels(
    id: u64,
    req_session_id: String,
    client_event_tx: &mpsc::UnboundedSender<ServerEvent>,
    swarm_members: &Arc<RwLock<HashMap<String, SwarmMember>>>,
    channel_subscriptions: &ChannelSubscriptions,
) {
    let swarm_id = swarm_id_for_session(&req_session_id, swarm_members).await;

    if let Some(swarm_id) = swarm_id {
        let channels = {
            let subs = channel_subscriptions.read().await;
            let mut channels: Vec<SwarmChannelInfo> = subs
                .get(&swarm_id)
                .map(|swarm_channels| {
                    swarm_channels
                        .iter()
                        .map(|(channel, members)| SwarmChannelInfo {
                            channel: channel.clone(),
                            member_count: members.len(),
                        })
                        .collect()
                })
                .unwrap_or_default();
            channels.sort_by(|left, right| left.channel.cmp(&right.channel));
            channels
        };

        let _ = client_event_tx.send(ServerEvent::CommChannels { id, channels });
    } else {
        let _ = client_event_tx.send(ServerEvent::Error {
            id,
            message: "Not in a swarm. Use a git repository to enable swarm features.".to_string(),
            retry_after_secs: None,
        });
    }
}

pub(super) async fn handle_comm_channel_members(
    id: u64,
    req_session_id: String,
    channel: String,
    client_event_tx: &mpsc::UnboundedSender<ServerEvent>,
    swarm_members: &Arc<RwLock<HashMap<String, SwarmMember>>>,
    channel_subscriptions: &ChannelSubscriptions,
) {
    let swarm_id = swarm_id_for_session(&req_session_id, swarm_members).await;

    if let Some(swarm_id) = swarm_id {
        let member_ids: Vec<String> = {
            let subs = channel_subscriptions.read().await;
            let mut ids: Vec<String> = subs
                .get(&swarm_id)
                .and_then(|swarm_channels| swarm_channels.get(&channel))
                .map(|members| members.iter().cloned().collect())
                .unwrap_or_default();
            ids.sort();
            ids
        };

        let members = swarm_members.read().await;
        let entries: Vec<AgentInfo> = member_ids
            .iter()
            .filter_map(|sid: &String| {
                members
                    .get(sid)
                    .filter(|member| member.swarm_id.as_deref() == Some(swarm_id.as_str()))
                    .map(|member| AgentInfo {
                        session_id: sid.clone(),
                        friendly_name: member.friendly_name.clone(),
                        files_touched: Vec::new(),
                        status: Some(member.status.clone()),
                        detail: member.detail.clone(),
                        role: Some(member.role.clone()),
                        is_headless: Some(member.is_headless),
                        report_back_to_session_id: member.report_back_to_session_id.clone(),
                        latest_completion_report: member.latest_completion_report.clone(),
                        live_attachments: Some(member.event_txs.len()),
                        status_age_secs: Some(member.last_status_change.elapsed().as_secs()),
                        last_activity_age_secs: crate::session_metrics::last_activity_age_secs(sid),
                        stalled_secs: super::swarm_watchdog::stalled_for_secs(sid),
                        ..Default::default()
                    })
            })
            .collect();

        let _ = client_event_tx.send(ServerEvent::CommMembers {
            id,
            members: entries,
        });
    } else {
        let _ = client_event_tx.send(ServerEvent::Error {
            id,
            message: "Not in a swarm. Use a git repository to enable swarm features.".to_string(),
            retry_after_secs: None,
        });
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "channel subscribe updates membership, delivery, and swarm event history together"
)]
pub(super) async fn handle_comm_subscribe_channel(
    id: u64,
    req_session_id: String,
    channel: String,
    client_event_tx: &mpsc::UnboundedSender<ServerEvent>,
    swarm_members: &Arc<RwLock<HashMap<String, SwarmMember>>>,
    channel_subscriptions: &ChannelSubscriptions,
    channel_subscriptions_by_session: &ChannelSubscriptions,
    event_history: &Arc<RwLock<std::collections::VecDeque<SwarmEvent>>>,
    event_counter: &Arc<std::sync::atomic::AtomicU64>,
    swarm_event_tx: &broadcast::Sender<SwarmEvent>,
) {
    if let Err(message) = validate_channel_name(&channel) {
        let _ = client_event_tx.send(ServerEvent::Error {
            id,
            message,
            retry_after_secs: None,
        });
        return;
    }

    let started = std::time::Instant::now();
    let swarm_id = swarm_id_for_session(&req_session_id, swarm_members).await;

    if let Some(swarm_id) = swarm_id {
        let limit_error: Option<String> = {
            let subs = channel_subscriptions.read().await;
            let reverse = channel_subscriptions_by_session.read().await;
            let swarm_channel_count = subs.get(&swarm_id).map(HashMap::len).unwrap_or(0);
            let channel_exists = subs
                .get(&swarm_id)
                .is_some_and(|channels| channels.contains_key(&channel));
            let session_channel_count = reverse
                .get(&req_session_id)
                .and_then(|swarms| swarms.get(&swarm_id))
                .map(HashSet::len)
                .unwrap_or(0);
            let already_subscribed = reverse
                .get(&req_session_id)
                .and_then(|swarms| swarms.get(&swarm_id))
                .is_some_and(|channels| channels.contains(&channel));
            if !channel_exists && swarm_channel_count >= MAX_CHANNELS_PER_SWARM {
                Some(format!(
                    "Swarm channel limit reached ({MAX_CHANNELS_PER_SWARM} channels per swarm)."
                ))
            } else if !already_subscribed && session_channel_count >= MAX_CHANNELS_PER_SESSION {
                Some(format!(
                    "Session channel subscription limit reached ({MAX_CHANNELS_PER_SESSION} channels per session)."
                ))
            } else {
                None
            }
        };
        if let Some(message) = limit_error {
            let _ = client_event_tx.send(ServerEvent::Error {
                id,
                message,
                retry_after_secs: None,
            });
            return;
        }
        crate::logging::event_info(
            "COMM_LIFECYCLE",
            vec![
                ("phase", "channel_subscribe_start".to_string()),
                ("request_id", id.to_string()),
                ("session_id", req_session_id.clone()),
                ("swarm_id", swarm_id.clone()),
                ("channel", channel.clone()),
            ],
        );
        subscribe_session_to_channel(
            &req_session_id,
            &swarm_id,
            &channel,
            channel_subscriptions,
            channel_subscriptions_by_session,
        )
        .await;

        record_swarm_event(
            event_history,
            event_counter,
            swarm_event_tx,
            req_session_id.clone(),
            None,
            Some(swarm_id.clone()),
            SwarmEventType::Notification {
                notification_type: "channel_subscribe".to_string(),
                message: channel.clone(),
                to_session: None,
                to_name: None,
                channel: Some(channel.clone()),
                tldr: None,
            },
        )
        .await;

        let _ = client_event_tx.send(ServerEvent::Done { id });
        crate::logging::event_info(
            "COMM_LIFECYCLE",
            vec![
                ("phase", "channel_subscribe_done".to_string()),
                ("request_id", id.to_string()),
                ("session_id", req_session_id),
                ("swarm_id", swarm_id),
                ("channel", channel),
                ("elapsed_ms", started.elapsed().as_millis().to_string()),
            ],
        );
    } else {
        crate::logging::event_warn(
            "COMM_LIFECYCLE",
            vec![
                ("phase", "channel_subscribe_error".to_string()),
                ("request_id", id.to_string()),
                ("session_id", req_session_id),
                ("channel", channel),
                ("error", "not_in_swarm".to_string()),
                ("elapsed_ms", started.elapsed().as_millis().to_string()),
            ],
        );
        let _ = client_event_tx.send(ServerEvent::Error {
            id,
            message: "Not in a swarm.".to_string(),
            retry_after_secs: None,
        });
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "channel unsubscribe updates membership, delivery, and swarm event history together"
)]
pub(super) async fn handle_comm_unsubscribe_channel(
    id: u64,
    req_session_id: String,
    channel: String,
    client_event_tx: &mpsc::UnboundedSender<ServerEvent>,
    swarm_members: &Arc<RwLock<HashMap<String, SwarmMember>>>,
    channel_subscriptions: &ChannelSubscriptions,
    channel_subscriptions_by_session: &ChannelSubscriptions,
    event_history: &Arc<RwLock<std::collections::VecDeque<SwarmEvent>>>,
    event_counter: &Arc<std::sync::atomic::AtomicU64>,
    swarm_event_tx: &broadcast::Sender<SwarmEvent>,
) {
    if let Err(message) = validate_channel_name(&channel) {
        let _ = client_event_tx.send(ServerEvent::Error {
            id,
            message,
            retry_after_secs: None,
        });
        return;
    }

    let started = std::time::Instant::now();
    let swarm_id = swarm_id_for_session(&req_session_id, swarm_members).await;

    if let Some(swarm_id) = swarm_id {
        let limit_error: Option<String> = {
            let subs = channel_subscriptions.read().await;
            let reverse = channel_subscriptions_by_session.read().await;
            let swarm_channel_count = subs.get(&swarm_id).map(HashMap::len).unwrap_or(0);
            let channel_exists = subs
                .get(&swarm_id)
                .is_some_and(|channels| channels.contains_key(&channel));
            let session_channel_count = reverse
                .get(&req_session_id)
                .and_then(|swarms| swarms.get(&swarm_id))
                .map(HashSet::len)
                .unwrap_or(0);
            let already_subscribed = reverse
                .get(&req_session_id)
                .and_then(|swarms| swarms.get(&swarm_id))
                .is_some_and(|channels| channels.contains(&channel));
            if !channel_exists && swarm_channel_count >= MAX_CHANNELS_PER_SWARM {
                Some(format!(
                    "Swarm channel limit reached ({MAX_CHANNELS_PER_SWARM} channels per swarm)."
                ))
            } else if !already_subscribed && session_channel_count >= MAX_CHANNELS_PER_SESSION {
                Some(format!(
                    "Session channel subscription limit reached ({MAX_CHANNELS_PER_SESSION} channels per session)."
                ))
            } else {
                None
            }
        };
        if let Some(message) = limit_error {
            let _ = client_event_tx.send(ServerEvent::Error {
                id,
                message,
                retry_after_secs: None,
            });
            return;
        }
        crate::logging::event_info(
            "COMM_LIFECYCLE",
            vec![
                ("phase", "channel_unsubscribe_start".to_string()),
                ("request_id", id.to_string()),
                ("session_id", req_session_id.clone()),
                ("swarm_id", swarm_id.clone()),
                ("channel", channel.clone()),
            ],
        );
        unsubscribe_session_from_channel(
            &req_session_id,
            &swarm_id,
            &channel,
            channel_subscriptions,
            channel_subscriptions_by_session,
        )
        .await;

        record_swarm_event(
            event_history,
            event_counter,
            swarm_event_tx,
            req_session_id.clone(),
            None,
            Some(swarm_id.clone()),
            SwarmEventType::Notification {
                notification_type: "channel_unsubscribe".to_string(),
                message: channel.clone(),
                to_session: None,
                to_name: None,
                channel: Some(channel.clone()),
                tldr: None,
            },
        )
        .await;

        let _ = client_event_tx.send(ServerEvent::Done { id });
        crate::logging::event_info(
            "COMM_LIFECYCLE",
            vec![
                ("phase", "channel_unsubscribe_done".to_string()),
                ("request_id", id.to_string()),
                ("session_id", req_session_id),
                ("swarm_id", swarm_id),
                ("channel", channel),
                ("elapsed_ms", started.elapsed().as_millis().to_string()),
            ],
        );
    } else {
        crate::logging::event_warn(
            "COMM_LIFECYCLE",
            vec![
                ("phase", "channel_unsubscribe_error".to_string()),
                ("request_id", id.to_string()),
                ("session_id", req_session_id),
                ("channel", channel),
                ("error", "not_in_swarm".to_string()),
                ("elapsed_ms", started.elapsed().as_millis().to_string()),
            ],
        );
        let _ = client_event_tx.send(ServerEvent::Error {
            id,
            message: "Not in a swarm.".to_string(),
            retry_after_secs: None,
        });
    }
}
