//! `/context` and `/autocompact`.
//!
//! A turn holds the agent until it is over, which can take many minutes. Both
//! commands answer during a turn as well, from the numbers of its last request.

use crate::agent::Agent;
use crate::agent::context_usage::token_breakdown;
use crate::compaction::{AutoCompactChoice, parse_auto_compact};
use crate::config::Config;
use crate::context_usage::{ContextUsage, EarlierChat, short_tokens};
use crate::provider::Provider;
use anyhow::{Result, anyhow, bail};
use rayucode_harness_api::RuntimeCommand;
use rayucode_provider_core::model_names::pretty_model_display_name;
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Mutex;

/// Everything but a turn needs the agent only for a moment.
const AGENT_WAIT: Duration = Duration::from_millis(150);

pub(super) fn handles(command: RuntimeCommand) -> bool {
    matches!(
        command,
        RuntimeCommand::Context | RuntimeCommand::Autocompact
    )
}

pub(super) async fn execute(
    agent: &Arc<Mutex<Agent>>,
    session_id: &str,
    provider: Option<Arc<dyn Provider>>,
    command: RuntimeCommand,
    args: &[String],
) -> Result<(Value, String)> {
    // Waiting for a turn would only delay the next request, such as a stop.
    let wait = match crate::turn_cancel_registry::has_active_turn(session_id) {
        true => Duration::ZERO,
        false => AGENT_WAIT,
    };
    if let Ok(mut agent) = tokio::time::timeout(wait, agent.lock()).await {
        return execute_with(&mut agent, command, args).await;
    }
    let just_started =
        || anyhow!("The AI has just started to work. Try this again in a few seconds.");
    if wants_summary(command, args) {
        let chat = crate::context_usage::earlier_chat_of_running_turn(session_id);
        return Ok(summary(&chat.ok_or_else(just_started)?));
    }
    let mut usage = crate::context_usage::of_running_turn(session_id).ok_or_else(just_started)?;
    // The model can be another one than that of the last request.
    if let Some(provider) = provider {
        usage.model = provider.model();
        usage.window = provider.context_window() as u64;
        if let Some(auto) = &mut usage.auto_compact {
            auto.listed_price_step = provider.price_step_tokens();
        }
    }
    if command == RuntimeCommand::Autocompact {
        let changed = choose(&usage, args)?;
        refresh_limit(&mut usage);
        let message = explain(&usage, changed);
        return Ok((light(&usage), message));
    }
    refresh_limit(&mut usage);
    only_usage(args)?;
    let message = usage.report();
    Ok((light(&usage), message))
}

pub(super) async fn execute_with(
    agent: &mut Agent,
    command: RuntimeCommand,
    args: &[String],
) -> Result<(Value, String)> {
    if wants_summary(command, args) {
        return Ok(summary(&agent.earlier_chat()));
    }
    let usage = agent.context_usage().await;
    if command == RuntimeCommand::Autocompact {
        let changed = choose(&usage, args)?;
        agent.refresh_compaction_budget();
        let usage = agent.context_usage().await;
        let message = explain(&usage, changed);
        return Ok((light(&usage), message));
    }
    let data = match only_usage(args)? {
        true => light(&usage),
        false => agent.runtime_context_snapshot().await,
    };
    Ok((data, usage.report()))
}

fn refresh_limit(usage: &mut ContextUsage) {
    if let Some(auto) = &mut usage.auto_compact {
        auto.refresh(&usage.model, usage.window as usize);
    }
}

/// `context usage` leaves out the prompt and the conversation themselves. A long
/// chat has megabytes of them.
fn only_usage(args: &[String]) -> Result<bool> {
    match args {
        [] => Ok(false),
        [arg] if matches!(arg.as_str(), "status" | "show" | "stats") => Ok(false),
        [arg] if arg == "usage" => Ok(true),
        _ => bail!("Usage: /context [summary]"),
    }
}

/// `context summary` tells what the AI knows of the messages that were
/// compacted. Without it nobody could see what a summary has lost.
fn wants_summary(command: RuntimeCommand, args: &[String]) -> bool {
    command == RuntimeCommand::Context && matches!(args, [arg] if arg == "summary")
}

fn summary(chat: &EarlierChat) -> (Value, String) {
    let answer = |text: Option<&str>, messages: usize, message: String| {
        (
            json!({ "summary": text, "summarized_messages": messages }),
            message,
        )
    };
    match chat {
        EarlierChat::Complete => answer(
            None,
            0,
            "Nothing was compacted in this chat, so the AI still has every message.".into(),
        ),
        EarlierChat::Summary { text, messages } => answer(
            Some(text),
            *messages,
            format!(
                "Instead of the first {messages} messages, the AI now gets this summary ({} tokens):\n\n{text}",
                short_tokens(crate::util::estimate_tokens(text) as u64),
            ),
        ),
        EarlierChat::ProviderOnly { messages } => answer(
            None,
            *messages,
            format!(
                "Instead of the first {messages} messages, the AI gets a summary that the provider has written. Only the provider can read it."
            ),
        ),
    }
}

fn light(usage: &ContextUsage) -> Value {
    json!({
        "context_window": usage.window,
        "token_breakdown": token_breakdown(usage),
        "context_usage": usage,
    })
}

/// What the user has just chosen for this model, if anything.
fn choose(usage: &ContextUsage, args: &[String]) -> Result<Option<AutoCompactChoice>> {
    let size = args.join(" ");
    if matches!(size.trim(), "" | "status" | "show") {
        return Ok(None);
    }
    if usage.auto_compact.is_none() {
        bail!("{} compacts long chats itself", usage.model);
    }
    let choice = parse_auto_compact(&size, usage.window as usize).map_err(anyhow::Error::msg)?;
    let tokens = match choice {
        AutoCompactChoice::Automatic => None,
        AutoCompactChoice::Tokens(tokens) => Some(tokens),
    };
    Config::set_model_auto_compact(&usage.model, tokens)?;
    Ok(Some(choice))
}

fn explain(usage: &ContextUsage, changed: Option<AutoCompactChoice>) -> String {
    let model = pretty_model_display_name(&usage.model);
    let Some(auto) = &usage.auto_compact else {
        return format!("{model} compacts long chats itself.");
    };
    let mut text = format!(
        "Auto-compact for {model}: at {} of {} tokens ({:.0}%)",
        short_tokens(auto.at),
        short_tokens(usage.window),
        usage.percent(auto.at),
    );
    text.push_str(match (changed, auto.chosen) {
        (Some(_), true) => ". Saved for all your chats on this model",
        (Some(_), false) => ", the automatic size again",
        (None, true) => ", chosen by you",
        (None, false) => ", the automatic size",
    });
    if let Some(step) = auto.price_step.map(short_tokens) {
        if !auto.chosen {
            text.push_str(&format!(", because above {step} this model costs more"));
        } else if auto.price_step < Some(auto.at) {
            text.push_str(&format!(". Above {step} this model costs more"));
        }
    }
    text.push('.');
    if let Some(AutoCompactChoice::Tokens(asked)) = changed
        && asked as u64 > auto.at
    {
        text.push_str(
            " That is the most for this model, because writing the summary needs some room.",
        );
    }
    text.push_str(&format!("\nThis chat has {} now", short_tokens(usage.used)));
    text.push_str(match usage.used >= auto.at {
        true => ", so it is compacted with the next message.",
        false => ".",
    });
    if changed.is_none() {
        text.push_str("\nAnother size: /autocompact 300k, 1M or 50%");
        if auto.chosen {
            text.push_str(&format!(
                "\nBack to the automatic size ({}): /autocompact auto",
                short_tokens(auto.automatic)
            ));
        }
    }
    text
}

#[cfg(test)]
#[path = "runtime_context_tests.rs"]
mod tests;
