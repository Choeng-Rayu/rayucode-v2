//! Pushes what happens in the project to one connected client.

use crate::bus::{Bus, BusEvent};
use crate::protocol::ServerEvent;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::sync::mpsc;

const ACTIVITY_DEBOUNCE_MS: u64 = 500;
const ACTIVITY_FALLBACK_TICK_SECS: u64 = 2;

fn summary_has_noteworthy_activity(summary: &crate::protocol::ProjectActivitySummary) -> bool {
    summary.active_agents > 0
        || summary.total_agents > 1
        || summary.running_bg_tasks > 0
        || summary.active_watchers > 0
        || summary.active_runners > 0
        || summary.attention_count > 0
        || summary.active_runtime_note.is_some()
}

fn snapshots_semantically_equal(
    a: &crate::protocol::ProjectActivitySnapshot,
    b: &crate::protocol::ProjectActivitySnapshot,
) -> bool {
    a.project_root == b.project_root
        && a.branch == b.branch
        && a.summary == b.summary
        && a.my_swarm_members == b.my_swarm_members
        && a.subagents == b.subagents
        && a.peer_sessions == b.peer_sessions
        && a.swarm_plans == b.swarm_plans
        && a.background_tasks == b.background_tasks
        && a.runners == b.runners
        && a.plan_proposals == b.plan_proposals
}

/// Keeps one connection informed about its project: always with the counts for
/// the line under the chat, and with everything while its dashboard is open.
pub(super) async fn run(
    ctx: super::project_activity::ProjectActivityContext,
    client_event_tx: mpsc::UnboundedSender<ServerEvent>,
    connection_ready: Arc<AtomicBool>,
    subscribed: Arc<AtomicBool>,
    session_id_slot: Arc<std::sync::RwLock<String>>,
    fallback_wdir_slot: Arc<std::sync::RwLock<Option<std::path::PathBuf>>>,
    mut trigger_rx: mpsc::UnboundedReceiver<bool>,
) {
    let mut live_rx = super::live_status::subscribe_changes();
    let mut attention_rx = super::attention_registry::subscribe_changes();
    let mut subagent_rx = super::subagent_registry::subscribe_changes();
    let mut board_rx = super::swarm_board::subscribe_changes();
    let mut bus_rx = Bus::global().subscribe();
    let mut fallback_tick = tokio::time::interval(Duration::from_secs(ACTIVITY_FALLBACK_TICK_SECS));
    fallback_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    fallback_tick.tick().await;

    let mut last_summary: Option<crate::protocol::ProjectActivitySummary> = None;
    let mut last_snapshot: Option<crate::protocol::ProjectActivitySnapshot> = None;
    let mut posts_sent = None;
    let mut dirty = false;
    let mut force_snapshot = false;
    let debounce = tokio::time::sleep(Duration::from_millis(ACTIVITY_DEBOUNCE_MS));
    tokio::pin!(debounce);

    loop {
        if client_event_tx.is_closed() {
            return;
        }
        tokio::select! {
            trigger = trigger_rx.recv() => {
                let Some(want_snapshot) = trigger else {
                    return;
                };
                dirty = true;
                force_snapshot |= want_snapshot;
                debounce.as_mut().reset(tokio::time::Instant::now());
            }
            res = live_rx.changed() => {
                if res.is_err() { return; }
                if connection_ready.load(Ordering::Relaxed) && !dirty {
                    dirty = true;
                    debounce.as_mut().reset(tokio::time::Instant::now() + Duration::from_millis(ACTIVITY_DEBOUNCE_MS));
                }
            }
            res = attention_rx.changed() => {
                if res.is_err() { return; }
                if connection_ready.load(Ordering::Relaxed) && !dirty {
                    dirty = true;
                    debounce.as_mut().reset(tokio::time::Instant::now() + Duration::from_millis(ACTIVITY_DEBOUNCE_MS));
                }
            }
            res = subagent_rx.changed() => {
                if res.is_err() { return; }
                if connection_ready.load(Ordering::Relaxed) && !dirty {
                    dirty = true;
                    debounce.as_mut().reset(tokio::time::Instant::now() + Duration::from_millis(ACTIVITY_DEBOUNCE_MS));
                }
            }
            res = board_rx.changed() => {
                if res.is_err() { return; }
                if subscribed.load(Ordering::Relaxed) && !dirty {
                    dirty = true;
                    debounce.as_mut().reset(tokio::time::Instant::now() + Duration::from_millis(ACTIVITY_DEBOUNCE_MS));
                }
            }
            bus_ev = bus_rx.recv() => {
                let relevant = matches!(
                    bus_ev,
                    Ok(BusEvent::BackgroundTaskCompleted(_)
                        | BusEvent::BackgroundTaskProgress(_)
                        | BusEvent::BackgroundTaskStalled(_)
                        | BusEvent::SwarmAwaitCompleted(_)
                        | BusEvent::TodoUpdated(_)
                        | BusEvent::ToolUpdated(_)
                        | BusEvent::FileTouch(_)
                        | BusEvent::CompactionFinished)
                        | Err(tokio::sync::broadcast::error::RecvError::Lagged(_))
                );
                if matches!(bus_ev, Err(tokio::sync::broadcast::error::RecvError::Closed)) {
                    return;
                }
                if relevant && connection_ready.load(Ordering::Relaxed) && !dirty {
                    dirty = true;
                    debounce.as_mut().reset(tokio::time::Instant::now() + Duration::from_millis(ACTIVITY_DEBOUNCE_MS));
                }
            }
            _ = fallback_tick.tick() => {
                if connection_ready.load(Ordering::Relaxed) && !dirty {
                    dirty = true;
                    debounce.as_mut().reset(tokio::time::Instant::now());
                }
            }
            _ = &mut debounce, if dirty => {
                dirty = false;
                let send_forced_snapshot = std::mem::take(&mut force_snapshot);
                if !connection_ready.load(Ordering::Relaxed) {
                    continue;
                }
                let sid = session_id_slot
                    .read()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone();
                let fallback_dir = fallback_wdir_slot
                    .read()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone();
                let mut snapshot = super::project_activity::build_snapshot(
                    &ctx,
                    (!sid.is_empty()).then_some(sid.as_str()),
                    fallback_dir.as_deref(),
                )
                .await;

                let is_subscribed = subscribed.load(Ordering::Relaxed);
                let summary_changed = last_summary.as_ref() != Some(&snapshot.summary);
                if summary_changed
                    && (last_summary.is_some()
                        || is_subscribed
                        || send_forced_snapshot
                        || summary_has_noteworthy_activity(&snapshot.summary))
                {
                    if client_event_tx
                        .send(ServerEvent::ProjectActivitySummary(snapshot.summary.clone()))
                        .is_err()
                    {
                        return;
                    }
                    last_summary = Some(snapshot.summary.clone());
                }

                if is_subscribed {
                    if send_forced_snapshot {
                        // The client opened its dashboard and has nothing yet.
                        posts_sent = None;
                    }
                    if super::swarm_board::add_new_posts(&mut snapshot, &sid, &mut posts_sent) {
                        dirty = true;
                        debounce.as_mut().reset(tokio::time::Instant::now());
                    }
                    let snapshot_changed = send_forced_snapshot
                        || snapshot.posts.is_some()
                        || last_snapshot
                            .as_ref()
                            .is_none_or(|prev| !snapshots_semantically_equal(prev, &snapshot));
                    if snapshot_changed {
                        if client_event_tx
                            .send(ServerEvent::ProjectActivitySnapshot {
                                id: None,
                                snapshot: snapshot.clone(),
                            })
                            .is_err()
                        {
                            return;
                        }
                        // Compared with the next one, which has other posts or none.
                        snapshot.posts = None;
                        last_snapshot = Some(snapshot);
                    }
                } else {
                    last_snapshot = None;
                }
            }
        }
    }
}
