//! How full the context may get before a chat is compacted by itself.
//!
//! Each model has its own limit, because each has its own window. The automatic
//! size is 80% of the window, and 400k tokens at most, so that long chats on a
//! model with a huge window do not get slow and expensive. Some models cost much
//! more once a chat is long. Their automatic size stays below that point. The
//! user can choose another size for each model with `/autocompact`.

use super::*;
use crate::config::CompactionConfig;

/// The instructions and tools are part of every request. With a smaller size
/// there would be hardly any room left for the chat itself.
pub const MIN_AUTO_COMPACT: usize = 50_000;

/// A summary of less than this would hardly be shorter than the messages.
const WORTH_COMPACTING: usize = 5_000;

/// The chat goes on while the summary is written, and needs some room for that.
/// From 90% on, tools hold back their results.
const MAX_SHARE: f64 = 0.85;

/// The name a model's size is saved under. The same model can run on several
/// accounts and routes. Its window does not depend on them.
pub fn model_key(model: &str) -> String {
    let model = model.trim();
    model
        .split_once('@')
        .map_or(model, |(name, _route)| name)
        .to_ascii_lowercase()
}

/// From this size on, the provider charges a higher price for the whole request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PriceStep {
    pub above: usize,
    /// The automatic size. The chat still grows while the summary is written.
    pub compact_at: usize,
}

/// Taken from the price pages of OpenAI, Google, xAI, Anthropic and MiniMax,
/// 2026-12-27. Names can have the prefix of a cloud, like `us.anthropic.`.
pub fn price_step(model: &str, window: usize) -> Option<PriceStep> {
    let key = model_key(model);
    let name = key.rsplit('/').next().unwrap_or(&key);
    let is = |family: &str| {
        name.strip_prefix(family)
            .or_else(|| name.split_once(&format!(".{family}")).map(|(_, rest)| rest))
    };
    let (above, compact_at) = if let Some(rest) = is("gpt-") {
        let number = rest
            .split(|c: char| !c.is_ascii_digit() && c != '.')
            .next()?;
        let Ok(version) = number.trim_end_matches('.').parse::<f32>() else {
            return None;
        };
        // The smaller windows of this family have one price.
        if version < 5.4 || window < 900_000 {
            return None;
        }
        (272_000, 245_000)
    } else if is("gemini-3").is_some_and(|rest| rest.contains("-pro")) || is("grok-4").is_some() {
        (200_000, 180_000)
    } else if is("claude-haiku-5").is_some() {
        (100_000, 90_000)
    } else if is("minimax-m3") == Some("") {
        (512_000, 460_000)
    } else {
        return None;
    };
    (window > above).then_some(PriceStep { above, compact_at })
}

/// The size for a model when the user has not chosen one.
pub fn automatic_size(
    cfg: &CompactionConfig,
    model: Option<&str>,
    window: usize,
    budget: usize,
) -> usize {
    let share = (budget as f64 * f64::from(cfg.reactive_threshold)) as usize;
    let size = match cfg.reactive_threshold_tokens {
        0 => share,
        tokens => share.min(tokens),
    };
    // Whoever changed the limit of all models has decided this already.
    let default = CompactionConfig::default().reactive_threshold_tokens;
    match model.and_then(|model| price_step(model, window)) {
        Some(step) if cfg.reactive_threshold_tokens == default => size.min(step.compact_at),
        _ => size,
    }
}

fn chosen_size(cfg: &CompactionConfig, model: Option<&str>, budget: usize) -> Option<usize> {
    let chosen = *cfg.models.get(&model_key(model?))?;
    Some(chosen.clamp(1, ((budget as f64 * MAX_SHARE) as usize).max(1)))
}

/// Tokens in the context at which a chat on this model is compacted by itself.
/// `window` is what the model takes, `budget` what the user allows of it.
pub fn auto_compact_at(
    cfg: &CompactionConfig,
    model: Option<&str>,
    window: usize,
    budget: usize,
) -> usize {
    chosen_size(cfg, model, budget).unwrap_or_else(|| automatic_size(cfg, model, window, budget))
}

/// What the user asked for with `/autocompact <size>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AutoCompactChoice {
    /// Back to the automatic size of the model.
    Automatic,
    Tokens(usize),
}

/// Reads `300k`, `1M`, `250000`, `250,000`, `50%`, `auto`. A bare number up to
/// 1000 means thousands, because nobody means 300 tokens.
pub fn parse_auto_compact(text: &str, window: usize) -> Result<AutoCompactChoice, String> {
    let text = text.trim().to_ascii_lowercase().replace([',', '_'], "");
    if matches!(text.as_str(), "auto" | "automatic" | "default" | "reset") {
        return Ok(AutoCompactChoice::Automatic);
    }
    let help = || format!("\"{text}\" is not a size. Use for example 300k, 1M, 50% or auto.");
    let (number, unit) = match text.char_indices().last() {
        Some((at, 'k')) => (&text[..at], 1_000.0),
        Some((at, 'm')) => (&text[..at], 1_000_000.0),
        Some((at, '%')) => (&text[..at], window as f64 / 100.0),
        _ => (text.as_str(), 1.0),
    };
    let number: f64 = number.trim().parse().map_err(|_| help())?;
    if !number.is_finite() || number <= 0.0 {
        return Err(help());
    }
    let unit = if unit == 1.0 && number <= 1_000.0 {
        1_000.0
    } else {
        unit
    };
    let tokens = (number * unit).round() as usize;
    if tokens < MIN_AUTO_COMPACT {
        return Err(format!(
            "{} tokens is too small. The instructions and tools already need a part of it, so {} is the minimum.",
            crate::util::format_number(tokens),
            crate::util::format_number(MIN_AUTO_COMPACT),
        ));
    }
    Ok(AutoCompactChoice::Tokens(tokens))
}

/// Sizes worth offering for a window, smallest first.
pub fn sizes_to_offer(window: usize) -> Vec<usize> {
    [100_000, 200_000, 300_000, 400_000, 500_000, 800_000]
        .into_iter()
        .filter(|size| *size as f64 <= window as f64 * MAX_SHARE)
        .collect()
}

impl CompactionManager {
    /// Update the token budget (e.g., when model changes)
    pub fn set_budget(&mut self, budget: usize) {
        self.model_token_budget = budget;
        self.refresh_limits();
    }

    /// The chat uses this model from now on.
    pub fn set_model(&mut self, model: &str, window: usize) {
        self.model = Some(model.to_string());
        self.set_budget(window);
    }

    /// Set the per-session context ceiling. `None` or zero restores the global cap.
    pub fn set_context_cap_override(&mut self, cap: Option<usize>) {
        self.context_cap_override = cap.filter(|cap| *cap > 0);
        self.refresh_limits();
    }

    /// Return the session override, not the effective model-limited budget.
    pub fn context_cap_override(&self) -> Option<usize> {
        self.context_cap_override
    }

    /// Settings can change while a chat is open.
    pub(super) fn refresh_limits(&mut self) {
        let live = &crate::config::config().compaction;
        self.compaction_config.max_context_tokens = live.max_context_tokens;
        self.compaction_config.models = live.models.clone();
        let cap = self
            .context_cap_override
            .unwrap_or(self.compaction_config.max_context_tokens);
        self.token_budget = if cap > 0 {
            self.model_token_budget.min(cap)
        } else {
            self.model_token_budget
        };
    }

    /// Apply `[compaction] max_context_tokens` so a large-window model cannot
    /// push per-turn context past the operator's chosen ceiling.
    pub(super) fn capped_budget(cfg: &CompactionConfig, budget: usize) -> usize {
        if cfg.max_context_tokens > 0 {
            budget.min(cfg.max_context_tokens)
        } else {
            budget
        }
    }

    /// Get current token budget
    pub fn token_budget(&self) -> usize {
        self.token_budget
    }

    /// Tokens in the context at which this chat is compacted by itself.
    pub fn auto_compact_at(&self) -> usize {
        let (cfg, model) = (&self.compaction_config, self.model.as_deref());
        match self.mode {
            crate::config::CompactionMode::Reactive => {
                auto_compact_at(cfg, model, self.model_token_budget, self.token_budget)
            }
            // They look ahead and usually start earlier. This is the latest.
            _ => chosen_size(cfg, model, self.token_budget)
                .unwrap_or((self.token_budget as f64 * f64::from(COMPACTION_THRESHOLD)) as usize),
        }
    }

    /// What the user can know about it, and choose.
    pub fn auto_compact(&self) -> crate::context_usage::AutoCompact {
        let (cfg, budget) = (&self.compaction_config, self.token_budget);
        let model = self.model.as_deref();
        crate::context_usage::AutoCompact {
            at: self.auto_compact_at() as u64,
            automatic: automatic_size(cfg, model, self.model_token_budget, budget) as u64,
            chosen: chosen_size(cfg, model, budget).is_some(),
            price_step: model
                .and_then(|model| price_step(model, self.model_token_budget))
                .filter(|step| step.above < budget)
                .map(|step| step.above as u64),
            sizes: sizes_to_offer(budget)
                .into_iter()
                .map(|size| size as u64)
                .collect(),
            cap: self.context_cap_override,
        }
    }

    /// Whether a compaction of the oldest `cutoff` active messages gains anything.
    pub(super) fn worth_compacting(&self, active: &[Message], cutoff: usize) -> Result<(), String> {
        let tokens = self.chars_to_free(active, cutoff) / CHARS_PER_TOKEN;
        if tokens >= WORTH_COMPACTING.min(self.token_budget / 10) {
            return Ok(());
        }
        Err(format!(
            "There is nothing to gain yet. The last {RECENT_TURNS_TO_KEEP} messages always stay, and a summary of the older ones would free only {} tokens",
            crate::util::format_number(tokens)
        ))
    }

    /// Whether the size that the user chose for this model is reached. The modes
    /// that look ahead may start earlier, but never later than that.
    pub(super) fn reached_chosen_size(&self, all_messages: &[Message]) -> bool {
        self.pending_task.is_none()
            && chosen_size(
                &self.compaction_config,
                self.model.as_deref(),
                self.token_budget,
            )
            .is_some_and(|size| self.effective_token_count_with(all_messages) >= size)
    }
}

#[cfg(test)]
#[path = "compaction_limits_tests.rs"]
mod tests;
