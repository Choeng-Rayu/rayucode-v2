//! Chats of agents that a swarm coordinator spawned.
//!
//! A swarm forgets its members when it is over. Their saved chats still say
//! who started them, what they worked on and how they ended.

use super::{BridgeState, SessionInfo};
use rayucode_session_types::SessionStatus;
use rusqlite::Connection;
use serde::Deserialize;
use std::collections::{BTreeMap, HashMap};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};

/// The parent id is the second field of a record.
const HEADER_BYTES: u64 = 1024;
const TRAILER_BYTES: u64 = 64 * 1024;
/// Newest chats to look through when a burst of agents fills the first pages.
const MAX_INDEXED: usize = 10_000;

/// The chat that spawned an agent into a record. `None` for chats people
/// started. Neither ever changes, so every record is looked at only once.
static PARENTS: LazyLock<Mutex<HashMap<PathBuf, Option<String>>>> = LazyLock::new(Mutex::default);

fn parents() -> MutexGuard<'static, HashMap<PathBuf, Option<String>>> {
    PARENTS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The chat that spawned an agent into this one. A fork has a parent as well,
/// but the engine marks only the chats of agents as debug sessions.
pub(super) fn parent(session_id: &str) -> Option<String> {
    let path = BridgeState::session_record_path(session_id)?;
    if let Some(known) = parents().get(&path) {
        return known.clone();
    }
    let header = read(&path, Part::Header)?;
    let parent = BridgeState::metadata_string(&header, "parent_id", false)
        .filter(|parent| !parent.trim().is_empty() && parent != session_id)
        .filter(|_| Trailer::of(&path).is_some_and(|trailer| trailer.is_debug));
    parents().insert(path, parent.clone());
    parent
}

/// Records can be hundreds of megabytes. What is needed here stands in front
/// of the messages and behind them.
enum Part {
    Header,
    Trailer,
}

fn read(path: &Path, part: Part) -> Option<Vec<u8>> {
    let read = || -> std::io::Result<Vec<u8>> {
        let mut file = std::fs::File::open(path)?;
        let mut bytes = Vec::new();
        match part {
            Part::Header => file.take(HEADER_BYTES).read_to_end(&mut bytes)?,
            Part::Trailer => {
                let len = file.metadata()?.len();
                file.seek(SeekFrom::Start(len.saturating_sub(TRAILER_BYTES)))?;
                file.read_to_end(&mut bytes)?
            }
        };
        Ok(bytes)
    };
    match read() {
        Ok(bytes) => Some(bytes),
        // A chat that was never saved, or was deleted a moment ago.
        Err(error) => {
            rayucode_base::logging::debug(&format!("Cannot read {}: {error}", path.display()));
            None
        }
    }
}

/// Fields the engine writes after the messages.
struct Trailer {
    is_debug: bool,
    status: SessionStatus,
}

impl Trailer {
    fn of(path: &Path) -> Option<Self> {
        Self::parse(&read(path, Part::Trailer)?)
    }

    /// "saved" exists once and follows directly after "is_debug". What comes
    /// later, like environment snapshots, has fields with the same names.
    fn parse(bytes: &[u8]) -> Option<Self> {
        let own = &bytes[..last(bytes, "\"saved\":")?];
        let status = last(own, "\"status\":").map(|at| {
            let value = &own[at + "\"status\":".len()..];
            SessionStatus::deserialize(&mut serde_json::Deserializer::from_slice(value))
        });
        Some(Self {
            is_debug: BridgeState::metadata_bool(own, "is_debug", true)?,
            status: match status {
                Some(Ok(status)) => status,
                // Written by a newer version. The chat is not running here.
                Some(Err(_)) | None => SessionStatus::Closed,
            },
        })
    }
}

fn last(bytes: &[u8], needle: &str) -> Option<usize> {
    bytes
        .windows(needle.len())
        .rposition(|window| window == needle.as_bytes())
}

/// The newest chats and, on top of them, up to as many agents. Agents come in
/// bursts and would otherwise push the chats of people out of the list.
pub(super) fn newest(limit: usize) -> Vec<String> {
    let indexed = indexed_session_ids();
    let newest = if indexed.len() >= limit {
        indexed
    } else {
        BridgeState::stored_session_ids(None)
    };
    page(newest, limit)
}

pub(super) fn page(newest_first: Vec<String>, limit: usize) -> Vec<String> {
    let mut chats = Vec::new();
    let mut agents = Vec::new();
    let mut per_parent: HashMap<String, usize> = HashMap::new();
    for id in newest_first {
        if chats.len() == limit {
            break;
        }
        match parent(&id) {
            Some(parent) => {
                let rank = per_parent.entry(parent).or_default();
                agents.push((*rank, id));
                *rank += 1;
            }
            None => chats.push(id),
        }
    }
    // The newest agent of every chat first, then the second of every chat, so
    // that one large swarm leaves room for the agents of the others.
    agents.sort_by_key(|(rank, _)| *rank);
    agents.truncate(limit);
    chats.extend(agents.into_iter().map(|(_, id)| id));
    chats
}

fn indexed_session_ids() -> Vec<String> {
    let query = |path: PathBuf| -> rusqlite::Result<Vec<String>> {
        Connection::open(path)?
            .prepare(
                "SELECT session_id FROM recent_sessions
                 ORDER BY COALESCE(last_active_at_ms, updated_at_ms) DESC LIMIT ?1",
            )?
            .query_map([MAX_INDEXED], |row| row.get(0))?
            .collect()
    };
    match BridgeState::recent_session_index_path().map(query) {
        Some(Ok(ids)) => ids,
        // A new install has no index yet. The folder is read instead.
        Some(Err(error)) => {
            rayucode_base::logging::debug(&format!("No recent session index: {error}"));
            Vec::new()
        }
        None => Vec::new(),
    }
}

/// Fill in what the chats of agents say about themselves. A live swarm knows
/// better, so its values stay.
pub(super) fn describe(sessions: &mut [SessionInfo]) {
    let mut names: BTreeMap<(String, String), usize> = BTreeMap::new();
    for session in sessions.iter_mut() {
        let Some(parent) = parent(&session.session_id) else {
            continue;
        };
        let parent = session.parent_session_id.get_or_insert(parent).clone();
        if session.swarm_status.is_none() {
            session.swarm_status = BridgeState::session_record_path(&session.session_id)
                .and_then(|path| Trailer::of(&path))
                .map(|trailer| trailer.status.display().to_string());
        }
        if session.agent_label.is_none() {
            session.agent_label = session.title.clone();
        }
        if let Some(label) = session.agent_label.clone() {
            *names.entry((parent, label)).or_insert(0) += 1;
        }
    }
    // Agents that share a task are told apart by their own name.
    for session in sessions {
        if let (Some(parent), Some(label)) = (&session.parent_session_id, &session.agent_label)
            && names
                .get(&(parent.clone(), label.clone()))
                .is_some_and(|count| *count > 1)
            && let Some(name) = rayucode_base::id::extract_session_name(&session.session_id)
        {
            session.agent_label = Some(format!("{label} · {name}"));
        }
    }
}

#[cfg(test)]
#[path = "workers_tests.rs"]
mod tests;
