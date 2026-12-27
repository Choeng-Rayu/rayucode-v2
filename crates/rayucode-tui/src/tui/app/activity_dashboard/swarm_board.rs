//! The swarm board in the dashboard: what the agents of this chat need, say and
//! do, and the keys to answer them.
//!
//! [`rayucode_tui_render::swarm_board`] draws it. Here is what it draws and what
//! its keys do. Everything shown comes from three sources: the status of the
//! agents that the server pushes to every chat, the snapshot it sends while the
//! dashboard is open (posts, plans, who waits for whom), and the questions for a
//! permission that this connection has to answer.

mod crew;
mod details;
mod graph;
mod keys;
mod needs;
mod posts;
mod requests;
mod view;
mod words;

pub(in crate::tui::app) use details::input_markdown;
pub(super) use keys::latin_key;
pub(crate) use requests::BoardRequest;
pub(in crate::tui::app) use requests::send;
pub(crate) use view::BoardFrame;

use super::super::App;
use super::super::permission_dialog::PendingPermissionPrompt;
use crate::protocol::{ProjectActivitySnapshot, SwarmMemberStatus, SwarmPlanProposal, SwarmPosts};
use crew::{Crew, Waits};
use crossterm::event::{KeyCode, KeyModifiers};
use needs::{NeedItem, NeedKind};
use posts::Posts;
use rayucode_tui_render::activity_dashboard::ActivityTab;
use rayucode_tui_render::swarm_gallery::is_active_status;
use rayucode_tui_render::swarm_tally::{FooterSummary, SwarmTally};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// What the cursor is on, by name, as rows come and go.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Item {
    Need(NeedKind),
    Post(u64),
}

/// What the board remembers between two frames.
#[derive(Debug, Clone, Default)]
pub(crate) struct SwarmBoardState {
    posts: Posts,
    /// Nothing means the newest post: the board follows.
    cursor: Option<Item>,
    /// The need that the answer keys act on, when it is not the first one.
    marked: Option<NeedKind>,
    /// Session of the chosen agent, or id of the chosen task, in the parts
    /// `Agents` and `Graph`.
    agent: Option<String>,
    /// What is read, or the live view, fills the board.
    enlarged: bool,
    /// First line of it.
    scroll: usize,
    /// Answers on their way to the server, by the id of the request.
    answers: HashMap<u64, PendingPermissionPrompt>,
    /// Plans that were answered here and may still be in the next snapshot.
    answered_plans: HashSet<(String, u64)>,
    /// Those whose answer is on its way, by the id of the request.
    plan_answers: HashMap<u64, (String, u64)>,
    /// When one of the keys that answer was last pressed.
    answer_key_at: Option<Instant>,
    /// Everyone who was seen in this swarm, even if they have left.
    known: HashSet<String>,
    /// Whether this chat has or had agents. Other chats of the project may be in
    /// the same swarm without being agents.
    had_team: bool,
    snapshot_at: Option<Instant>,
    frame: Arc<Mutex<view::Memory>>,
}

impl SwarmBoardState {
    /// Take over what a snapshot of the server has for the board.
    pub(super) fn apply_snapshot(&mut self, snapshot: &mut ProjectActivitySnapshot) {
        self.snapshot_at = Some(Instant::now());
        if let Some(posts) = snapshot.posts.take() {
            self.merge_posts(posts);
        }
        let open = &snapshot.plan_proposals;
        self.answered_plans
            .retain(|answered| open.iter().any(|plan| plan_key(plan) == *answered));
        let answered = &self.answered_plans;
        self.plan_answers.retain(|_, plan| answered.contains(plan));
    }

    fn merge_posts(&mut self, posts: SwarmPosts) {
        self.posts.merge(posts);
    }

    pub(super) fn sent_by_user(&mut self, to: &str, text: &str) {
        self.posts.sent_by_user(to, text);
    }

    /// Whether agents work for this chat or did.
    pub(super) fn had_agents(&self) -> bool {
        self.had_team || !self.posts.items().is_empty()
    }

    /// Whether the server has confirmed an answer with this id.
    pub(in crate::tui::app) fn answer_arrived(&mut self, id: u64) -> bool {
        self.answers.remove(&id).is_some()
    }
}

fn plan_key(plan: &SwarmPlanProposal) -> (String, u64) {
    (plan.proposer.session_id.clone(), plan.at_ms)
}

/// The board at one moment. Rows are found by name in here.
struct Board {
    crew: Crew,
    needs: Vec<NeedItem>,
    /// Numbers of the posts that the filter lets through.
    posts: Vec<u64>,
    /// Place of the need that the answer keys act on.
    marked: usize,
}

fn now_ms() -> u64 {
    chrono::Utc::now().timestamp_millis().max(0) as u64
}

/// Add the seconds since the server measured to all clocks that run.
fn tick(member: &mut SwarmMemberStatus, since: u64) {
    let add = |secs: &mut Option<u64>| *secs = secs.map(|secs| secs + since);
    let runtime = &mut member.runtime;
    add(&mut runtime.wait_age_secs);
    add(&mut member.status_age_secs);
    if !is_active_status(&member.status) {
        return;
    }
    add(&mut runtime.elapsed_secs);
    add(&mut runtime.stalled_secs);
    if let Some(live) = &mut runtime.live_status {
        live.elapsed_ms += since * 1000;
        live.step_ms = live.step_ms.map(|ms| ms + since * 1000);
    }
}

impl App {
    /// The agents around this chat, as fresh as they are known, and when that was.
    fn board_members(&self) -> (&[SwarmMemberStatus], Option<Instant>) {
        let dashboard = &self.activity_dashboard;
        let snapshot_at = dashboard.board.snapshot_at;
        let pushed = &self.remote_swarm_members;
        let pushed_at = self.remote_swarm_members_received_at;
        // The snapshot also knows agents of a chat where swarms are off, and it is
        // the first to know them after another chat was opened.
        match &dashboard.snapshot {
            Some(snapshot) if pushed.len() < 2 && pushed_at < snapshot_at => {
                (&snapshot.my_swarm_members, snapshot_at)
            }
            _ => (pushed, pushed_at),
        }
    }

    fn permission_prompts(&self) -> impl Iterator<Item = &PendingPermissionPrompt> {
        let dialog = self.permission_dialog.as_ref();
        dialog.into_iter().flat_map(|dialog| dialog.waiting())
    }

    fn open_plans(&self) -> Vec<SwarmPlanProposal> {
        let dashboard = &self.activity_dashboard;
        let plans = dashboard.snapshot.iter().flat_map(|s| &s.plan_proposals);
        plans
            .filter(|plan| !dashboard.board.answered_plans.contains(&plan_key(plan)))
            .cloned()
            .collect()
    }

    /// Who asks and who has a plan. Enough for counting.
    fn questions<'a>(&'a self, this_chat: &'a str) -> Waits<'a> {
        let dashboard = &self.activity_dashboard;
        let plans = dashboard.snapshot.iter().flat_map(|s| &s.plan_proposals);
        Waits {
            asking: self
                .permission_prompts()
                .map(|prompt| {
                    let agent = prompt.agent.as_deref().unwrap_or(this_chat);
                    (agent, prompt.asked_at.elapsed().as_secs())
                })
                .collect(),
            plans: plans
                .filter(|plan| !dashboard.board.answered_plans.contains(&plan_key(plan)))
                .map(|plan| plan.proposer.session_id.as_str())
                .collect(),
            ..Default::default()
        }
    }

    /// Agents of this chat in numbers, for the line under the chat.
    fn swarm_tally(&self) -> Option<SwarmTally> {
        let this_chat = self.current_activity_session_id();
        let (members, _) = self.board_members();
        if members.len() < 2 {
            return None;
        }
        crew::tally(members, &this_chat, &self.questions(&this_chat))
    }

    /// Remember that there is a team, for the time after it.
    pub(super) fn note_team(&mut self) {
        self.activity_dashboard.board.had_team |= self.swarm_tally().is_some();
    }

    /// What the line under the chat says about work outside of it.
    pub(crate) fn footer_summary(&self) -> FooterSummary {
        FooterSummary {
            project: self.effective_project_activity_summary(),
            swarm: self.swarm_tally(),
        }
    }

    /// Alt+N: the board if agents work for this chat or did, the lists otherwise.
    fn first_dashboard_tab(&self) -> ActivityTab {
        if self.activity_dashboard.board.had_agents() || self.swarm_tally().is_some() {
            ActivityTab::Board
        } else {
            ActivityTab::All
        }
    }

    pub(crate) fn toggle_swarm_board(&mut self) {
        let tab = self.first_dashboard_tab();
        if self.activity_dashboard.open && self.has_bottom_panel_dialog() {
            // A question covers the lists. The board shows it with all others.
            self.open_dashboard_tab(tab);
        } else {
            self.toggle_activity_dashboard(tab);
        }
    }

    /// Whether a key asks for the board while a question covers the chat.
    pub(in crate::tui::app) fn key_opens_board(
        &self,
        code: KeyCode,
        modifiers: KeyModifiers,
    ) -> bool {
        self.toggle_keys.swarm_panel_focus.matches(code, modifiers)
            && self.first_dashboard_tab() == ActivityTab::Board
    }

    /// The same for Enter on the line under the chat.
    pub(super) fn open_swarm_board_or_lists(&mut self) {
        let tab = self.first_dashboard_tab();
        self.open_activity_dashboard(tab);
    }

    /// Whether the open board shows the questions for a permission, so that no
    /// dialog has to.
    pub(in crate::tui::app) fn board_has_the_answers(&self) -> bool {
        self.is_remote
            && self.activity_dashboard.open
            && self.activity_dashboard.active_tab.is_board_part()
            && self.question_dialog.is_none()
            && self.model_access_dialog.is_none()
    }

    /// Say who asks: the task of the agent and not its animal.
    pub(in crate::tui::app) fn name_asking_agent(
        &self,
        prompt: &mut PendingPermissionPrompt,
        origin: Option<&str>,
    ) {
        // "Worker fox: Run …". Older servers only say it here.
        let named = prompt.description.strip_prefix("Worker ");
        let Some((animal, what)) = named.and_then(|named| named.split_once(": ")) else {
            prompt.agent = origin.map(str::to_string);
            return;
        };
        let (members, _) = self.board_members();
        let by_animal = || {
            let mut same = members
                .iter()
                .filter(|member| member.friendly_name.as_deref() == Some(animal));
            same.next().map(|member| member.session_id.clone())
        };
        prompt.agent = origin.map(str::to_string).or_else(by_animal);
        let crew = Crew::new(members, &self.current_activity_session_id());
        let name = prompt.agent.as_deref().and_then(|agent| crew.get(agent));
        if let Some(member) = name {
            prompt.description = format!("{}: {what}", member.name);
        }
    }

    /// The turn of this chat is over, and with it its questions. Its agents work
    /// on and still wait for theirs.
    pub(in crate::tui::app) fn drop_permission_prompts_of_this_chat(&mut self) {
        let this_chat = self.current_activity_session_id();
        self.keep_permission_prompts(|prompt| {
            prompt
                .agent
                .as_ref()
                .is_some_and(|agent| *agent != this_chat)
        });
    }

    fn keep_permission_prompts(&mut self, keep: impl FnMut(&PendingPermissionPrompt) -> bool) {
        if let Some(dialog) = &mut self.permission_dialog
            && !dialog.retain(keep)
        {
            self.permission_dialog = None;
        }
    }

    /// Nobody needs an answer any more for agents that were stopped or are done.
    pub(in crate::tui::app) fn drop_prompts_of_agents_that_ended(&mut self) {
        self.note_team();
        let ended: HashSet<String> = {
            let known = &mut self.activity_dashboard.board.known;
            let members = &self.remote_swarm_members;
            known.extend(members.iter().map(|member| member.session_id.clone()));
            let working = members.iter().filter(|member| !crew::has_ended(member));
            let working: HashSet<&str> = working.map(|m| m.session_id.as_str()).collect();
            let ended = known.iter().filter(|id| !working.contains(id.as_str()));
            ended.cloned().collect()
        };
        self.keep_permission_prompts(|prompt| {
            // Helpers inside of an agent ask too. They are in no list. And what is
            // known about an agent may be older than its question.
            let over = prompt.agent.as_ref().is_some_and(|a| ended.contains(a));
            !over || prompt.asked_at.elapsed() < Duration::from_secs(2)
        });
    }

    /// Show the part that was just opened, and its live view.
    pub(super) fn enter_board_part(&mut self) {
        let board = &mut self.activity_dashboard.board;
        board.enlarged = false;
        board.scroll = 0;
        self.follow_chosen_agent(false);
    }
}

#[cfg(test)]
mod tests;
