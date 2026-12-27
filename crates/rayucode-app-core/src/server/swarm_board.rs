//! What the agents of a swarm wrote to each other, for the swarm board.
//!
//! `event_history` keeps short, flattened stubs of messages. The board shows the
//! messages themselves, so it keeps them here with their Markdown: the newest
//! [`MAX_SWARM_POSTS`] of each swarm, each at most [`MAX_SWARM_POST_BYTES`] and
//! together at most [`MAX_BOARD_BYTES`] long.
//! Clients get them only while their dashboard is open, and then only what is new.
//!
//! In memory only: after a restart of the daemon the board starts empty.

use super::attention_registry::now_epoch_ms;
use super::{SwarmMember, live_status};
use crate::plan::PlanItem;
use crate::protocol::{
    MAX_SWARM_POST_BYTES, MAX_SWARM_POSTS, MAX_SWARM_POSTS_EVENT_BYTES, ProjectActivitySnapshot,
    SwarmPlanProposal, SwarmPost, SwarmPostAgent, SwarmPosts,
};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};
use tokio::sync::{RwLock, watch};

/// The same text from the same agent within this time is one post to several
/// agents. Later it is said again.
const SAME_POST_MS: u64 = 2 * 60 * 1000;
/// Swarms with a board. The one that was quiet the longest makes room.
const MAX_BOARDS: usize = 64;
/// Text of all posts of one swarm. A client that comes now gets one event of it,
/// one that was there before gets the rest in the next events.
const MAX_BOARD_BYTES: usize = 3 * MAX_SWARM_POSTS_EVENT_BYTES;

/// A post and when it was last changed.
struct Entry {
    revision: u64,
    post: SwarmPost,
}

#[derive(Default)]
struct Board {
    entries: VecDeque<Entry>,
    /// The number of the newest post.
    last_number: u64,
    /// Grows with every new or changed post of any swarm.
    revision: u64,
    proposals: BTreeMap<String, SwarmPlanProposal>,
}

impl Board {
    fn is_too_full(&self) -> bool {
        let bytes = self.entries.iter().map(|entry| entry.post.text.len());
        self.entries.len() > MAX_SWARM_POSTS || bytes.sum::<usize>() > MAX_BOARD_BYTES
    }
}

#[derive(Default)]
struct Boards {
    by_swarm: HashMap<String, Board>,
    revision: u64,
}

static BOARDS: LazyLock<Mutex<Boards>> = LazyLock::new(Mutex::default);
static CHANGED: LazyLock<watch::Sender<u64>> = LazyLock::new(|| watch::channel(0).0);

fn boards() -> MutexGuard<'static, Boards> {
    BOARDS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Tells when a post or a plan proposal came or went.
pub(super) fn subscribe_changes() -> watch::Receiver<u64> {
    CHANGED.subscribe()
}

fn notify_changed() {
    CHANGED.send_modify(|generation| *generation = generation.wrapping_add(1));
}

/// A message on its way to the board.
struct Draft<'a> {
    kind: &'static str,
    from: SwarmPostAgent,
    to: Vec<SwarmPostAgent>,
    channel: Option<&'a str>,
    status: Option<&'a str>,
    text: &'a str,
}

/// The start of `text` that fits, and whether something is missing.
fn cut(text: &str) -> (String, bool) {
    let text = text.trim();
    if text.len() <= MAX_SWARM_POST_BYTES {
        return (text.to_string(), false);
    }
    let mut end = MAX_SWARM_POST_BYTES;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    (text[..end].trim_end().to_string(), true)
}

impl Boards {
    /// Returns whether there was anything to say.
    fn post(&mut self, swarm_id: &str, draft: Draft<'_>, at_ms: u64) -> bool {
        let (text, cut) = cut(draft.text);
        if text.is_empty() {
            return false;
        }
        self.revision += 1;
        let revision = self.revision;
        let board = self.board(swarm_id);
        board.revision = revision;
        let same = board.entries.iter_mut().rev().find(|entry| {
            let known = &entry.post;
            known.kind == draft.kind
                && known.from.session_id == draft.from.session_id
                && known.channel.as_deref() == draft.channel
                && known.text == text
                && at_ms.saturating_sub(known.at_ms) <= SAME_POST_MS
                && !draft.to.is_empty()
                && !draft.to.iter().any(|agent| is_among(agent, &known.to))
        });
        if let Some(entry) = same {
            entry.post.to.extend(draft.to);
            entry.revision = revision;
            return true;
        }
        board.last_number += 1;
        board.entries.push_back(Entry {
            revision,
            post: SwarmPost {
                number: board.last_number,
                at_ms,
                kind: draft.kind.to_string(),
                from: draft.from,
                to: draft.to,
                channel: draft.channel.map(str::to_string),
                status: draft.status.map(str::to_string),
                text,
                cut,
            },
        });
        while board.is_too_full() {
            board.entries.pop_front();
        }
        true
    }

    fn board(&mut self, swarm_id: &str) -> &mut Board {
        if !self.by_swarm.contains_key(swarm_id) && self.by_swarm.len() >= MAX_BOARDS {
            let quietest = self.by_swarm.iter().min_by_key(|(_, board)| board.revision);
            if let Some(id) = quietest.map(|(id, _)| id.clone()) {
                self.by_swarm.remove(&id);
            }
        }
        self.by_swarm.entry(swarm_id.to_string()).or_default()
    }

    /// What a client that has `sent` does not know yet, and whether even more
    /// waits that did not fit.
    fn new_posts(&self, swarm_id: &str, sent: &mut Option<Sent>) -> (Option<SwarmPosts>, bool) {
        let known = sent
            .as_ref()
            .filter(|sent| sent.swarm_id == swarm_id)
            .map(|sent| sent.revision);
        let entries = self.by_swarm.get(swarm_id).map(|board| &board.entries);
        let mut entries: Vec<&Entry> = entries.into_iter().flatten().collect();
        let mut revision = known.unwrap_or(0);
        match known {
            Some(known) => {
                entries.retain(|entry| entry.revision > known);
                entries.sort_by_key(|entry| entry.revision);
            }
            // A new client gets the newest first, and no older ones later.
            None => {
                revision = entries.iter().map(|e| e.revision).max().unwrap_or(0);
                entries.reverse();
            }
        }
        let mut items = Vec::new();
        let mut bytes = 0;
        let mut more = false;
        for entry in entries {
            bytes += entry.post.text.len();
            if bytes > MAX_SWARM_POSTS_EVENT_BYTES && !items.is_empty() {
                more = known.is_some();
                break;
            }
            revision = revision.max(entry.revision);
            items.push(entry.post.clone());
        }
        items.sort_by_key(|post| post.number);
        *sent = Some(Sent {
            swarm_id: swarm_id.to_string(),
            revision,
        });
        let posts = SwarmPosts {
            swarm_id: swarm_id.to_string(),
            complete: known.is_none(),
            items,
        };
        let news = posts.complete || !posts.items.is_empty();
        (news.then_some(posts), more)
    }
}

fn is_among(agent: &SwarmPostAgent, agents: &[SwarmPostAgent]) -> bool {
    agents
        .iter()
        .any(|known| known.session_id == agent.session_id)
}

fn publish(swarm_id: &str, draft: Draft<'_>) {
    if boards().post(swarm_id, draft, now_epoch_ms()) {
        notify_changed();
    }
}

fn agent(members: &HashMap<String, SwarmMember>, session_id: &str) -> SwarmPostAgent {
    let member = members.get(session_id);
    SwarmPostAgent {
        session_id: session_id.to_string(),
        name: member.and_then(|member| member.friendly_name.clone()),
        task: member.and_then(|member| member.task_label.clone()),
    }
}

/// Put `text` from one agent to others on the board of `swarm_id`.
pub(super) async fn record_message(
    swarm_id: &str,
    kind: &'static str,
    from: &str,
    to: &[String],
    channel: Option<&str>,
    text: &str,
    members: &Arc<RwLock<HashMap<String, SwarmMember>>>,
) {
    let (from, to) = {
        let members = members.read().await;
        (
            agent(&members, from),
            to.iter().map(|id| agent(&members, id)).collect(),
        )
    };
    let draft = Draft {
        kind,
        from,
        to,
        channel,
        status: None,
        text,
    };
    publish(swarm_id, draft);
}

/// What the main agent asked a new agent to do.
pub(super) async fn record_task(
    swarm_id: &str,
    from: &str,
    to: &str,
    text: Option<&str>,
    members: &Arc<RwLock<HashMap<String, SwarmMember>>>,
) {
    let to = [to.to_string()];
    let text = text.unwrap_or("Start with your part of the task list.");
    record_message(swarm_id, "task", from, &to, None, text, members).await;
}

/// The last words of an agent that ended its turn, or why it failed. `report` is
/// the tail of all it wrote, for agents whose words did not pass through this
/// process.
pub(super) async fn record_report(
    swarm_id: &str,
    from: &str,
    to: &str,
    status: &str,
    report: Option<&str>,
    members: &Arc<RwLock<HashMap<String, SwarmMember>>>,
) {
    let answer = live_status::last_answer(from);
    let (from, to, reason) = {
        let members = members.read().await;
        let reason = members.get(from).and_then(|member| member.detail.clone());
        (agent(&members, from), vec![agent(&members, to)], reason)
    };
    let text = match status {
        "failed" | "crashed" => {
            let reason = reason.unwrap_or_else(|| "It ended with an error.".to_string());
            format!("{reason}\n\n{}", answer.as_deref().unwrap_or(""))
        }
        _ => {
            let words = answer.as_deref().or(report).map(str::trim);
            let words = words.filter(|words| !words.is_empty());
            let stopped = status == "stopped";
            let nothing = if stopped {
                "It was stopped."
            } else {
                "It is done."
            };
            words.unwrap_or(nothing).to_string()
        }
    };
    let draft = Draft {
        kind: "report",
        from,
        to,
        channel: None,
        status: Some(status),
        text: &text,
    };
    publish(swarm_id, draft);
}

fn plan_text(items: &[PlanItem]) -> String {
    let mut text = match items.len() {
        1 => "A plan with 1 task\n".to_string(),
        count => format!("A plan with {count} tasks\n"),
    };
    for item in items {
        text.push_str("\n- ");
        text.push_str(item.content.trim());
    }
    text
}

/// An agent proposed a plan. It waits until [`close_proposal`].
pub(super) async fn open_proposal(
    swarm_id: &str,
    proposer: &str,
    main: &str,
    items: &[PlanItem],
    members: &Arc<RwLock<HashMap<String, SwarmMember>>>,
) {
    let text = plan_text(items);
    let to = [main.to_string()];
    record_message(swarm_id, "plan", proposer, &to, None, &text, members).await;
    let proposal = SwarmPlanProposal {
        proposer: agent(&*members.read().await, proposer),
        at_ms: now_epoch_ms(),
        items: items.to_vec(),
    };
    boards()
        .board(swarm_id)
        .proposals
        .insert(proposer.to_string(), proposal);
    notify_changed();
}

/// The plan of `proposer` was accepted or rejected.
pub(super) async fn close_proposal(
    swarm_id: &str,
    main: &str,
    proposer: &str,
    answer: &str,
    members: &Arc<RwLock<HashMap<String, SwarmMember>>>,
) {
    let removed = boards()
        .by_swarm
        .get_mut(swarm_id)
        .and_then(|board| board.proposals.remove(proposer));
    if removed.is_none() {
        return;
    }
    let to = [proposer.to_string()];
    record_message(swarm_id, "plan", main, &to, None, answer, members).await;
}

/// Plans in the swarm that wait for an answer, the oldest first.
pub(super) fn open_proposals(swarm_id: Option<&str>) -> Vec<SwarmPlanProposal> {
    let boards = boards();
    let Some(board) = swarm_id.and_then(|id| boards.by_swarm.get(id)) else {
        return Vec::new();
    };
    let mut proposals: Vec<_> = board.proposals.values().cloned().collect();
    proposals.sort_by_key(|proposal| proposal.at_ms);
    proposals
}

/// What one connection has got so far.
#[derive(Debug, Default)]
pub(super) struct Sent {
    swarm_id: String,
    revision: u64,
}

/// Put into `snapshot` what the client of `session_id` does not have yet.
/// Returns whether more is waiting that did not fit.
pub(super) fn add_new_posts(
    snapshot: &mut ProjectActivitySnapshot,
    session_id: &str,
    sent: &mut Option<Sent>,
) -> bool {
    let swarm_id = snapshot
        .my_swarm_members
        .iter()
        .find(|member| member.session_id == session_id)
        .and_then(|member| member.runtime.swarm_id.as_deref());
    let Some(swarm_id) = swarm_id else {
        return false;
    };
    let (posts, more) = boards().new_posts(swarm_id, sent);
    snapshot.posts = posts;
    more
}

#[cfg(test)]
#[path = "swarm_board_tests.rs"]
mod tests;
