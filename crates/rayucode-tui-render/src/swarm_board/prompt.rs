//! The line at the bottom while the board waits for a text or for a yes.

use super::key_spans;
use crate::activity_dashboard::{DashboardInlinePrompt, align_left_and_right};
use crate::agent_activity::sanitize_single_line;
use ratatui::prelude::{Color, Line, Modifier, Span, Style};
use rayucode_tui_style::theme::{accent_color, ai_text, error_color, info_color, warning_color};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

type Keys = [(&'static str, &'static str); 2];

/// The end of `text`, where the writing goes on, in at most `cells`.
fn tail(text: &str, cells: usize) -> String {
    if text.width() <= cells {
        return text.to_string();
    }
    let mut used = 1;
    let mut start = text.len();
    for (at, ch) in text.char_indices().rev() {
        used += ch.width().unwrap_or(0);
        if used > cells {
            break;
        }
        start = at;
    }
    format!("…{}", &text[start..])
}

fn bold(text: String, color: Color) -> Span<'static> {
    Span::styled(
        text,
        Style::default().fg(color).add_modifier(Modifier::BOLD),
    )
}

fn with_keys(left: Vec<Span<'static>>, keys: Keys, width: usize) -> Line<'static> {
    let mut right = key_spans(&keys, "  ", width / 2);
    right.push(Span::raw(" "));
    align_left_and_right(Line::from(left), Line::from(right), width)
}

fn typing(label: String, color: Color, text: &str, keys: Keys, width: usize) -> Line<'static> {
    let label = format!(" {label} ");
    let keys_width: usize = keys
        .iter()
        .map(|(key, what)| key.width() + what.width() + 3)
        .sum();
    let room = width.saturating_sub(label.width() + keys_width + 3);
    let text = format!("{}█", tail(&sanitize_single_line(text), room));
    let text = Span::styled(text, Style::default().fg(ai_text()));
    with_keys(vec![bold(label, color), text], keys, width)
}

pub(crate) fn prompt_line(prompt: &DashboardInlinePrompt, width: usize) -> Line<'static> {
    let ask = |text: String, color: Color, keys: Keys| {
        with_keys(vec![bold(format!(" {text}"), color)], keys, width)
    };
    match prompt {
        DashboardInlinePrompt::Filter { query } => typing(
            "Show only".to_string(),
            info_color(),
            query,
            [("↵", "keep"), ("Esc", "show all")],
            width,
        ),
        DashboardInlinePrompt::Dm {
            target_label,
            buffer,
        } => typing(
            format!("To {}:", sanitize_single_line(target_label)),
            accent_color(),
            buffer,
            [("↵", "send"), ("Esc", "cancel")],
            width,
        ),
        DashboardInlinePrompt::ConfirmStop { label } => ask(
            format!("End {}? Its files stay.", sanitize_single_line(label)),
            error_color(),
            [("y", "end it"), ("n", "keep it")],
        ),
        DashboardInlinePrompt::ConfirmOpenChat { questions: 1, .. } => ask(
            "A question is still open. Leaving answers it with no.".to_string(),
            warning_color(),
            [("y", "leave"), ("n", "stay")],
        ),
        DashboardInlinePrompt::ConfirmOpenChat { questions, .. } => ask(
            format!("{questions} questions are still open. Leaving answers them with no."),
            warning_color(),
            [("y", "leave"), ("n", "stay")],
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(prompt: DashboardInlinePrompt, width: usize) -> String {
        let line = prompt_line(&prompt, width);
        assert!(line.width() <= width, "{line:?}");
        line.spans.iter().map(|s| s.content.as_ref()).collect()
    }

    fn message(buffer: &str) -> DashboardInlinePrompt {
        DashboardInlinePrompt::Dm {
            target_label: "Login page".to_string(),
            buffer: buffer.to_string(),
        }
    }

    #[test]
    fn a_long_text_shows_its_end_where_the_user_writes() {
        let short = text(message("hello"), 60);
        assert!(short.starts_with(" To Login page: hello█"), "{short}");
        assert!(short.ends_with("↵ send  Esc cancel "), "{short}");
        let long = text(message(&format!("{} the end", "word ".repeat(40))), 60);
        assert!(long.contains("…"), "{long}");
        assert!(long.contains("the end█"), "{long}");
        assert!(long.contains("Esc cancel"), "{long}");
    }

    #[test]
    fn asks_in_full_sentences_and_fits_everywhere() {
        let open = |questions| DashboardInlinePrompt::ConfirmOpenChat {
            label: "Login page".to_string(),
            questions,
        };
        assert_eq!(
            text(open(2), 80).trim_end(),
            " 2 questions are still open. Leaving answers them with no.      y leave  n stay"
        );
        assert!(text(open(1), 80).contains("A question is still open. Leaving answers it"));
        let stop = DashboardInlinePrompt::ConfirmStop {
            label: "Login page".to_string(),
        };
        assert!(text(stop.clone(), 80).starts_with(" End Login page? Its files stay."));
        for width in 0..90 {
            for prompt in [open(3), stop.clone(), message("សួស្តី world"), message("")]
            {
                text(prompt, width);
            }
        }
    }
}
