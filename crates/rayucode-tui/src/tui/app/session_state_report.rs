//! `/context debug`: the state of this window and its session, for support.

use super::{App, ProcessingStatus};
use crate::tui::TuiState;

pub(super) fn session_state_report(app: &App) -> String {
    let cwd = std::env::current_dir()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| "unknown".to_string());
    let terminal_size = crossterm::terminal::size()
        .map(|(w, h)| format!("{}x{}", w, h))
        .unwrap_or_else(|_| "unknown".to_string());
    let active_session_id = app
        .active_client_session_id()
        .unwrap_or(app.session.id.as_str())
        .to_string();
    let todos = crate::todo::load_todos(active_session_id.as_str()).unwrap_or_default();

    let (provider_name, model_name, reasoning_effort, service_tier, transport, total_tokens) =
        if app.is_remote {
            (
                app.remote_provider_name
                    .clone()
                    .unwrap_or_else(|| app.provider.name().to_string()),
                app.remote_provider_model
                    .clone()
                    .unwrap_or_else(|| app.provider.model()),
                app.remote_reasoning_effort.clone(),
                app.remote_service_tier.clone(),
                app.remote_transport.clone(),
                app.remote_total_tokens,
            )
        } else {
            (
                app.provider.name().to_string(),
                app.provider.model(),
                app.provider.reasoning_effort(),
                app.provider.service_tier(),
                app.provider.transport(),
                Some((
                    app.token_accounting.total_input_tokens,
                    app.token_accounting.total_output_tokens,
                )),
            )
        };

    let pending_images = app.pending_images.len();
    let queued_messages = app.queued_messages.len();
    let soft_interrupts = app.pending_soft_interrupts.len();
    let side_panel_pages = app.side_panel.pages.len();
    let focused_side_panel = app.side_panel.focused_page_id.as_deref().unwrap_or("none");

    let mut todo_lines = String::new();
    if todos.is_empty() {
        todo_lines.push_str("- none\n");
    } else {
        for todo in todos.iter().take(8) {
            let (confidence_label, confidence) = if todo.status == "completed" {
                ("done", todo.completion_confidence.or(todo.confidence))
            } else {
                ("confidence", todo.confidence)
            };
            let confidence = confidence
                .map(|state| state.as_str().to_string())
                .unwrap_or_else(|| "?".to_string());
            todo_lines.push_str(&format!(
                "- [{}|{}|{} {}] {}\n",
                todo.status, todo.priority, confidence_label, confidence, todo.content
            ));
        }
        if todos.len() > 8 {
            todo_lines.push_str(&format!("- … {} more\n", todos.len() - 8));
        }
    }

    let mut context_report = String::new();
    context_report.push_str("Session Context\n\n");
    context_report.push_str("Runtime\n");
    context_report.push_str(&format!("- session id: {}\n", active_session_id));
    context_report.push_str(&format!("- session name: {}\n", app.session.display_name()));
    context_report.push_str(&format!(
        "- mode: {}{}{}\n",
        if app.is_remote { "remote" } else { "local" },
        if app.is_replay { ", replay" } else { "" },
        if app.session.is_canary {
            ", self-dev"
        } else {
            ""
        }
    ));
    context_report.push_str(&format!("- provider: {}\n", provider_name));
    context_report.push_str(&format!("- model: {}\n", model_name));
    context_report.push_str(&format!(
        "- reasoning effort: {}\n",
        reasoning_effort.as_deref().unwrap_or("default")
    ));
    context_report.push_str(&format!(
        "- service tier: {}\n",
        service_tier.as_deref().unwrap_or("default")
    ));
    context_report.push_str(&format!(
        "- transport: {}\n",
        transport.as_deref().unwrap_or("default")
    ));
    context_report.push_str(&format!("- cwd: {}\n", cwd));
    context_report.push_str(&format!("- terminal: {}\n", terminal_size));
    context_report.push_str(&format!(
        "- features: memory={}, swarm={}\n",
        if app.memory_enabled { "on" } else { "off" },
        if app.swarm_enabled { "on" } else { "off" }
    ));
    context_report.push_str(&format!(
        "- processing: {}\n",
        match &app.status {
            ProcessingStatus::Idle => "idle".to_string(),
            ProcessingStatus::Sending => "sending".to_string(),
            ProcessingStatus::Connecting(phase) => format!("connecting ({})", phase),
            ProcessingStatus::Thinking(_) => "thinking".to_string(),
            ProcessingStatus::Streaming => "streaming".to_string(),
            ProcessingStatus::WaitingForNetwork { listener } =>
                format!("waiting for network ({})", listener),
            ProcessingStatus::RunningTool(name) => format!("running tool ({})", name),
        }
    ));
    if let Some((input, output)) = total_tokens {
        context_report.push_str(&format!("- session tokens: ↑{} ↓{}\n", input, output));
    }
    context_report.push_str("\nSession State\n");
    context_report.push_str(&format!(
        "- queue mode: {}\n- queued messages: {}\n- interleave pending: {}\n- soft interrupts pending: {}\n- pasted snippets buffered: {}\n- pending images: {}\n- active skill: {}\n- autonomy mode: {}\n- subagent status: {}\n- provider session id: {}\n- status notice: {}\n- last stream error: {}\n- stashed input: {}\n",
        if app.queue_mode { "on" } else { "off" },
        queued_messages,
        if app.interleave_message.is_some() { "yes" } else { "no" },
        soft_interrupts,
        app.pasted_contents.len(),
        pending_images,
        app.active_skill.as_deref().unwrap_or("none"),
        app.improve_mode
            .map(|mode| mode.status_label())
            .unwrap_or("inactive"),
        app.subagent_status.as_deref().unwrap_or("idle"),
        app.provider_session_id.as_deref().unwrap_or("none"),
        app.status_notice()
            .as_deref()
            .unwrap_or("none"),
        app.last_stream_error.as_deref().unwrap_or("none"),
        if app.stashed_input.is_some() { "yes" } else { "no" },
    ));
    context_report.push_str("\nTodos\n");
    context_report.push_str(&todo_lines);
    context_report.push_str("\nSide Panel\n");
    context_report.push_str(&format!(
        "- pages: {}\n- focused page: {}\n",
        side_panel_pages, focused_side_panel
    ));

    if let Some(page) = app.side_panel.focused_page() {
        context_report.push_str(&format!(
            "- focused title: {}\n- focused source: {} ({})\n- focused content chars: {}\n",
            page.title,
            page.source.as_str(),
            page.format.as_str(),
            page.content.len(),
        ));
    }

    if app.swarm_enabled {
        context_report.push_str("\nSwarm\n");
        context_report.push_str(&format!(
            "- plan items: {}\n- remote members: {}\n- connected clients: {}\n",
            app.swarm_plan_items.len(),
            app.remote_swarm_members.len(),
            app.remote_client_count
                .map(|count| count.to_string())
                .unwrap_or_else(|| "n/a".to_string()),
        ));
    }
    context_report
}
