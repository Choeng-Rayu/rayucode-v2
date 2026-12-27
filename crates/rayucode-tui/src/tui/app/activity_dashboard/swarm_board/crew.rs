//! The agents of one swarm: who is the main agent, what each is called and what
//! it does right now.

use super::words::{first_sentence, long_time, one_line, reason, short_time, tool_words};
use crate::protocol::{
    AgentAttentionKind, BackgroundTaskActivityItem, SwarmMemberStatus, SwarmPostAgent,
};
use rayucode_tui_render::swarm_board::{AgentState, Progress};
use rayucode_tui_render::swarm_tally::SwarmTally;
use std::collections::{HashMap, HashSet};

/// Names are cut here. Longer ones push away what the agent does.
const NAME_CHARS: usize = 40;

pub(super) struct CrewMember {
    pub status: SwarmMemberStatus,
    pub parent: Option<usize>,
    pub depth: usize,
    /// "Login page", or "Main agent".
    pub name: String,
    /// "t-rex"
    pub animal: String,
}

/// The main agent first, then its agents in the order they were started, each
/// followed by its own agents.
#[derive(Default)]
pub(super) struct Crew {
    pub members: Vec<CrewMember>,
    places: HashMap<String, usize>,
}

/// Session ids carry the time of their start.
fn start_order(session_id: &str) -> (u64, &str) {
    let time = session_id
        .split('_')
        .find(|part| part.len() >= 12 && part.bytes().all(|b| b.is_ascii_digit()));
    let digits = time
        .unwrap_or("")
        .bytes()
        .map(|digit| u64::from(digit - b'0'));
    let time = digits.fold(0u64, |time, digit| {
        time.wrapping_mul(10).wrapping_add(digit)
    });
    (time, session_id)
}

/// The agent that started all the others around `session_id`.
pub(super) fn main_agent<'a>(
    members: &'a [SwarmMemberStatus],
    session_id: &str,
) -> Option<&'a str> {
    let find = |id: &str| members.iter().find(|member| member.session_id == id);
    let mut current = find(session_id)?;
    for _ in 0..members.len() {
        let parent = current.report_back_to_session_id.as_deref();
        match parent.filter(|id| *id != current.session_id).and_then(find) {
            Some(parent) => current = parent,
            None => break,
        }
    }
    Some(&current.session_id)
}

/// Those whom `main` started, directly or not. Without `main` itself.
fn agents_of<'a>(
    members: &'a [SwarmMemberStatus],
    main: &'a str,
) -> impl Iterator<Item = &'a SwarmMemberStatus> {
    let parents: HashMap<&str, &str> = members
        .iter()
        .filter_map(|m| {
            Some((
                m.session_id.as_str(),
                m.report_back_to_session_id.as_deref()?,
            ))
        })
        .collect();
    members.iter().filter(move |member| {
        let mut id = member.session_id.as_str();
        for _ in 0..members.len() {
            match parents.get(id) {
                Some(parent) if *parent == main => return member.session_id != main,
                Some(parent) => id = parent,
                None => return false,
            }
        }
        false
    })
}

fn task_name(member: &SwarmMemberStatus) -> Option<String> {
    let task = member.task_label.as_deref().map(first_sentence)?;
    (!task.is_empty()).then(|| cut(task))
}

fn cut(name: String) -> String {
    if name.chars().count() <= NAME_CHARS {
        return name;
    }
    let short: String = name.chars().take(NAME_CHARS - 1).collect();
    format!("{}…", short.trim_end())
}

fn animal_name(member: &SwarmMemberStatus) -> String {
    let name = member.friendly_name.as_deref().map(one_line);
    name.filter(|name| !name.is_empty())
        .unwrap_or_else(|| member.session_id.chars().take(8).collect())
}

impl Crew {
    /// The swarm that `session_id` belongs to.
    pub fn new(members: &[SwarmMemberStatus], session_id: &str) -> Self {
        let mut crew = Self::default();
        let Some(main) = main_agent(members, session_id) else {
            return crew;
        };
        let mut children: HashMap<&str, Vec<&SwarmMemberStatus>> = HashMap::new();
        for member in agents_of(members, main) {
            if let Some(parent) = member.report_back_to_session_id.as_deref() {
                children.entry(parent).or_default().push(member);
            }
        }
        for agents in children.values_mut() {
            agents.sort_by_key(|member| start_order(&member.session_id));
        }
        let main = members.iter().find(|member| member.session_id == main);
        let mut next: Vec<(&SwarmMemberStatus, Option<usize>, usize)> =
            main.map(|main| (main, None, 0)).into_iter().collect();
        while let Some((member, parent, depth)) = next.pop() {
            let place = crew.members.len();
            if crew.places.contains_key(&member.session_id) {
                continue;
            }
            crew.places.insert(member.session_id.clone(), place);
            let animal = animal_name(member);
            crew.members.push(CrewMember {
                status: member.clone(),
                parent,
                depth,
                name: match parent {
                    None => "Main agent".to_string(),
                    Some(_) => task_name(member).unwrap_or_else(|| animal.clone()),
                },
                animal,
            });
            if let Some(agents) = children.get(member.session_id.as_str()) {
                next.extend(agents.iter().rev().map(|m| (*m, Some(place), depth + 1)));
            }
        }
        crew.tell_apart();
        crew
    }

    /// Agents with the same task are told apart by their animal.
    fn tell_apart(&mut self) {
        let mut seen: HashMap<String, usize> = HashMap::new();
        for member in &self.members {
            *seen.entry(member.name.clone()).or_default() += 1;
        }
        for member in &mut self.members {
            if seen.get(&member.name).is_some_and(|count| *count > 1)
                && member.name != member.animal
            {
                member.name = format!("{} ({})", member.name, member.animal);
            }
        }
    }

    pub fn place(&self, session_id: &str) -> Option<usize> {
        self.places.get(session_id).copied()
    }

    pub fn get(&self, session_id: &str) -> Option<&CrewMember> {
        self.members.get(self.place(session_id)?)
    }

    pub fn main(&self) -> Option<&CrewMember> {
        self.members.first()
    }

    /// How an agent is called, also when it has left the swarm.
    pub fn name_of(&self, agent: &SwarmPostAgent) -> String {
        if let Some(member) = self.get(&agent.session_id) {
            return member.name.clone();
        }
        let task = agent.task.as_deref().map(first_sentence).map(cut);
        task.filter(|task| !task.is_empty())
            .or_else(|| agent.name.as_deref().map(one_line))
            .unwrap_or_else(|| agent.session_id.chars().take(8).collect())
    }
}

/// What is known about waiting that is not in the status of an agent itself.
#[derive(Default)]
pub(super) struct Waits<'a> {
    /// Agents that ask for a permission, and for how many seconds.
    pub asking: HashMap<&'a str, u64>,
    /// Agents with a plan that nobody has answered.
    pub plans: HashSet<&'a str>,
    /// For whom an agent waits: the names, and how many there are.
    pub others: HashMap<&'a str, Vec<String>>,
    /// For how many seconds it has done that, when that is known.
    pub since: HashMap<&'a str, u64>,
}

/// Whether the turn of an agent is over. It may start a new one.
pub(super) fn has_ended(member: &SwarmMemberStatus) -> bool {
    matches!(
        member.status.as_str(),
        "ready" | "completed" | "done" | "stopped" | "closed" | "failed" | "crashed"
    )
}

/// The state of an agent, for counting and for its color.
pub(super) fn state_of(member: &SwarmMemberStatus, waits: &Waits<'_>, is_main: bool) -> AgentState {
    let id = member.session_id.as_str();
    if waits.asking.contains_key(id) || waits.plans.contains(id) {
        return AgentState::NeedsYou;
    }
    let attention = member.runtime.pending_attention.as_ref().map(|a| a.kind);
    match attention {
        Some(AgentAttentionKind::Question | AgentAttentionKind::Stdin) => {
            return AgentState::NeedsYou;
        }
        // Permissions of its agents are kept with the main agent.
        Some(AgentAttentionKind::Permission) if !is_main => return AgentState::NeedsYou,
        _ => {}
    }
    if member.runtime.stalled_secs.is_some_and(|secs| secs > 0) {
        return AgentState::Stuck;
    }
    match member.status.to_ascii_lowercase().as_str() {
        "failed" | "crashed" | "error" => AgentState::Failed,
        "blocked" | "waiting_network" => AgentState::Stuck,
        // It may have asked to be told when others are done, and works on.
        "running" | "streaming" | "thinking" => AgentState::Working,
        "stopped" | "closed" | "cancelled" => AgentState::Stopped,
        _ if waits.others.contains_key(id) => AgentState::Waiting,
        // The main agent is never done. It waits for the next message.
        "ready" | "completed" | "done" if !is_main && has_worked(member) => AgentState::Done,
        _ => AgentState::Idle,
    }
}

fn has_worked(member: &SwarmMemberStatus) -> bool {
    member.status != "ready" || member.runtime.elapsed_secs.is_some_and(|secs| secs > 0)
}

/// The agents around `session_id` in numbers, or nothing if there are none.
pub(super) fn tally(
    members: &[SwarmMemberStatus],
    session_id: &str,
    waits: &Waits<'_>,
) -> Option<SwarmTally> {
    let main = main_agent(members, session_id)?;
    let mut tally = SwarmTally::default();
    for member in agents_of(members, main) {
        match state_of(member, waits, false) {
            AgentState::NeedsYou => tally.needs_you += 1,
            AgentState::Stuck => tally.stuck += 1,
            AgentState::Failed => tally.failed += 1,
            AgentState::Working => tally.working += 1,
            AgentState::Waiting | AgentState::Idle | AgentState::Planned => tally.waiting += 1,
            AgentState::Done | AgentState::Stopped => tally.done += 1,
        }
    }
    (tally.agents() > 0).then_some(tally)
}

/// What an agent does, in words, and for how long it has done that.
pub(super) fn doing(
    member: &SwarmMemberStatus,
    waits: &Waits<'_>,
    is_main: bool,
    project: Option<&str>,
) -> (AgentState, String, String) {
    let state = state_of(member, waits, is_main);
    let id = member.session_id.as_str();
    let live = member.runtime.live_status.as_ref();
    let step = live.map_or(0, |live| live.step_ms.unwrap_or(live.elapsed_ms));
    let reason = member.detail.as_deref().map(reason);
    let reason = reason.filter(|reason| !reason.is_empty());
    let worked = member.runtime.elapsed_secs.filter(|secs| *secs > 0);
    let text = match state {
        AgentState::NeedsYou if waits.plans.contains(id) => "waits for you: its plan".into(),
        AgentState::NeedsYou => "waits for you".into(),
        AgentState::Stuck => {
            let silent = member.runtime.stalled_secs.filter(|secs| *secs > 0);
            match (silent, member.runtime.todo_blocked_reason.as_deref()) {
                (Some(secs), _) => format!("no sign of life for {}", long_time(secs)),
                (None, Some(blocker)) => format!("cannot go on: {}", one_line(blocker)),
                _ => reason.unwrap_or_else(|| "cannot go on".into()),
            }
        }
        AgentState::Failed => reason.map_or("failed".into(), |why| format!("failed: {why}")),
        AgentState::Waiting => {
            let names = waits.others.get(id).map_or(&[][..], Vec::as_slice);
            format!("waits for {}", some_names(names))
        }
        AgentState::Working => working_on(member, project),
        AgentState::Done => {
            let (done, total) = member.todo_progress.unwrap_or((0, 0));
            let word = if done < total {
                "ended after"
            } else {
                "done in"
            };
            worked.map_or("done".into(), |secs| format!("{word} {}", long_time(secs)))
        }
        AgentState::Stopped => worked.map_or("stopped".into(), |s| {
            format!("stopped after {}", long_time(s))
        }),
        AgentState::Idle | AgentState::Planned => match member.status.as_str() {
            "queued" | "spawned" => "starts in a moment".into(),
            _ if is_main => "waits for your next message".into(),
            _ => "ready".into(),
        },
    };
    let secs = match state {
        AgentState::NeedsYou => waits
            .asking
            .get(id)
            .copied()
            .or(member.runtime.wait_age_secs),
        AgentState::Waiting => waits
            .since
            .get(id)
            .copied()
            .or(member.runtime.wait_age_secs),
        AgentState::Working => Some(step / 1000),
        _ => None,
    };
    (state, text, secs.map_or(String::new(), short_time))
}

/// "Login page", "Login page and Cart", or "4 agents".
pub(super) fn some_names(names: &[String]) -> String {
    match names {
        [] => "other agents".to_string(),
        [one] => one.clone(),
        [one, two] => format!("{one} and {two}"),
        more => format!("{} agents", more.len()),
    }
}

fn working_on(member: &SwarmMemberStatus, project: Option<&str>) -> String {
    if let Some(reason) = member.runtime.wait_reason.as_deref().map(one_line)
        && !reason.is_empty()
    {
        return reason.replacen("Waiting", "waiting", 1);
    }
    let Some(live) = &member.runtime.live_status else {
        return "working".to_string();
    };
    if let Some(tool) = live.tool_name.as_deref().filter(|tool| !tool.is_empty()) {
        if let Some((done, total)) = live.batch_progress {
            return format!("doing {total} steps at once, {done} done");
        }
        let (intent, target) = (live.tool_intent.as_deref(), live.tool_target.as_deref());
        return tool_words(tool, intent, target, project);
    }
    match live.phase.as_str() {
        "thinking" => "thinking",
        "streaming" => "writing",
        "sending" | "connecting" => "waiting for the model",
        "compacting" => "shortening its chat",
        _ => "working",
    }
    .to_string()
}

pub(super) fn progress_of(member: &SwarmMemberStatus, state: AgentState) -> Option<Progress> {
    let (done, total) = member.todo_progress.filter(|(_, total)| *total > 0)?;
    let statuses = &member.runtime.todo_statuses;
    let running = statuses.iter().filter(|s| *s == "in_progress").count() as u32;
    // An agent that ended has no running task, even if its list says so.
    let goes_on = matches!(
        state,
        AgentState::Working | AgentState::NeedsYou | AgentState::Waiting | AgentState::Stuck
    );
    let running = if goes_on { running } else { 0 };
    Some(Progress {
        done,
        running,
        total,
    })
}

/// For whom the owner of a watcher waits.
pub(super) fn watched<'a>(
    watcher: &'a BackgroundTaskActivityItem,
    crew: &'a Crew,
) -> impl Iterator<Item = &'a CrewMember> {
    crew.members.iter().filter(|member| {
        let id = &member.status.session_id;
        let named = watcher.waiting_for.is_empty() || watcher.waiting_for.contains(id);
        named && !has_ended(&member.status) && *id != watcher.session_id && member.parent.is_some()
    })
}
