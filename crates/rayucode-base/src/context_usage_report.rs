//! The context in words, for clients that show plain text.

use super::{ContextUsage, PartId};

/// `359`, `3.9k`, `71.9k`, `187k`, `1M`: short, and exact enough.
pub fn short_tokens(tokens: u64) -> String {
    let with_unit = |value: f64, decimals: usize, unit: &str| {
        let number = format!("{value:.decimals$}");
        let number = match number.contains('.') {
            true => number.trim_end_matches('0').trim_end_matches('.'),
            false => &number,
        };
        format!("{number}{unit}")
    };
    match tokens {
        0..1_000 => tokens.to_string(),
        1_000..99_950 => with_unit(tokens as f64 / 1e3, 1, "k"),
        99_950..999_500 => with_unit(tokens as f64 / 1e3, 0, "k"),
        _ => with_unit(tokens as f64 / 1e6, 2, "M"),
    }
}

/// The most useful thing the user can do now, if there is anything.
pub(super) fn tip(usage: &ContextUsage) -> Option<String> {
    let of_used = |tokens: u64| tokens as f64 / usage.used.max(1) as f64;
    if let Some(auto) = &usage.auto_compact
        && usage.used * 10 >= auto.at * 9
    {
        return Some(format!(
            "Rayu soon compacts by itself, at {}. With /compact you choose the moment.",
            short_tokens(auto.at)
        ));
    }
    if usage.compactable >= 20_000 && of_used(usage.compactable) >= 0.3 {
        return Some(format!(
            "/compact would free about {}. It turns older messages into a short summary.",
            short_tokens(usage.compactable)
        ));
    }
    let mcp = usage.tokens(PartId::McpTools);
    if mcp >= 10_000 && of_used(mcp) >= 0.2 {
        return Some(format!(
            "MCP tools take {} of every request. Turn off the ones you do not need: /mcp",
            short_tokens(mcp)
        ));
    }
    let files = usage.tokens(PartId::InstructionFiles);
    (files >= 8_000 && of_used(files) >= 0.2).then(|| {
        format!(
            "Your instruction files take {} of every request. Shorter files leave more room.",
            short_tokens(files)
        )
    })
}

impl ContextUsage {
    /// The headline: how much is used, and of what.
    pub fn headline(&self) -> String {
        format!(
            "{}{} of {} tokens · {:.0}% used",
            if self.measured { "" } else { "~" },
            short_tokens(self.used),
            short_tokens(self.window),
            self.percent(self.used),
        )
    }

    /// When this chat is compacted by itself, and why then.
    fn auto_compact_line(&self) -> Option<String> {
        let auto = self.auto_compact.as_ref()?;
        let why = match (auto.chosen, auto.price_step) {
            (true, _) => ", chosen by you".to_string(),
            (false, Some(step)) => format!(
                ", because above {} this model costs more",
                short_tokens(step)
            ),
            (false, None) => String::new(),
        };
        Some(format!(
            "Auto-compact at {} ({:.0}%){why}",
            short_tokens(auto.at),
            self.percent(auto.at)
        ))
    }

    pub fn report(&self) -> String {
        let mut lines = vec![format!("Context: {}", self.headline())];
        if !self.model.is_empty() {
            let model = rayucode_provider_core::model_names::pretty_model_display_name(&self.model);
            lines.push(format!("Model: {model}"));
        }
        lines.extend(self.auto_compact_line());
        lines.push(String::new());
        let row = |label: &str, tokens: u64| {
            format!(
                "{label}: {} ({:.1}%)",
                short_tokens(tokens),
                self.percent(tokens)
            )
        };
        lines.extend(self.parts.iter().map(|part| row(&part.label, part.tokens)));
        lines.push(row("Free space", self.free()));
        if let Some(tip) = &self.tip {
            lines.push(format!("\nTip: {tip}"));
        }
        lines.join("\n")
    }
}
