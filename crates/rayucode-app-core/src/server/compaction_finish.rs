//! Bring a background summary to its end.
//!
//! A summary belongs to the chat, not to the window that asked for it. The
//! task waiting here applies it, saves it and tells every window that shows
//! the chat, even when the first window has moved on or was closed. A chat that
//! lost its last window in the meantime is closed afterwards, and the next
//! window that opens it is told what happened.

use super::client_disconnect_cleanup::{
    detached_session_retire_grace, retire_unclaimed_detached_session, team_needs,
};
use super::client_lifecycle::silence_session_for_switch;
use super::state::fanout_live_client_event;
use super::{
    ChannelSubscriptions, ClientConnectionInfo, FileTouchService, SessionAgents,
    SessionInterruptQueues, SwarmEvent, SwarmMember, VersionedPlan,
};
use crate::compaction::{CompactionEvent, CompactionFailure};
use crate::protocol::ServerEvent;
use rayucode_agent_runtime::InterruptSignal;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use tokio::sync::{RwLock, broadcast, mpsc};

const CHECK_EVERY: Duration = Duration::from_millis(100);

type Shared<T> = Arc<RwLock<T>>;

/// Results nobody has seen yet, because no window showed the chat.
static UNSEEN: LazyLock<Mutex<HashMap<String, ServerEvent>>> = LazyLock::new(Mutex::default);

fn unseen() -> MutexGuard<'static, HashMap<String, ServerEvent>> {
    UNSEEN.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(crate) fn applied_event(event: CompactionEvent) -> ServerEvent {
    ServerEvent::Compaction {
        trigger: event.trigger,
        pre_tokens: event.pre_tokens,
        post_tokens: event.post_tokens,
        tokens_saved: event.tokens_saved,
        duration_ms: event.duration_ms,
        messages_dropped: event.messages_dropped,
        messages_compacted: event.messages_compacted,
        summary_chars: event.summary_chars,
        active_messages: event.active_messages,
    }
}

pub(crate) fn failed_event(failure: CompactionFailure) -> ServerEvent {
    ServerEvent::CompactionFailed {
        trigger: failure.trigger,
        message: failure.reason,
    }
}

/// Only the reason. The answer to a compact request also has marks and numbers
/// for the terminal.
pub(super) fn plain_reason(answer: &str) -> &str {
    let first = answer.lines().next().unwrap_or(answer);
    first
        .trim_start_matches("⚠ ")
        .trim_start_matches("**Cannot compact:** ")
}

/// Wait until the running summary of a chat is saved or given up, then tell the
/// windows that show the chat, or keep the result for the next one.
pub(super) async fn finish_compaction(
    session_id: &str,
    sessions: &SessionAgents,
    swarm_members: &Shared<HashMap<String, SwarmMember>>,
) {
    // The flag goes down when a running turn picks the summary up and reports
    // it itself, or when the chat is gone.
    while super::live_status::is_compacting(session_id) {
        let outcome = {
            // Keep the agent only for this check. A closed chat cannot be
            // opened again while somebody still holds its old agent.
            let Some(agent) = sessions.read().await.get(session_id).cloned() else {
                return;
            };
            match agent.try_lock() {
                Ok(mut agent) => agent.poll_compaction_outcome(),
                Err(_) => None,
            }
        };
        if let Some(outcome) = outcome {
            let event = match outcome {
                Ok(event) => applied_event(event),
                Err(failure) => failed_event(failure),
            };
            let windows = fanout_live_client_event(swarm_members, session_id, event.clone()).await;
            let mut unseen = unseen();
            if windows == 0 {
                unseen.insert(session_id.to_string(), event);
            } else {
                unseen.remove(session_id);
            }
            return;
        }
        tokio::time::sleep(CHECK_EVERY).await;
    }
}

/// A connection that asked for a summary, or that may have missed a result.
#[derive(Clone)]
pub(super) struct AskingWindow {
    pub(super) connection_id: String,
    pub(super) event_tx: mpsc::UnboundedSender<ServerEvent>,
    pub(super) client_connections: Shared<HashMap<String, ClientConnectionInfo>>,
}

impl AskingWindow {
    /// [`finish_compaction`] for a connection. A connection that is not
    /// registered as a window still gets the report while it shows the chat.
    pub(super) async fn finish_compaction(
        self,
        session_id: &str,
        sessions: &SessionAgents,
        swarm_members: &Shared<HashMap<String, SwarmMember>>,
    ) {
        finish_compaction(session_id, sessions, swarm_members).await;
        self.show_unseen_result(session_id).await;
    }

    /// Tell this window how a compaction ended while no window showed its chat.
    pub(super) async fn show_unseen_result(&self, session_id: &str) {
        // A closed window leaves this list first. Its channel stays open.
        let connections = self.client_connections.read().await;
        if !connections
            .get(&self.connection_id)
            .is_some_and(|info| info.session_id == session_id)
        {
            return;
        }
        let mut unseen = unseen();
        if let Some(event) = unseen.remove(session_id)
            && let Err(closed) = self.event_tx.send(event)
        {
            unseen.insert(session_id.to_string(), closed.0);
        }
    }
}

/// The chat a window shows while it switches to another one.
pub(super) struct LeavingChat {
    session_id: String,
    compacting: bool,
}

impl LeavingChat {
    pub(super) fn new(session_id: &str) -> Self {
        Self {
            session_id: session_id.to_string(),
            compacting: super::live_status::is_compacting(session_id),
        }
    }
}

/// Everything that has to be cleaned up when a chat is closed.
#[derive(Clone)]
pub(super) struct ChatCloser {
    pub(super) sessions: SessionAgents,
    pub(super) client_connections: Shared<HashMap<String, ClientConnectionInfo>>,
    pub(super) swarm_members: Shared<HashMap<String, SwarmMember>>,
    pub(super) swarms_by_id: Shared<HashMap<String, HashSet<String>>>,
    pub(super) swarm_coordinators: Shared<HashMap<String, String>>,
    pub(super) swarm_plans: Shared<HashMap<String, VersionedPlan>>,
    pub(super) file_touch: FileTouchService,
    pub(super) channel_subscriptions: ChannelSubscriptions,
    pub(super) channel_subscriptions_by_session: ChannelSubscriptions,
    pub(super) shutdown_signals: Shared<HashMap<String, InterruptSignal>>,
    pub(super) soft_interrupt_queues: SessionInterruptQueues,
    pub(super) event_history: Shared<VecDeque<SwarmEvent>>,
    pub(super) event_counter: Arc<AtomicU64>,
    pub(super) swarm_event_tx: broadcast::Sender<SwarmEvent>,
}

impl ChatCloser {
    /// A window went from one chat to another. The old chat stayed open if it
    /// was being summarized or if its team needs it: wait for that, then close it,
    /// unless another window shows it by then.
    pub(super) async fn after_switch(
        &self,
        left: LeavingChat,
        shown_session: &str,
        connection_id: &str,
        event_tx: &mpsc::UnboundedSender<ServerEvent>,
        keep_open: bool,
    ) {
        let chat = left.session_id;
        // It may also have started between the first look and the switch.
        let stayed_open = left.compacting
            || super::live_status::is_compacting(&chat)
            || team_needs(&chat, &self.swarm_members, &self.client_connections).await;
        if !stayed_open || chat == shown_session {
            return;
        }
        silence_session_for_switch(&chat, connection_id, event_tx, None, &self.swarm_members).await;
        let this = self.clone();
        tokio::spawn(async move {
            finish_compaction(&chat, &this.sessions, &this.swarm_members).await;
            if keep_open {
                return;
            }
            // An automatic summary can end before the turn that started it.
            while crate::turn_cancel_registry::has_active_turn(&chat) {
                tokio::time::sleep(CHECK_EVERY).await;
            }
            retire_unclaimed_detached_session(
                &chat,
                &this.sessions,
                &this.swarm_members,
                &this.swarms_by_id,
                &this.swarm_coordinators,
                &this.swarm_plans,
                &this.file_touch,
                &this.channel_subscriptions,
                &this.channel_subscriptions_by_session,
                &this.client_connections,
                &this.shutdown_signals,
                &this.soft_interrupt_queues,
                &this.event_history,
                &this.event_counter,
                &this.swarm_event_tx,
                detached_session_retire_grace(),
            )
            .await;
        });
    }
}
