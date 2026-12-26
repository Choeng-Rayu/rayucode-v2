//! Chats of agents that another chat spawned. They are listed under the chat
//! that started them, not among the chats people started themselves.

use super::{PaneFocus, PickerItem, SessionInfo, SessionPicker, SessionRef};
use crossterm::event::KeyCode;
use std::collections::{HashMap, HashSet};

/// Agents can spawn agents. Rows are not indented further than this.
const MAX_DEPTH: usize = 6;

#[derive(Default)]
pub(super) struct Subagents {
    /// Chats whose agents are listed. Other chats only show how many they have.
    open: HashSet<String>,
    /// Agents by the id of the chat that started them, oldest first. Agents of
    /// a chat that is not loaded are left out.
    by_parent: HashMap<String, Vec<SessionRef>>,
    /// How far below its coordinator each listed agent sits.
    depth: HashMap<String, usize>,
}

/// The title of a saved chat. The agents of a swarm share the title of their
/// todo lane, which would give many of them the same name.
pub(super) fn saved_title(
    id: &str,
    is_agent: bool,
    custom: Option<String>,
    generated: Option<String>,
) -> Option<String> {
    custom
        .or_else(|| {
            let lane = (!is_agent).then(|| crate::todo::load_session_title(id));
            lane.flatten()
                .map(|title| super::loading::truncate_title_text(&title, 72))
        })
        .or(generated)
}

impl SessionPicker {
    /// Find out which agents belong to which loaded chat.
    pub(super) fn collect_subagents(&mut self) {
        let refs = self.all_session_refs();
        let mut by_parent: HashMap<String, Vec<SessionRef>> = HashMap::new();
        for session_ref in &refs {
            if let Some(agent) = self.session_by_ref(*session_ref)
                && agent.is_subagent()
                && let Some(parent) = agent.parent_id.as_ref().filter(|id| **id != agent.id)
            {
                by_parent
                    .entry(parent.clone())
                    .or_default()
                    .push(*session_ref);
            }
        }
        if !by_parent.is_empty() {
            let loaded: HashSet<&str> = refs
                .iter()
                .filter_map(|session_ref| self.session_by_ref(*session_ref))
                .map(|session| session.id.as_str())
                .collect();
            by_parent.retain(|parent, _| loaded.contains(parent.as_str()));
            for agents in by_parent.values_mut() {
                agents.sort_by_key(|agent| self.session_by_ref(*agent).map(|a| a.created_at));
            }
        }
        self.subagents.by_parent = by_parent;
        self.subagents.depth.clear();
    }

    /// Whether the chat is reachable through the row of the chat that started it.
    fn is_listed_under_parent(&self, session: &SessionInfo) -> bool {
        session.is_subagent()
            && session
                .parent_id
                .as_ref()
                .is_some_and(|parent| self.subagents.by_parent.contains_key(parent))
    }

    /// Whether a chat gets a row of its own. A search looks through agents too.
    pub(super) fn has_own_row(&self, session: &SessionInfo, show_test: bool) -> bool {
        if !session.is_debug {
            return true;
        }
        if session.is_subagent() && !self.search_query.trim().is_empty() {
            return true;
        }
        show_test && !self.is_listed_under_parent(session)
    }

    /// Whether a chat can only be seen by asking for debug chats.
    pub(super) fn is_hidden_debug_chat(&self, session: &SessionInfo) -> bool {
        !self.has_own_row(session, false) && !self.is_listed_under_parent(session)
    }

    /// Add a row, followed by the agents of the chat if they are listed.
    pub(super) fn push_visible_session(&mut self, session_ref: SessionRef) {
        self.push_row(session_ref, 0);
    }

    fn push_row(&mut self, session_ref: SessionRef, depth: usize) {
        let row = self.visible_sessions.len();
        self.visible_sessions.push(session_ref);
        self.items.push(PickerItem::Session);
        self.item_to_session.push(Some(row));
        let Some(id) = self.session_by_ref(session_ref).map(|chat| chat.id.clone()) else {
            return;
        };
        if depth > 0 {
            self.subagents.depth.insert(id.clone(), depth);
        }
        if depth >= MAX_DEPTH
            || !self.subagents.open.contains(&id)
            || !self.search_query.trim().is_empty()
        {
            return;
        }
        let Some(agents) = self.subagents.by_parent.get(&id).cloned() else {
            return;
        };
        for agent in agents {
            self.push_row(agent, depth + 1);
        }
    }

    /// The chat whose agents `key` shows or hides for the selected row.
    fn group_to_fold(&self, key: KeyCode) -> Option<String> {
        if !self.search_query.trim().is_empty() || self.focus != PaneFocus::Sessions {
            return None;
        }
        let session = self.selected_session()?;
        let open = self.subagents.open.contains(&session.id);
        match key {
            KeyCode::Right if !open => {
                let has_agents = self.subagents.by_parent.contains_key(&session.id);
                has_agents.then(|| session.id.clone())
            }
            KeyCode::Left if open => Some(session.id.clone()),
            KeyCode::Left => session
                .parent_id
                .clone()
                .filter(|_| self.is_listed_under_parent(session)),
            _ => None,
        }
    }

    /// What the arrow keys do right now, for the hints below the list.
    pub(super) fn subagent_hint(&self) -> Option<&'static str> {
        if self.group_to_fold(KeyCode::Right).is_some() {
            Some("→ subagents")
        } else {
            self.group_to_fold(KeyCode::Left).map(|_| "← hide")
        }
    }

    /// As in a file tree, → lists the agents of the selected chat and ← hides
    /// them again. Returns whether the key was used.
    pub(super) fn fold_subagents(&mut self, key: KeyCode) -> bool {
        let Some(group) = self.group_to_fold(key) else {
            return false;
        };
        if key == KeyCode::Right {
            self.subagents.open.insert(group);
            self.rebuild_items();
            return true;
        }
        self.subagents.open.remove(&group);
        self.rebuild_items();
        if let Some(row) = self.find_item_index_for_session_id(&group) {
            self.list_state.select(Some(row));
        }
        true
    }

    /// How far a row is indented. Zero for everything but listed agents.
    pub(super) fn subagent_depth(&self, session: &SessionInfo) -> usize {
        self.subagents.depth.get(&session.id).copied().unwrap_or(0)
    }

    /// Rows without the agents listed below other rows.
    pub(super) fn own_row_count(&self) -> usize {
        self.visible_sessions.len() - self.subagents.depth.len()
    }

    /// "8 subagents, 2 running ▸" for a chat that spawned agents.
    pub(super) fn subagent_count_label(&self, session: &SessionInfo) -> Option<String> {
        let agents = self.subagents.by_parent.get(&session.id)?;
        let running = agents
            .iter()
            .filter_map(|agent| self.session_by_ref(*agent))
            .filter(|agent| self.session_is_streaming(agent))
            .count();
        let mut label = format!(
            "{} subagent{}",
            agents.len(),
            if agents.len() == 1 { "" } else { "s" }
        );
        if running > 0 {
            label.push_str(&format!(", {running} running"));
        }
        if self.search_query.trim().is_empty() {
            label.push_str(if self.subagents.open.contains(&session.id) {
                " ▾"
            } else {
                " ▸"
            });
        }
        Some(label)
    }

    /// Who an agent is: its name, how it ended, and in a search also the chat
    /// that started it. Several agents can work on tasks with the same title.
    pub(super) fn subagent_detail(&self, session: &SessionInfo) -> Option<String> {
        if !session.is_subagent() {
            return None;
        }
        let mut detail = session.short_name.clone();
        if !self.session_is_streaming(session) {
            detail.push_str(&format!(" · {}", session.status.display()));
        }
        if self.subagent_depth(session) == 0
            && let Some(parent) = session
                .parent_id
                .as_deref()
                .and_then(|id| self.session_ref_for_id(id))
                .and_then(|parent| self.session_by_ref(parent))
        {
            detail.push_str(&format!(" · started by {}", parent.title.trim()));
        }
        Some(detail)
    }
}

#[cfg(test)]
#[path = "subagents_tests.rs"]
mod tests;
