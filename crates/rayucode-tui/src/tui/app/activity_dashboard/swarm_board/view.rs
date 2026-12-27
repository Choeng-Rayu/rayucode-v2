//! Turns what is known about the agents into what the board draws.

use super::crew::{Crew, Waits, doing, has_ended, progress_of, watched};
use super::graph::{Graph, graph, plan_waits};
use super::needs::{NeedItem, NeedKind, needs};
use super::posts::{reading_text, when};
use super::words::{one_line, short_time};
use super::{Board, Item, now_ms, tick};
use crate::protocol::{PeekTarget, SessionPeekPayload, SwarmMemberStatus};
use crate::tui::app::App;
use crate::tui::khmer_text::pack;
use crate::tui::markdown;
use crate::tui::session_facts::pretty_model;
use ratatui::text::Line;
use rayucode_tui_render::activity_dashboard::{ActivityTab, DashboardInlinePrompt};
use rayucode_tui_render::swarm_board::{
    AgentLine, AgentState, BoardCursor, LiveView, Need, PostLine, Reading, SwarmBoardLayout,
    SwarmBoardView, render_swarm_board,
};
use rayucode_tui_render::swarm_tally::SwarmTally;
use std::hash::{Hash, Hasher};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

/// What one frame leaves for the next one and for the keys.
#[derive(Debug, Default)]
pub(super) struct Memory {
    pub layout: SwarmBoardLayout,
    /// The need that the answer keys act on, and since when it is on screen.
    pub marked: Option<(NeedKind, Instant)>,
    /// What just happened, and since when it is on screen.
    pub notice: Option<(String, Instant)>,
    /// The text that is read, ready for its width.
    text: Option<(u64, Arc<Vec<Line<'static>>>)>,
}

/// News are old after this time.
const NEWS: Duration = Duration::from_secs(10);

/// The same thing with the time when it was first on screen.
fn since<T: PartialEq>(known: Option<(T, Instant)>, now: Option<T>) -> Option<(T, Instant)> {
    let now = now?;
    match known {
        Some((known, since)) if known == now => Some((known, since)),
        _ => Some((now, Instant::now())),
    }
}

pub(super) fn lock(memory: &Mutex<Memory>) -> MutexGuard<'_, Memory> {
    memory.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A frame of the board, apart from the app.
#[derive(Clone)]
pub struct BoardFrame {
    title: String,
    tally: Option<SwarmTally>,
    tab: ActivityTab,
    tab_counts: [usize; 5],
    filter: String,
    needs: Vec<Need>,
    marked: usize,
    marked_kind: Option<NeedKind>,
    cursor: BoardCursor,
    posts: Vec<PostLine>,
    posts_total: usize,
    follow: bool,
    /// Number, title, note and Markdown of what is read.
    reading: Option<[String; 4]>,
    enlarged: bool,
    agents: Vec<AgentLine>,
    same_model: Option<String>,
    graph: Vec<rayucode_tui_render::swarm_board::GraphNode>,
    live: Option<LiveOwned>,
    scroll: usize,
    prompt: Option<DashboardInlinePrompt>,
    /// Alt+B leads back to another chat.
    can_return: bool,
    notice: Option<String>,
    memory: Arc<Mutex<Memory>>,
}

#[derive(Clone)]
struct LiveOwned {
    name: String,
    animal: String,
    facts: String,
    tasks: Vec<(AgentState, String)>,
    lines: Vec<String>,
    follow: bool,
}

impl std::fmt::Debug for BoardFrame {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BoardFrame")
            .field("tab", &self.tab)
            .field("cursor", &self.cursor)
            .finish_non_exhaustive()
    }
}

fn render_text(text: &str, width: u16) -> Vec<Line<'static>> {
    let width = usize::from(width.max(1));
    markdown::with_center_code_blocks(false, || {
        // A picture of a diagram needs more than lines. Its source is readable.
        markdown::with_mermaid_rendering_override(Some(false), || {
            let lines = markdown::render_markdown_with_width(text, Some(width));
            markdown::wrap_lines(lines, width)
        })
    })
}

impl BoardFrame {
    pub fn draw(&self, frame: &mut ratatui::Frame, area: ratatui::layout::Rect) {
        let body = |width: u16| {
            let text = self.reading.as_ref().map_or("", |reading| &reading[3]);
            let mut hasher = std::hash::DefaultHasher::new();
            (text, width, crate::tui::khmer_text::own_style()).hash(&mut hasher);
            let key = hasher.finish();
            let mut memory = lock(&self.memory);
            match &memory.text {
                Some((known, lines)) if *known == key => lines.clone(),
                _ => {
                    let lines = Arc::new(render_text(text, width));
                    memory.text = Some((key, lines.clone()));
                    lines
                }
            }
        };
        let live = self.live.as_ref().map(|live| LiveView {
            name: live.name.clone(),
            animal: live.animal.clone(),
            facts: live.facts.clone(),
            tasks: live.tasks.clone(),
            lines: &live.lines,
            follow: live.follow,
        });
        let (first, notice) = {
            let mut memory = lock(&self.memory);
            memory.notice = since(memory.notice.take(), self.notice.clone());
            let notice = memory.notice.clone();
            (
                memory.layout.first,
                notice.filter(|(_, at)| at.elapsed() < NEWS),
            )
        };
        let view = SwarmBoardView {
            title: &self.title,
            tally: self.tally,
            tab: self.tab,
            tab_counts: self.tab_counts,
            filter: &self.filter,
            needs: &self.needs,
            marked_need: self.marked,
            cursor: self.cursor,
            posts: &self.posts,
            posts_total: self.posts_total,
            follow: self.follow,
            reading: self
                .reading
                .as_ref()
                .map(|[number, title, note, _]| Reading {
                    number: number.clone(),
                    title: title.clone(),
                    note: note.clone(),
                    body: &body,
                }),
            enlarged: self.enlarged,
            agents: &self.agents,
            same_model: self.same_model.as_deref(),
            nodes: &self.graph,
            first,
            live,
            scroll: self.scroll,
            prompt: self.prompt.as_ref(),
            notice: notice.as_ref().map(|(text, _)| text.as_str()),
            keys: &self.keys(),
        };
        let layout = render_swarm_board(frame.buffer_mut(), area, &view);
        let mut memory = lock(&self.memory);
        memory.layout = layout;
        memory.marked = since(memory.marked.take(), self.marked_kind.clone());
    }

    /// What the keys do here. If the row is too short, those before the last one
    /// are left out first.
    fn keys(&self) -> Vec<(&'static str, &'static str)> {
        let nobody = self.tally.is_none() && self.posts_total == 0;
        let chosen = match self.cursor {
            BoardCursor::Agent(place) if self.tab == ActivityTab::Graph => {
                self.graph.get(place).map(|node| node.state)
            }
            BoardCursor::Agent(place) => self.agents.get(place).map(|agent| agent.state),
            _ => None,
        };
        let mut keys = Vec::new();
        match self.tab {
            _ if self.enlarged => keys.push(("PgUp/PgDn", "scroll")),
            _ if nobody => {}
            _ => keys.push(("↑↓", "choose")),
        }
        match self.tab {
            _ if nobody => {}
            _ if self.enlarged => keys.push(("↵", "smaller")),
            ActivityTab::Board => keys.push(("↵", "read")),
            _ => keys.push(("↵", "live view")),
        }
        if matches!(chosen, Some(AgentState::Failed | AgentState::Stuck)) {
            keys.push(("r", "try again"));
        }
        if !nobody {
            keys.extend([("o", "chat"), ("m", "write")]);
        }
        if chosen.is_some() {
            keys.push(("x", "end"));
        }
        if !nobody && !self.enlarged {
            keys.push(("/", "filter"));
        }
        if !nobody && (self.enlarged || self.tab == ActivityTab::Board) {
            keys.push(("f", "follow"));
        }
        if self.can_return {
            keys.push(("Alt+B", "last chat"));
        }
        if !self.enlarged {
            keys.push(("Tab", "next"));
        }
        keys.push(("Esc", if self.enlarged { "back" } else { "close" }));
        keys
    }
}

/// "58k", "1.0M"
fn thousands(tokens: u64) -> String {
    match tokens {
        0..1_000 => tokens.to_string(),
        1_000..1_000_000 => format!("{}k", tokens / 1_000),
        _ => format!("{:.1}M", tokens as f64 / 1_000_000.0),
    }
}

fn model_name(member: &SwarmMemberStatus) -> Option<String> {
    let model = member.runtime.model.as_deref()?;
    (!model.trim().is_empty()).then(|| pretty_model(model))
}

/// "GPT-6.3 Astra · low"
fn model_words(member: &SwarmMemberStatus) -> Option<String> {
    let model = model_name(member)?;
    let effort = member.runtime.effort.as_deref().map(str::trim);
    Some(match effort.filter(|effort| !effort.is_empty()) {
        Some(effort) => format!("{model} · {effort}"),
        None => model,
    })
}

impl App {
    fn board_filter(&self) -> String {
        self.activity_dashboard.filter_query.trim().to_lowercase()
    }

    fn board_crew(&self) -> Crew {
        let (members, at) = self.board_members();
        let since = at.map_or(0, |at| at.elapsed().as_secs());
        let mut crew = Crew::new(members, &self.current_activity_session_id());
        for member in &mut crew.members {
            tick(&mut member.status, since);
        }
        crew
    }

    /// Who asks, whose plan waits, and who waits for whom.
    fn board_waits<'a>(&'a self, this_chat: &'a str, crew: &'a Crew) -> Waits<'a> {
        let mut waits = self.questions(this_chat);
        waits.others = plan_waits(&self.swarm_plan_items, crew);
        let snapshot = self.activity_dashboard.snapshot.as_ref();
        let snapshot_at = self.activity_dashboard.board.snapshot_at;
        let age = snapshot_at.map_or(0, |at| at.elapsed().as_secs());
        let tasks = snapshot.into_iter().flat_map(|s| &s.background_tasks);
        for watcher in tasks.filter(|task| task.is_watcher) {
            let names: Vec<String> = watched(watcher, crew).map(|m| m.name.clone()).collect();
            if !names.is_empty() {
                let agent = watcher.session_id.as_str();
                waits.others.insert(agent, names);
                waits.since.insert(agent, watcher.elapsed_secs + age);
            }
        }
        // The main agent hears from its agents when they end.
        if let Some(main) = crew.main() {
            let agents = crew.members.iter().skip(1);
            let busy = agents.filter(|member| !has_ended(&member.status));
            let names: Vec<String> = busy.map(|member| member.name.clone()).collect();
            if !names.is_empty() {
                waits.others.entry(&main.status.session_id).or_insert(names);
            }
        }
        waits
    }

    /// The board right now, for its keys and for drawing it.
    pub(super) fn board(&self) -> Board {
        let crew = self.board_crew();
        let this_chat = self.current_activity_session_id();
        let part = self.activity_dashboard.active_tab;
        let state = &self.activity_dashboard.board;
        let plans = self.open_plans();
        let waits = self.board_waits(&this_chat, &crew);
        let prompts = self.permission_prompts();
        let mut needs = needs(prompts, &plans, &crew, &waits, &this_chat, now_ms());
        drop(waits);
        if part != ActivityTab::Board {
            // There an agent in trouble is a row of its own, with the same keys.
            needs.retain(|need| !matches!(need.kind, NeedKind::Trouble(_)));
        }
        let filter = self.board_filter();
        let posts = state.posts.items().iter();
        let posts = posts
            .filter(|post| filter.is_empty() || state.posts.matches(post, &crew, &filter))
            .map(|post| post.number)
            .collect();
        let place = |kind: &NeedKind| needs.iter().position(|need| need.kind == *kind);
        let marked = state.marked.as_ref().and_then(place).or_else(|| {
            let agent = state
                .agent
                .as_deref()
                .filter(|_| part != ActivityTab::Board)?;
            needs.iter().position(|need| need.agent == agent)
        });
        Board {
            marked: marked.unwrap_or(0),
            crew,
            needs,
            posts,
        }
    }

    pub(super) fn board_graph(&self, board: &Board) -> Graph {
        let this_chat = self.current_activity_session_id();
        let waits = self.board_waits(&this_chat, &board.crew);
        let snapshot = self.activity_dashboard.snapshot.as_ref();
        graph(
            &board.crew,
            &waits,
            &self.swarm_plan_items,
            snapshot.map_or(&[][..], |snapshot| &snapshot.background_tasks),
            self.session.working_dir.as_deref(),
            &self.board_filter(),
        )
    }

    /// Sessions, or tasks of the plan, that can be chosen in this part.
    pub(super) fn agent_ids(&self, board: &Board) -> Vec<String> {
        if self.activity_dashboard.active_tab == ActivityTab::Graph {
            return self.board_graph(board).ids;
        }
        let filter = self.board_filter();
        let members = board.crew.members.iter().filter(|member| {
            filter.is_empty()
                || member.name.to_lowercase().contains(&filter)
                || member.animal.to_lowercase().contains(&filter)
        });
        members
            .map(|member| member.status.session_id.clone())
            .collect()
    }

    /// Where the cursor is among `ids`. An agent at work says more than the main
    /// agent, whose chat is right behind the board.
    pub(super) fn chosen_agent(&self, ids: &[String]) -> Option<usize> {
        let chosen = self.activity_dashboard.board.agent.as_ref();
        chosen
            .and_then(|chosen| ids.iter().position(|id| id == chosen))
            .or(match ids.len() {
                0 => None,
                1 => Some(0),
                _ => Some(1),
            })
    }

    fn agent_lines(&self, board: &Board, ids: &[String], same_model: bool) -> Vec<AgentLine> {
        let this_chat = self.current_activity_session_id();
        let waits = self.board_waits(&this_chat, &board.crew);
        let project = self.session.working_dir.as_deref();
        let members = ids.iter().filter_map(|id| board.crew.get(id));
        members
            .map(|member| {
                let status = &member.status;
                let is_main = member.parent.is_none();
                let (state, activity, step_time) = doing(status, &waits, is_main, project);
                let worked = status.runtime.elapsed_secs.filter(|secs| *secs > 0);
                let mut model = String::new();
                if !same_model {
                    model.extend(model_name(status));
                }
                AgentLine {
                    depth: member.depth,
                    name: pack(&member.name),
                    animal: member.animal.clone(),
                    here: status.session_id == this_chat && !is_main,
                    state,
                    activity: pack(&activity),
                    step_time,
                    progress: progress_of(status, state),
                    total_time: worked.map_or(String::new(), short_time),
                    model,
                }
            })
            .collect()
    }

    fn live_view(&self, board: &Board, agent: &str) -> Option<LiveOwned> {
        let member = board.crew.get(agent)?;
        let status = &member.status;
        let this_chat = self.current_activity_session_id();
        let waits = self.board_waits(&this_chat, &board.crew);
        let project = self.session.working_dir.as_deref();
        let (state, activity, time) = doing(status, &waits, member.parent.is_none(), project);
        let peek = self.activity_dashboard.peek.as_ref().filter(|peek| {
            matches!(&peek.target, PeekTarget::Session { session_id } if session_id == agent)
        });
        let mut facts = vec![format!("{activity} {time}").trim().to_string()];
        facts.extend(model_words(status));
        let (used, limit) = (status.runtime.context_tokens, status.runtime.context_limit);
        if let (Some(used), Some(limit)) = (used, limit.filter(|limit| *limit > 0)) {
            let (used, limit) = (thousands(used), thousands(limit));
            facts.push(format!("{used} of {limit} tokens"));
        }
        match status.runtime.files_touched.len() {
            0 => {}
            1 => facts.push("1 file".to_string()),
            files => facts.push(format!("{files} files")),
        }
        let lines = live_lines(peek, status);
        let ended = !matches!(state, AgentState::Working | AgentState::NeedsYou);
        Some(LiveOwned {
            name: pack(&member.name),
            animal: member.animal.clone(),
            facts: pack(&facts.join(" · ")),
            tasks: tasks_of(peek, status, ended),
            lines,
            follow: self.activity_dashboard.peek_follow,
        })
    }

    fn reading(&self, board: &Board) -> Option<(BoardCursor, [String; 4])> {
        let state = &self.activity_dashboard.board;
        let newest = || board.posts.last().map(|number| Item::Post(*number));
        let first = || {
            board
                .needs
                .first()
                .map(|need| Item::Need(need.kind.clone()))
        };
        let gone = |item: &Item| match item {
            Item::Need(kind) => !board.needs.iter().any(|need| need.kind == *kind),
            Item::Post(number) => !board.posts.contains(number),
        };
        let chosen = state.cursor.clone().filter(|item| !gone(item));
        match chosen.or_else(newest).or_else(first)? {
            Item::Need(kind) => {
                let place = board.needs.iter().position(|need| need.kind == kind)?;
                let NeedItem { line, text, .. } = &board.needs[place];
                let title = format!("{} {}", line.who, line.what);
                let read = [String::new(), title, line.age.clone(), text.clone()];
                Some((BoardCursor::Need(place), read))
            }
            Item::Post(number) => {
                let place = board.posts.iter().position(|post| *post == number)?;
                let post = state.posts.get(number)?;
                let route = pack(&state.posts.route(post, &board.crew));
                let note = when(post.at_ms, now_ms());
                let read = [format!("#{number}"), route, note, reading_text(post)];
                Some((BoardCursor::Post(place), read))
            }
        }
    }

    /// Everything the open part of the board shows.
    pub(in crate::tui::app::activity_dashboard) fn board_frame(&self) -> BoardFrame {
        let board = self.board();
        let dashboard = &self.activity_dashboard;
        let state = &dashboard.board;
        let part = dashboard.active_tab;
        let mut cursor = BoardCursor::Nothing;
        let mut reading = None;
        let mut agents = Vec::new();
        let mut nodes = Vec::new();
        let mut live = None;
        let mut models: Vec<String> = board
            .crew
            .members
            .iter()
            .filter_map(|member| model_name(&member.status))
            .collect();
        models.sort();
        models.dedup();
        let same_model = (models.len() == 1).then(|| models.remove(0));
        if part == ActivityTab::Board {
            if let Some((at, text)) = self.reading(&board) {
                cursor = at;
                reading = Some(text);
            }
        } else {
            let ids = if part == ActivityTab::Graph {
                let graph = self.board_graph(&board);
                nodes = graph.nodes;
                graph.ids
            } else {
                let ids = self.agent_ids(&board);
                agents = self.agent_lines(&board, &ids, same_model.is_some());
                ids
            };
            if let Some(place) = self.chosen_agent(&ids) {
                cursor = BoardCursor::Agent(place);
                live = self.live_view(&board, &ids[place]);
            }
        }
        let posts = board
            .posts
            .iter()
            .filter_map(|number| state.posts.get(*number));
        let project = dashboard
            .snapshot
            .as_ref()
            .and_then(|s| s.project_root.as_deref());
        let project =
            super::super::project_display_name(project, self.session.working_dir.as_deref());
        let branch = dashboard
            .snapshot
            .as_ref()
            .and_then(|s| s.branch.as_deref());
        let title = match branch {
            Some(branch) => format!("{project} ({branch})"),
            None => project,
        };
        BoardFrame {
            title: pack(&one_line(&title)),
            tally: self.swarm_tally(),
            tab: part,
            tab_counts: self.dashboard_tab_counts(),
            filter: pack(&dashboard.filter_query),
            marked: board.marked,
            marked_kind: board.needs.get(board.marked).map(|need| need.kind.clone()),
            cursor,
            posts: match part {
                ActivityTab::Board => posts.map(|p| state.posts.line(p, &board.crew)).collect(),
                _ => Vec::new(),
            },
            posts_total: state.posts.items().len(),
            follow: !matches!(state.cursor, Some(Item::Post(_))),
            reading,
            enlarged: state.enlarged,
            agents,
            same_model,
            graph: nodes,
            live,
            scroll: state.scroll,
            prompt: dashboard.inline_prompt(),
            can_return: self.has_session_return_target(),
            notice: dashboard.status_banner.as_deref().map(pack),
            needs: board.needs.into_iter().map(|need| need.line).collect(),
            memory: state.frame.clone(),
        }
    }

    /// How many entries each list has.
    fn dashboard_tab_counts(&self) -> [usize; 5] {
        let Some(snapshot) = &self.activity_dashboard.snapshot else {
            return [0; 5];
        };
        let peers = &snapshot.peer_sessions;
        let of_peer = |parent: &str| peers.iter().any(|peer| peer.session_id == parent);
        let helpers = snapshot.subagents.len();
        let of_peers = snapshot.subagents.iter();
        let of_peers = of_peers
            .filter(|sub| of_peer(&sub.parent_session_id))
            .count();
        let lists = [
            snapshot.my_swarm_members.len() + helpers - of_peers,
            peers.len() + of_peers,
            snapshot.background_tasks.len(),
            snapshot.runners.len(),
        ];
        let [swarm, peers, tasks, runners] = lists;
        [lists.iter().sum(), swarm, peers, tasks, runners]
    }
}

/// Words and tools of an agent, the newest last.
fn live_lines(peek: Option<&SessionPeekPayload>, status: &SwarmMemberStatus) -> Vec<String> {
    let lines: Vec<&str> = match peek {
        Some(peek) => peek.output_lines.iter().map(String::as_str).collect(),
        None => status
            .output_tail
            .iter()
            .flat_map(|tail| tail.lines())
            .collect(),
    };
    lines.into_iter().map(pack).collect()
}

fn tasks_of(
    peek: Option<&SessionPeekPayload>,
    status: &SwarmMemberStatus,
    ended: bool,
) -> Vec<(AgentState, String)> {
    let todos = peek
        .map(|peek| &peek.todos)
        .filter(|todos| !todos.is_empty());
    let todos = todos.unwrap_or(&status.todo_items);
    let tasks = todos.iter().map(|todo| {
        let state = match todo.status.as_str() {
            "completed" | "done" => AgentState::Done,
            "in_progress" if !ended => AgentState::Working,
            _ => AgentState::Idle,
        };
        (state, pack(&one_line(&todo.content)))
    });
    tasks.collect()
}
