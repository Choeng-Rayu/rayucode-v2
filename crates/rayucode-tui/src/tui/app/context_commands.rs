//! `/context`, `/context summary`, `/autocompact` and `/compact <what to keep>`.
//!
//! Only the engine knows what it sends to the AI, so it answers all of them.
//! It also answers while the AI is working.

use super::{App, DisplayMessage, RemoteCompaction};
use crate::context_usage::{ContextUsage, Estimate, PartId};
use crate::tui::TuiState;
use crate::tui::backend::RemoteConnection;
use anyhow::Result;

#[derive(Debug, PartialEq, Eq)]
enum Command {
    Context {
        all: bool,
    },
    /// What the AI knows of the messages that were compacted.
    Summary,
    /// The state of this window, for support.
    Debug,
    AutoCompact(Vec<String>),
    Compact(Option<String>),
    /// Show how the command is used.
    Help(&'static str),
}

fn parse(input: &str) -> Option<Command> {
    let input = input.trim();
    let (name, rest) = match input.split_once(char::is_whitespace) {
        Some((name, rest)) => (name, rest.trim()),
        None => (input, ""),
    };
    Some(match (name, rest) {
        ("/context", "") => Command::Context { all: false },
        ("/context", "all") => Command::Context { all: true },
        ("/context", "summary") => Command::Summary,
        ("/context", "debug") => Command::Debug,
        ("/context", _) => Command::Help("context"),
        ("/autocompact", "help") => Command::Help("autocompact"),
        ("/autocompact", size) => {
            Command::AutoCompact(size.split_whitespace().map(str::to_string).collect())
        }
        ("/compact", "help") => Command::Help("compact"),
        ("/compact", "mode") => return None,
        ("/compact", mode) if mode.starts_with("mode ") => return None,
        ("/compact", "") => Command::Compact(None),
        ("/compact", keep) => Command::Compact(Some(keep.to_string())),
        _ => return None,
    })
}

/// Whether `input` was one of these commands.
pub(in crate::tui::app) async fn handle_remote(
    app: &mut App,
    remote: &mut RemoteConnection,
    input: &str,
) -> Result<bool> {
    match parse(input) {
        None => return Ok(false),
        Some(Command::Help(topic)) => show_help(app, topic),
        Some(Command::Debug) => show_state(app),
        Some(Command::Context { all }) => {
            remote
                .runtime_command("context", vec!["usage".into()])
                .await?;
            app.remote_compaction.show_all_of_context = all;
            app.remote_compaction.asked_for_context = true;
        }
        Some(Command::Summary) => {
            remote
                .runtime_command("context", vec!["summary".into()])
                .await?;
            app.remote_compaction.asked_for_context = true;
        }
        Some(Command::AutoCompact(size)) => {
            remote.runtime_command("autocompact", size).await?;
        }
        Some(Command::Compact(keep)) => {
            if app.is_processing {
                app.push_display_message(DisplayMessage::system(
                    "📦 The chat is compacted as soon as the AI has finished this turn.",
                ));
            } else {
                app.set_status_notice("Requesting compaction");
            }
            remote.compact(keep).await?;
        }
    }
    Ok(true)
}

fn show_state(app: &mut App) {
    let report = super::session_state_report::session_state_report(app);
    app.push_display_message(DisplayMessage::system(report).with_title("Context"));
}

fn show_help(app: &mut App, topic: &str) {
    if let Some(help) = app.command_help(topic) {
        app.push_display_message(DisplayMessage::system(help).with_title("Help"));
    }
}

/// Whether `error` came from an engine on another computer that is older than
/// this window. It knows `context` only without anything behind it.
pub(in crate::tui::app) fn explain_older_engine(app: &mut App, error: &str) -> bool {
    let asked = std::mem::take(&mut app.remote_compaction.asked_for_context);
    if !asked || !error.contains("accepts only") {
        return false;
    }
    app.push_display_message(
        DisplayMessage::system(
            "The Rayu of this chat is older than this window, so it cannot tell what fills the context. Update it there: rayu update\nThis is what this window knows:",
        )
        .with_title("Context"),
    );
    show_state(app);
    true
}

/// How an answer of the engine is shown, if it is for one of these commands. An
/// older engine on another computer answers `/context` in words.
pub(in crate::tui::app) fn card_for(
    state: &mut RemoteCompaction,
    command: &str,
    data: &serde_json::Value,
    text: &str,
) -> Option<DisplayMessage> {
    if command == "autocompact" {
        return Some(DisplayMessage::system(text).with_title("Auto-compact"));
    }
    if command != "context" {
        return None;
    }
    state.asked_for_context = false;
    if data.get("summary").is_some() {
        return Some(DisplayMessage::system(text).with_title("Context"));
    }
    let all = std::mem::take(&mut state.show_all_of_context);
    let usage: ContextUsage = match serde_json::from_value(data["context_usage"].clone()) {
        Ok(usage) => usage,
        Err(error) => {
            crate::logging::info(&format!("No context card for this answer: {error}"));
            return None;
        }
    };
    Some(card(usage, all))
}

/// See `ui_messages/context_usage.rs`, which draws it.
fn card(usage: ContextUsage, all: bool) -> DisplayMessage {
    DisplayMessage::context(serde_json::json!({ "usage": usage, "all": all }).to_string())
}

/// `/context` in a window that runs without the engine, such as an ambient one.
pub(in crate::tui::app) fn handle_local(app: &mut App, input: &str) -> bool {
    let all = match parse(input) {
        Some(Command::Context { all }) => all,
        Some(Command::Help(topic)) => {
            show_help(app, topic);
            return true;
        }
        Some(Command::Debug) => {
            show_state(app);
            return true;
        }
        Some(Command::AutoCompact(_)) => {
            app.push_display_message(DisplayMessage::system(
                "/autocompact works in a normal chat.",
            ));
            return true;
        }
        Some(Command::Summary) => {
            app.push_display_message(DisplayMessage::system(
                "/context summary works in a normal chat.",
            ));
            return true;
        }
        // Handled elsewhere in such a window.
        Some(Command::Compact(_)) | None => return false,
    };
    let info = app.context_info();
    let mut estimate = Estimate::default();
    let own = info.system_prompt_chars
        + info.session_context_chars
        + info.selfdev_chars
        + info.prompt_overlay_chars
        + info.preferred_tools_chars;
    let files = info.project_agents_md_chars + info.global_agents_md_chars;
    for (part, name, chars) in [
        (PartId::SystemPrompt, "Rayu's instructions", own),
        (PartId::InstructionFiles, "Your files", files),
        (PartId::Skills, "Skills", info.skills_chars),
        (PartId::BuiltInTools, "Tools", info.tool_defs_chars),
    ] {
        estimate.add(part, name, chars);
    }
    estimate.add_chat(&app.session);
    let usage = estimate.usage(
        app.provider.model(),
        app.context_limit,
        crate::session_telemetry::context_size(&app.session),
        None,
    );
    app.push_display_message(card(usage, all));
    true
}

#[cfg(test)]
#[path = "context_commands_tests.rs"]
mod tests;
