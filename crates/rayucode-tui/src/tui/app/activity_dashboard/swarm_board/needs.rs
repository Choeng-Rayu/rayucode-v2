//! What waits for the user: questions for a permission, plans, and agents in
//! trouble. Built anew for every frame, so an answered one is simply gone.

use super::crew::{Crew, CrewMember, Waits, state_of};
use super::words::{long_time, one_line, reason, short_time};
use crate::protocol::SwarmPlanProposal;
use crate::tui::app::permission_dialog::PendingPermissionPrompt;
use crate::tui::khmer_text::pack;
use rayucode_tui_render::swarm_board::{AgentState, Need};

/// What the keys can do about it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum NeedKind {
    /// The id of the request.
    Permission(String),
    /// The agent that proposed the plan.
    Plan(String),
    /// The agent that is stuck or has failed.
    Trouble(String),
}

pub(super) struct NeedItem {
    pub kind: NeedKind,
    /// The agent it is about.
    pub agent: String,
    pub line: Need,
    /// Markdown to read before the answer.
    pub text: String,
}

fn is_shell(tool: &str) -> bool {
    matches!(tool, "bash" | "shell" | "run_command")
}

/// "wants to run a command"
fn wish(tool: &str) -> String {
    let tool = tool.strip_prefix("functions.").unwrap_or(tool);
    match tool {
        _ if is_shell(tool) => "wants to run a command".to_string(),
        "write" => "wants to write a file".to_string(),
        "edit" | "multiedit" | "apply_patch" | "patch" | "notebook_edit" => {
            "wants to change a file".to_string()
        }
        "webfetch" | "open" | "browser" => "wants to open a page".to_string(),
        _ => {
            let name = tool.strip_prefix("mcp__").unwrap_or(tool);
            format!("wants to use {}", name.replace("__", " ").replace('_', " "))
        }
    }
}

fn permission(prompt: &PendingPermissionPrompt, agent: String, crew: &Crew) -> NeedItem {
    let who = crew.get(&agent).map_or("Main agent", |member| &member.name);
    // The description is what the server says about the call. The preview is the
    // command or file itself.
    let detail = prompt
        .input_preview
        .as_deref()
        .unwrap_or(&prompt.description);
    let tool = prompt.tool_name.trim_start_matches("functions.");
    let warning = match prompt.risk_tier.as_deref() {
        Some("catastrophic") => Some("can destroy your files".to_string()),
        // It deletes or overwrites something, and it is not clear what.
        Some("confirm") if is_shell(tool) => Some("look closely".to_string()),
        _ => None,
    };
    let mut text = format!("**{who}** {}.", wish(&prompt.tool_name));
    if !prompt.details.is_empty() {
        text.push_str("\n\n");
        text.push_str(&prompt.details);
    }
    NeedItem {
        kind: NeedKind::Permission(prompt.request_id.clone()),
        line: Need {
            state: AgentState::NeedsYou,
            who: pack(who),
            what: wish(&prompt.tool_name),
            detail: detail.lines().map(|line| pack(&one_line(line))).collect(),
            warning,
            age: short_time(prompt.asked_at.elapsed().as_secs()),
            keys: vec![
                ("y", "allow once"),
                ("a", "allow for this session"),
                ("n", "deny"),
            ],
        },
        agent,
        text,
    }
}

fn plan(proposal: &SwarmPlanProposal, crew: &Crew, now_ms: u64) -> NeedItem {
    let who = crew.name_of(&proposal.proposer);
    let count = proposal.items.len();
    let tasks = if count == 1 { "task" } else { "tasks" };
    let name_of = |id: &String| {
        let item = proposal.items.iter().find(|item| item.id == *id);
        item.map_or(id.clone(), |item| one_line(&item.content))
    };
    let mut text = format!("**{who}** proposes a plan with {count} {tasks}.\n");
    for item in &proposal.items {
        text.push_str(&format!("\n1. {}", one_line(&item.content)));
        if !item.blocked_by.is_empty() {
            let after: Vec<String> = item.blocked_by.iter().map(name_of).collect();
            text.push_str(&format!("  \n   after: {}", after.join(", ")));
        }
    }
    let all: Vec<String> = proposal
        .items
        .iter()
        .map(|i| one_line(&i.content))
        .collect();
    NeedItem {
        kind: NeedKind::Plan(proposal.proposer.session_id.clone()),
        agent: proposal.proposer.session_id.clone(),
        line: Need {
            state: AgentState::NeedsYou,
            who: pack(&who),
            what: format!("proposes a plan with {count} {tasks}"),
            detail: vec![pack(&all.join(" · "))],
            warning: None,
            age: short_time(now_ms.saturating_sub(proposal.at_ms) / 1000),
            keys: vec![("y", "accept"), ("n", "reject"), ("↵", "read")],
        },
        text,
    }
}

fn trouble(member: &CrewMember, state: AgentState) -> NeedItem {
    let status = &member.status;
    let full = status
        .detail
        .as_deref()
        .filter(|text| !text.trim().is_empty());
    let reason = full.map(reason);
    let blocker = status.runtime.todo_blocked_reason.as_deref().map(one_line);
    let silent = status.runtime.stalled_secs.filter(|secs| *secs > 0);
    let (what, detail) = match (state, silent) {
        (AgentState::Failed, _) => ("failed".to_string(), reason),
        (_, Some(secs)) => (
            format!("is stuck: no sign of life for {}", long_time(secs)),
            None,
        ),
        _ => ("cannot go on".to_string(), blocker.or(reason)),
    };
    let mut text = format!("**{}** {what}.", member.name);
    if let Some(detail) = full.or(detail.as_deref()) {
        text.push_str(&format!("\n\n> {}", one_line(detail)));
    }
    text.push_str("\n\n`r` lets it try again. `x` ends it. Its live view is under Agents.");
    let age = match state {
        AgentState::Failed => status.status_age_secs.map_or(String::new(), short_time),
        _ => String::new(),
    };
    NeedItem {
        kind: NeedKind::Trouble(status.session_id.clone()),
        agent: status.session_id.clone(),
        line: Need {
            state,
            who: pack(&member.name),
            what,
            detail: detail.iter().map(|detail| pack(detail)).collect(),
            warning: None,
            age,
            keys: vec![("r", "try again"), ("x", "end it"), ("o", "open its chat")],
        },
        text,
    }
}

/// Everything that waits, questions first and in the order they came.
/// `this_chat` is who asks when a question does not say so.
pub(super) fn needs<'a>(
    prompts: impl Iterator<Item = &'a PendingPermissionPrompt>,
    proposals: &[SwarmPlanProposal],
    crew: &Crew,
    waits: &Waits<'_>,
    this_chat: &str,
    now_ms: u64,
) -> Vec<NeedItem> {
    let mut needs: Vec<NeedItem> = prompts
        .map(|prompt| {
            let agent = prompt.agent.as_deref().unwrap_or(this_chat);
            permission(prompt, agent.to_string(), crew)
        })
        .collect();
    needs.extend(
        proposals
            .iter()
            .map(|proposal| plan(proposal, crew, now_ms)),
    );
    let mut in_trouble: Vec<NeedItem> = crew
        .members
        .iter()
        // Trouble of the main agent is in the chat with it.
        .filter(|member| member.parent.is_some())
        .filter_map(|member| {
            let state = state_of(&member.status, waits, false);
            matches!(state, AgentState::Stuck | AgentState::Failed).then(|| trouble(member, state))
        })
        .collect();
    in_trouble.sort_by_key(|need| need.line.state != AgentState::Failed);
    needs.extend(in_trouble);
    needs
}
