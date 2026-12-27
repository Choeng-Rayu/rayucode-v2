//! How a swarm is doing, in words: "4 agents: 3 working, 1 needs you".
//!
//! One wording for the line under the chat and for the top of the board.

use ratatui::prelude::{Modifier, Span, Style};
use rayucode_protocol::ProjectActivitySummary;
use rayucode_tui_style::theme::{
    accent_color, dim_color, error_color, info_color, pending_color, selection_bg_color,
    warning_color,
};
use unicode_width::UnicodeWidthStr;

/// Agents of one swarm without its main agent. Every agent counts once.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SwarmTally {
    pub working: usize,
    /// Asks for a permission or wants its plan accepted.
    pub needs_you: usize,
    pub stuck: usize,
    pub failed: usize,
    /// Waits for another agent.
    pub waiting: usize,
    /// Ended its turn, or was stopped.
    pub done: usize,
}

impl SwarmTally {
    pub fn agents(&self) -> usize {
        self.working + self.needs_you + self.stuck + self.failed + self.waiting + self.done
    }

    /// Whether someone has to look.
    pub fn is_urgent(&self) -> bool {
        self.needs_you + self.stuck + self.failed > 0
    }

    fn agents_words(&self) -> String {
        match self.agents() {
            1 => "1 agent".to_string(),
            agents => format!("{agents} agents"),
        }
    }

    /// The states that need a person, each with its color. Without `counted` it is
    /// clear that there is only one agent.
    fn urgent_words(&self, counted: bool) -> Vec<Span<'static>> {
        let need = if self.needs_you == 1 {
            "needs you"
        } else {
            "need you"
        };
        let states = [
            (self.needs_you, need, warning_color()),
            (self.stuck, "stuck", warning_color()),
            (self.failed, "failed", error_color()),
        ];
        let there = states.into_iter().filter(|(count, ..)| *count > 0);
        there
            .map(|(count, word, color)| {
                let style = Style::default().fg(color).add_modifier(Modifier::BOLD);
                Span::styled(state_words(count, word, counted), style)
            })
            .collect()
    }

    /// `4 agents: 3 working, 1 needs you`, or `1 agent: working`.
    pub fn sentence(&self) -> Vec<Span<'static>> {
        let calm = Style::default().fg(pending_color());
        let counted = self.agents() > 1;
        let mut states = Vec::new();
        if self.working > 0 {
            let text = state_words(self.working, "working", counted);
            states.push(Span::styled(text, Style::default().fg(accent_color())));
        }
        states.extend(self.urgent_words(counted));
        if self.waiting > 0 {
            let text = state_words(self.waiting, "waiting", counted);
            states.push(Span::styled(text, calm));
        }
        if self.done > 0 && self.done == self.agents() {
            let text = if self.done == 1 { "done" } else { "all done" };
            states.push(Span::styled(text, calm));
        } else if self.done > 0 {
            states.push(Span::styled(format!("{} done", self.done), calm));
        }
        let mut spans = vec![Span::styled(format!("{}: ", self.agents_words()), calm)];
        push_joined(&mut spans, states, ", ");
        spans
    }

    /// `4 agents, 1 needs you`, or `1 agent needs you`: only what a person has to
    /// know.
    fn short(&self) -> Vec<Span<'static>> {
        let calm = Style::default().fg(pending_color());
        let counted = self.agents() > 1;
        let mut words = vec![Span::styled(self.agents_words(), calm)];
        words.extend(self.urgent_words(counted));
        let mut spans = Vec::new();
        push_joined(&mut spans, words, if counted { ", " } else { " " });
        spans
    }
}

fn state_words(count: usize, word: &str, counted: bool) -> String {
    if counted {
        format!("{count} {word}")
    } else {
        word.to_string()
    }
}

fn push_joined(spans: &mut Vec<Span<'static>>, words: Vec<Span<'static>>, separator: &'static str) {
    for (index, word) in words.into_iter().enumerate() {
        if index > 0 {
            spans.push(Span::styled(
                separator,
                Style::default().fg(pending_color()),
            ));
        }
        spans.push(word);
    }
}

/// What the line under the chat knows about work outside of the chat.
pub trait FooterActivity {
    fn project(&self) -> &ProjectActivitySummary;
    /// Set while agents of this chat are known.
    fn swarm(&self) -> Option<&SwarmTally> {
        None
    }
}

impl FooterActivity for ProjectActivitySummary {
    fn project(&self) -> &ProjectActivitySummary {
        self
    }
}

/// [`FooterActivity`] of a chat that may have a swarm.
#[derive(Debug, Clone, Default)]
pub struct FooterSummary {
    pub project: ProjectActivitySummary,
    pub swarm: Option<SwarmTally>,
}

impl FooterActivity for FooterSummary {
    fn project(&self) -> &ProjectActivitySummary {
        &self.project
    }

    fn swarm(&self) -> Option<&SwarmTally> {
        self.swarm.as_ref()
    }
}

fn width(spans: &[Span<'_>]) -> usize {
    spans.iter().map(|span| span.content.width()).sum()
}

/// The swarm in the line under the chat, from the longest wording that fits
/// `max_cells` to the shortest. What needs a person is never left out.
pub(crate) fn footer_tiers(
    tally: &SwarmTally,
    project: &ProjectActivitySummary,
    has_return_session: bool,
    focused: bool,
    max_cells: usize,
) -> Vec<Vec<Span<'static>>> {
    let key = Style::default().fg(info_color());
    let strong = key.add_modifier(Modifier::BOLD);
    let dot = || Span::styled(" · ", Style::default().fg(dim_color()));
    let key_label = if focused { "Enter" } else { "Alt+N" };
    let with_key = |mut spans: Vec<Span<'static>>, board: bool| {
        spans.push(dot());
        spans.push(Span::styled(key_label, if focused { strong } else { key }));
        if board {
            spans.push(Span::styled(" board", Style::default().fg(pending_color())));
        }
        if has_return_session {
            spans.splice(0..0, [Span::styled("↩ Alt+B", strong), dot()]);
        }
        if focused {
            spans.insert(0, Span::styled("▸ ", strong));
        }
        spans
    };

    let mut full = tally.sentence();
    if project.running_bg_tasks > 0 {
        let text = format!("{} in the background", project.running_bg_tasks);
        full.push(dot());
        full.push(Span::styled(text, Style::default().fg(pending_color())));
    }
    let mut only_urgent = Vec::new();
    push_joined(&mut only_urgent, tally.urgent_words(true), ", ");
    if only_urgent.is_empty() {
        only_urgent = tally.short();
    }
    let mark = if tally.is_urgent() {
        let count = tally.needs_you + tally.stuck + tally.failed;
        let style = Style::default().fg(warning_color());
        Span::styled(format!("!{count}"), style.add_modifier(Modifier::BOLD))
    } else {
        let style = Style::default().fg(pending_color());
        Span::styled(tally.agents().to_string(), style)
    };

    let mut tiers: Vec<Vec<Span<'static>>> = Vec::new();
    for mut tier in [
        with_key(full, true),
        with_key(tally.sentence(), true),
        with_key(tally.sentence(), false),
        with_key(tally.short(), true),
        with_key(tally.short(), false),
        with_key(only_urgent.clone(), false),
        only_urgent,
        vec![mark],
    ] {
        let cells = width(&tier);
        if cells > max_cells || tiers.last().is_some_and(|last| width(last) <= cells) {
            continue;
        }
        if focused {
            for span in &mut tier {
                span.style = span.style.bg(selection_bg_color());
            }
        }
        tiers.push(tier);
    }
    tiers
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(spans: &[Span<'_>]) -> String {
        spans.iter().map(|span| span.content.as_ref()).collect()
    }

    fn tally() -> SwarmTally {
        SwarmTally {
            working: 3,
            needs_you: 1,
            ..Default::default()
        }
    }

    fn footer(tally: &SwarmTally, focused: bool, max: usize) -> Vec<String> {
        let project = ProjectActivitySummary::default();
        let tiers = footer_tiers(tally, &project, false, focused, max);
        tiers.iter().map(|tier| text(tier)).collect()
    }

    #[test]
    fn says_it_in_words() {
        assert_eq!(
            text(&tally().sentence()),
            "4 agents: 3 working, 1 needs you"
        );
        let done = SwarmTally {
            done: 4,
            ..Default::default()
        };
        assert_eq!(text(&done.sentence()), "4 agents: all done");
        let one = SwarmTally {
            done: 1,
            ..Default::default()
        };
        assert_eq!(text(&one.sentence()), "1 agent: done");
        let asks = SwarmTally {
            needs_you: 1,
            ..Default::default()
        };
        assert_eq!(text(&asks.sentence()), "1 agent: needs you");
        assert_eq!(text(&asks.short()), "1 agent needs you");
        assert_eq!(footer(&asks, false, 12)[0], "1 needs you");
        let works = SwarmTally {
            working: 1,
            ..Default::default()
        };
        assert_eq!(text(&works.sentence()), "1 agent: working");
        let mixed = SwarmTally {
            working: 1,
            needs_you: 2,
            stuck: 1,
            failed: 1,
            waiting: 2,
            done: 3,
        };
        assert_eq!(
            text(&mixed.sentence()),
            "10 agents: 1 working, 2 need you, 1 stuck, 1 failed, 2 waiting, 3 done"
        );
    }

    #[test]
    fn the_line_under_the_chat_gets_shorter_but_keeps_what_is_urgent() {
        let all = footer(&tally(), false, 200);
        assert_eq!(all[0], "4 agents: 3 working, 1 needs you · Alt+N board");
        assert_eq!(all[1], "4 agents: 3 working, 1 needs you · Alt+N");
        assert_eq!(all[2], "4 agents, 1 needs you · Alt+N board");
        assert_eq!(all.last().unwrap(), "!1");
        for max in 2..60 {
            let tiers = footer(&tally(), false, max);
            let widest = tiers.first().expect("something always fits");
            assert!(widest.width() <= max, "{max}: {widest}");
            assert!(widest.contains("1 needs you") || widest == "!1", "{widest}");
        }
    }

    #[test]
    fn without_trouble_the_number_of_agents_stays() {
        let calm = SwarmTally {
            working: 2,
            ..Default::default()
        };
        assert_eq!(
            footer(&calm, false, 200)[0],
            "2 agents: 2 working · Alt+N board"
        );
        assert_eq!(footer(&calm, false, 9), ["2 agents", "2"]);
        assert!(footer(&calm, true, 200)[0].starts_with("▸ 2 agents"));
        assert!(footer(&calm, true, 200)[0].ends_with("Enter board"));
    }
}
