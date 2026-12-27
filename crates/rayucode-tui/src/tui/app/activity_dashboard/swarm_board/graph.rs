//! Nodes of the graph: every agent, and tasks of the plan that have none yet.

use super::crew::{Crew, Waits, doing, progress_of};
use super::words::{first_sentence, short_time};
use crate::plan::PlanItem;
use crate::protocol::BackgroundTaskActivityItem;
use crate::tui::khmer_text::pack;
use rayucode_tui_render::swarm_board::{AgentState, GraphNode};
use std::collections::HashMap;

/// Planned tasks before the drawing gets crowded.
const MOST_PLANNED: usize = 12;

fn is_over(item: &PlanItem) -> bool {
    crate::plan::is_terminal_status(&item.status)
}

/// For each task of the plan the agent that works on it, if it is in the crew.
fn owner(item: &PlanItem, crew: &Crew) -> Option<usize> {
    crew.place(item.assigned_to.as_deref()?)
}

/// Agents that cannot start before others are done, by the plan.
pub(super) fn plan_waits<'a>(plan: &'a [PlanItem], crew: &Crew) -> HashMap<&'a str, Vec<String>> {
    let mut waits: HashMap<&str, Vec<String>> = HashMap::new();
    for item in plan.iter().filter(|item| !is_over(item)) {
        let (Some(agent), Some(own)) = (item.assigned_to.as_deref(), owner(item, crew)) else {
            continue;
        };
        for name in open_blockers(item, plan, crew, Some(own)) {
            let names = waits.entry(agent).or_default();
            if !names.contains(&name) {
                names.push(name);
            }
        }
    }
    waits
}

/// Names of what `item` waits for and that is not over yet.
fn open_blockers(
    item: &PlanItem,
    plan: &[PlanItem],
    crew: &Crew,
    own: Option<usize>,
) -> Vec<String> {
    let blockers = plan
        .iter()
        .filter(|other| item.blocked_by.contains(&other.id) && !is_over(other));
    blockers
        .filter_map(|other| match owner(other, crew) {
            Some(place) if Some(place) == own => None,
            Some(place) => Some(crew.members[place].name.clone()),
            None => Some(first_sentence(&other.content)),
        })
        .collect()
}

pub(super) struct Graph {
    pub nodes: Vec<GraphNode>,
    /// The session of each node, or the id of its task in the plan.
    pub ids: Vec<String>,
}

pub(super) fn graph(
    crew: &Crew,
    waits: &Waits<'_>,
    plan: &[PlanItem],
    watchers: &[BackgroundTaskActivityItem],
    project: Option<&str>,
    filter: &str,
) -> Graph {
    let mut nodes = Vec::new();
    let mut ids = Vec::new();
    let faded = |name: &str, animal: &str| {
        !filter.is_empty()
            && !name.to_lowercase().contains(filter)
            && !animal.to_lowercase().contains(filter)
    };
    for member in &crew.members {
        let (state, mut activity, step_time) =
            doing(&member.status, waits, member.parent.is_none(), project);
        // The lines say who they are.
        let others = waits.others.get(member.status.session_id.as_str());
        if let Some(others) = others.filter(|o| state == AgentState::Waiting && o.len() > 1) {
            activity = format!("waits for {} agents", others.len());
        }
        let worked = member.status.runtime.elapsed_secs.filter(|secs| *secs > 0);
        nodes.push(GraphNode {
            name: pack(&member.name),
            animal: member.animal.clone(),
            state,
            activity: pack(&activity),
            step_time,
            progress: progress_of(&member.status, state),
            total_time: worked.map_or(String::new(), short_time),
            parent: member.parent,
            waits_for: Vec::new(),
            faded: faded(&member.name, &member.animal),
        });
        ids.push(member.status.session_id.clone());
    }
    // Tasks that wait for others have no agent before those are done.
    let mut place_of_task: HashMap<&str, usize> = HashMap::new();
    let mut planned = 0;
    for item in plan {
        if let Some(place) = owner(item, crew) {
            place_of_task.insert(&item.id, place);
        } else if !is_over(item) && planned < MOST_PLANNED && !crew.members.is_empty() {
            planned += 1;
            place_of_task.insert(&item.id, nodes.len());
            let blockers = open_blockers(item, plan, crew, None);
            let name = first_sentence(&item.content);
            nodes.push(GraphNode {
                faded: faded(&name, ""),
                name: pack(&name),
                state: AgentState::Planned,
                activity: pack(&match blockers.as_slice() {
                    [] => "not started yet".to_string(),
                    names => format!("starts after {}", super::crew::some_names(names)),
                }),
                parent: Some(0),
                ..Default::default()
            });
            ids.push(item.id.clone());
        }
    }
    for item in plan.iter().filter(|item| !is_over(item)) {
        let Some(&place) = place_of_task.get(item.id.as_str()) else {
            continue;
        };
        for blocker in plan
            .iter()
            .filter(|b| item.blocked_by.contains(&b.id) && !is_over(b))
        {
            if let Some(&other) = place_of_task.get(blocker.id.as_str())
                && other != place
                && !nodes[place].waits_for.contains(&other)
            {
                nodes[place].waits_for.push(other);
            }
        }
    }
    for watcher in watchers.iter().filter(|task| task.is_watcher) {
        let Some(place) = crew.place(&watcher.session_id) else {
            continue;
        };
        for member in super::crew::watched(watcher, crew) {
            if let Some(other) = crew.place(&member.status.session_id)
                && !nodes[place].waits_for.contains(&other)
            {
                nodes[place].waits_for.push(other);
            }
        }
    }
    Graph { nodes, ids }
}
