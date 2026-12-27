//! What the lists of the dashboard say about a row: its name, whether it needs
//! the user, whether it can be tried again, its place, and the text a filter
//! finds it by.

use crate::protocol::{
    AgentAttentionKind, AutonomousRunnerItem, AutonomousRunnerKind, BackgroundTaskActivityItem,
    SubagentActivityItem, SwarmMemberStatus,
};
use rayucode_tui_render::agent_activity::format_agent_live_activity;

pub(super) fn member_display_label(member: &SwarmMemberStatus) -> String {
    member
        .friendly_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| member.session_id.chars().take(8).collect())
}

pub(super) fn member_needs_attention(member: &SwarmMemberStatus) -> bool {
    if member.runtime.pending_attention.is_some()
        || member.runtime.stalled_secs.is_some_and(|secs| secs > 0)
    {
        return true;
    }
    matches!(
        member.status.to_ascii_lowercase().as_str(),
        "failed" | "crashed" | "blocked" | "waiting_network"
    )
}

pub(super) fn member_is_retryable(member: &SwarmMemberStatus) -> bool {
    if member.runtime.stalled_secs.is_some_and(|secs| secs > 0) {
        return true;
    }
    if member.runtime.pending_attention.as_ref().is_some_and(|a| {
        matches!(
            a.kind,
            AgentAttentionKind::Failed | AgentAttentionKind::Stalled
        )
    }) {
        return true;
    }
    if member.runtime.live_status.as_ref().is_some_and(|ls| {
        matches!(
            ls.phase.to_ascii_lowercase().as_str(),
            "failed" | "error" | "crashed" | "blocked" | "stalled"
        )
    }) {
        return true;
    }
    matches!(
        member.status.to_ascii_lowercase().as_str(),
        "failed" | "error" | "crashed" | "blocked" | "stalled"
    )
}

pub(super) fn member_is_terminal_status(status: &str) -> bool {
    matches!(
        status.to_ascii_lowercase().as_str(),
        "completed"
            | "done"
            | "stopped"
            | "closed"
            | "exited"
            | "cancelled"
            | "canceled"
            | "failed"
            | "crashed"
    )
}

pub(super) fn subagent_needs_attention(sub: &SubagentActivityItem) -> bool {
    matches!(
        sub.status.to_ascii_lowercase().as_str(),
        "failed" | "error" | "crashed"
    )
}

pub(super) fn bg_task_needs_attention(task: &BackgroundTaskActivityItem) -> bool {
    task.stalled
        || matches!(
            task.status.to_ascii_lowercase().as_str(),
            "failed" | "error"
        )
}

pub(super) fn runner_needs_attention(runner: &AutonomousRunnerItem) -> bool {
    matches!(
        runner.status.to_ascii_lowercase().as_str(),
        "failed" | "error" | "blocked"
    )
}

pub(super) fn member_searchable_text(member: &SwarmMemberStatus) -> String {
    let formatted = format_agent_live_activity(member);
    let mut parts = vec![
        member.session_id.as_str(),
        member.status.as_str(),
        formatted.summary.as_str(),
    ];
    if let Some(name) = member.friendly_name.as_deref() {
        parts.push(name);
    }
    if let Some(task) = member.task_label.as_deref() {
        parts.push(task);
    }
    if let Some(role) = member.role.as_deref() {
        parts.push(role);
    }
    if let Some(detail) = member.detail.as_deref() {
        parts.push(detail);
    }
    if let Some(swarm) = member.runtime.swarm_label.as_deref() {
        parts.push(swarm);
    }
    if let Some(model) = member.runtime.model.as_deref() {
        parts.push(model);
    }
    if let Some(attn) = member.runtime.pending_attention.as_ref() {
        parts.push(attn.summary.as_str());
    }
    for file in &member.runtime.files_touched {
        parts.push(file.as_str());
    }
    parts.join(" ").to_ascii_lowercase()
}

pub(super) fn subagent_searchable_text(sub: &SubagentActivityItem) -> String {
    let mut parts = vec![
        sub.subagent_id.as_str(),
        sub.parent_session_id.as_str(),
        sub.kind.as_str(),
        sub.label.as_str(),
        sub.role.as_str(),
        sub.status.as_str(),
    ];
    if let Some(ls) = sub.live_status.as_ref() {
        if let Some(tool) = ls.tool_name.as_deref() {
            parts.push(tool);
        }
        if let Some(intent) = ls.tool_intent.as_deref() {
            parts.push(intent);
        }
    }
    parts.join(" ").to_ascii_lowercase()
}

pub(super) fn bg_task_searchable_text(task: &BackgroundTaskActivityItem) -> String {
    let mut parts = vec![
        task.task_id.as_str(),
        task.tool_name.as_str(),
        task.session_id.as_str(),
        task.status.as_str(),
    ];
    if let Some(name) = task.display_name.as_deref() {
        parts.push(name);
    }
    if let Some(owner) = task.owner_label.as_deref() {
        parts.push(owner);
    }
    if let Some(label) = task.progress_label.as_deref() {
        parts.push(label);
    }
    parts.join(" ").to_ascii_lowercase()
}

pub(super) fn runner_searchable_text(runner: &AutonomousRunnerItem) -> String {
    let kind_str = match runner.kind {
        AutonomousRunnerKind::Overnight => "overnight",
        AutonomousRunnerKind::Ambient => "ambient",
        AutonomousRunnerKind::Reminder => "reminder",
    };
    let mut parts = vec![
        runner.id.as_str(),
        kind_str,
        runner.title.as_str(),
        runner.status.as_str(),
    ];
    if let Some(detail) = runner.detail.as_deref() {
        parts.push(detail);
    }
    parts.join(" ").to_ascii_lowercase()
}

pub(super) fn member_sort_rank<'a>(
    member: &'a SwarmMemberStatus,
    current_session_id: &str,
) -> (u8, u8, &'a str) {
    let is_self_or_coord = if member.session_id == current_session_id {
        0
    } else if member.role.as_deref() == Some("coordinator") {
        1
    } else {
        2
    };
    let status_rank = if member_needs_attention(member) {
        0
    } else if rayucode_tui_render::swarm_gallery::is_active_status(&member.status) {
        1
    } else if matches!(
        member.status.to_ascii_lowercase().as_str(),
        "waiting" | "ready" | "spawned" | "idle"
    ) {
        2
    } else {
        3
    };
    (is_self_or_coord, status_rank, member.session_id.as_str())
}
