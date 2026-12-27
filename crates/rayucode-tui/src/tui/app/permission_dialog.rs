use std::collections::VecDeque;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::{
    Frame,
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::Paragraph,
};
use rayucode_tui_render::truncate_line_with_ellipsis_to_width;
use rayucode_tui_style::theme::{accent_color, dim_color, error_color, success_color};

use crate::protocol::PermissionDecision;
use crate::tui::color_support::rgb;
use crate::tui::markdown::wrap_line;

#[derive(Debug, Clone)]
pub(crate) struct PendingPermissionPrompt {
    pub session_id: String,
    pub request_id: String,
    pub tool_name: String,
    pub description: String,
    pub risk_tier: Option<String>,
    pub input_preview: Option<String>,
    /// The whole input as Markdown, for the swarm board.
    pub details: String,
    /// The agent that asks, when it is not the one this chat is with.
    pub agent: Option<String>,
    pub asked_at: std::time::Instant,
}

impl PendingPermissionPrompt {
    pub fn new(
        session_id: String,
        request_id: String,
        tool_name: String,
        description: String,
        risk_tier: Option<String>,
        input: &serde_json::Value,
    ) -> Self {
        Self {
            session_id,
            request_id,
            description,
            risk_tier,
            input_preview: Self::format_input_preview(input),
            details: super::activity_dashboard::swarm_board::input_markdown(&tool_name, input),
            tool_name,
            agent: None,
            asked_at: std::time::Instant::now(),
        }
    }

    pub fn format_input_preview(input: &serde_json::Value) -> Option<String> {
        if input.is_null() {
            return None;
        }
        if let Some(obj) = input.as_object() {
            if obj.is_empty() {
                return None;
            }
            for key in ["command", "cmd", "file_path", "path", "url", "pattern"] {
                if let Some(val) = obj
                    .get(key)
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    return Some(val.chars().take(160).collect());
                }
            }
        }
        let compact = input.to_string();
        if compact.is_empty() || compact == "{}" {
            None
        } else {
            Some(compact.chars().take(160).collect())
        }
    }
}

const CHOICES: [(&str, &str, PermissionDecision); 3] = [
    ("1", "Allow once (y)", PermissionDecision::Allow),
    (
        "2",
        "Allow for this session (a)",
        PermissionDecision::AllowAlways,
    ),
    ("3", "Deny (n / Esc)", PermissionDecision::Deny),
];

#[derive(Debug)]
pub(super) struct PermissionDialog {
    pub active: PendingPermissionPrompt,
    pub submitted: Option<u64>,
    pub error: Option<String>,
    cursor: usize,
    queued: VecDeque<PendingPermissionPrompt>,
}

impl PermissionDialog {
    pub fn new(prompt: PendingPermissionPrompt) -> Self {
        Self {
            active: prompt,
            submitted: None,
            error: None,
            cursor: 0,
            queued: VecDeque::new(),
        }
    }

    pub fn enqueue(&mut self, prompt: PendingPermissionPrompt) {
        if self.active.request_id == prompt.request_id
            || self
                .queued
                .iter()
                .any(|p| p.request_id == prompt.request_id)
        {
            return;
        }
        self.queued.push_back(prompt);
    }

    /// All that wait for an answer, in the order they came.
    pub fn waiting(&self) -> impl Iterator<Item = &PendingPermissionPrompt> {
        let active = self.submitted.is_none().then_some(&self.active);
        active.into_iter().chain(&self.queued)
    }

    /// Keep only what `keep` accepts. Returns `false` if nothing is left.
    pub fn retain(&mut self, mut keep: impl FnMut(&PendingPermissionPrompt) -> bool) -> bool {
        self.queued.retain(&mut keep);
        keep(&self.active) || self.advance()
    }

    /// Advance to the next queued permission request, or return `false` if none remain.
    pub fn advance(&mut self) -> bool {
        if let Some(next) = self.queued.pop_front() {
            self.active = next;
            self.submitted = None;
            self.error = None;
            self.cursor = 0;
            true
        } else {
            false
        }
    }

    pub fn key(&mut self, key: KeyEvent) -> Option<PermissionDecision> {
        if self.submitted.is_some() {
            return None;
        }
        if key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
        {
            return None;
        }
        self.error = None;
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => {
                self.cursor = self.cursor.saturating_sub(1);
                None
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.cursor = (self.cursor + 1).min(CHOICES.len() - 1);
                None
            }
            KeyCode::Char('1') | KeyCode::Char('y') | KeyCode::Char('Y') => {
                self.cursor = 0;
                Some(PermissionDecision::Allow)
            }
            KeyCode::Char('2') | KeyCode::Char('a') | KeyCode::Char('A') => {
                self.cursor = 1;
                Some(PermissionDecision::AllowAlways)
            }
            KeyCode::Char('3') | KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {
                self.cursor = 2;
                Some(PermissionDecision::Deny)
            }
            KeyCode::Enter => Some(CHOICES[self.cursor].2),
            _ => None,
        }
    }

    fn build_lines(&self, width: u16) -> Vec<Line<'static>> {
        let width = usize::from(width.max(1));
        let bold = Style::default().add_modifier(Modifier::BOLD);
        let accent = Style::default()
            .fg(accent_color())
            .add_modifier(Modifier::BOLD);
        let muted = Style::default().fg(dim_color());

        let mut lines = Vec::new();

        // Header line: tool name + risk tier + queue badge
        let mut header_spans = vec![
            Span::styled("Permission required · ", accent),
            Span::styled(sanitize_inline(&self.active.tool_name), bold),
        ];
        if let Some(tier) = self
            .active
            .risk_tier
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let tier_color = match tier.to_ascii_lowercase().as_str() {
                "high" | "destructive" | "critical" => error_color(),
                "medium" | "moderate" => rgb(255, 193, 7),
                "low" | "safe" => success_color(),
                _ => dim_color(),
            };
            header_spans.push(Span::styled(
                format!(" [{}]", sanitize_inline(tier)),
                Style::default().fg(tier_color).add_modifier(Modifier::BOLD),
            ));
        }
        if !self.queued.is_empty() {
            header_spans.push(Span::styled(
                format!(" (+{} waiting)", self.queued.len()),
                muted,
            ));
        }
        lines.push(Line::from(header_spans));

        // Description (wrapped up to 2 lines)
        let desc = sanitize_inline(&self.active.description);
        if !desc.is_empty() {
            for wrapped in wrap_line(Line::from(Span::styled(desc, Style::default())), width)
                .into_iter()
                .take(2)
            {
                lines.push(wrapped);
            }
        }

        // Compact input preview (up to 2 lines)
        if let Some(preview) = self
            .active
            .input_preview
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let preview_line = sanitize_inline(preview);
            for wrapped in wrap_line(Line::from(Span::styled(preview_line, muted)), width)
                .into_iter()
                .take(2)
            {
                lines.push(wrapped);
            }
        }

        // Choices
        for (idx, (num, label, decision)) in CHOICES.iter().enumerate() {
            let selected = idx == self.cursor;
            let marker = if selected { "▸ " } else { "  " };
            let style = if selected {
                match decision {
                    PermissionDecision::Deny => Style::default()
                        .fg(error_color())
                        .add_modifier(Modifier::BOLD),
                    _ => accent,
                }
            } else {
                Style::default()
            };
            lines.push(Line::from(vec![
                Span::styled(marker.to_string(), style),
                Span::styled(format!("{num}. {label}"), style),
            ]));
        }

        // Footer / status line
        let footer = if self.submitted.is_some() {
            Line::styled("Sending decision…", muted)
        } else if let Some(error) = &self.error {
            Line::styled(
                format!("Error: {}", sanitize_inline(error)),
                Style::default().fg(error_color()),
            )
        } else {
            Line::styled("1/y Allow · 2/a Always · 3/n/Esc Deny · ↑↓ Enter", muted)
        };
        lines.push(footer);
        lines
    }

    pub fn height(&self, width: u16, budget: u16) -> u16 {
        let count = self.build_lines(width).len() as u16;
        count.min(budget.max(1))
    }

    pub fn draw(&self, frame: &mut Frame<'_>, area: Rect) {
        if area.is_empty() {
            return;
        }
        let lines = self.build_lines(area.width);
        let max_rows = usize::from(area.height);
        for (idx, line) in lines.into_iter().take(max_rows).enumerate() {
            frame.render_widget(
                Paragraph::new(truncate_line_with_ellipsis_to_width(
                    &line,
                    area.width.into(),
                )),
                Rect::new(area.x, area.y + idx as u16, area.width, 1),
            );
        }
    }
}

fn sanitize_inline(text: &str) -> String {
    text.chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect::<String>()
        .trim()
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_prompt(id: &str) -> PendingPermissionPrompt {
        PendingPermissionPrompt::new(
            "sess-1".into(),
            id.into(),
            "bash".into(),
            "Run cargo test".into(),
            Some("medium".into()),
            &serde_json::json!({"command": "cargo test -p rayucode-tui"}),
        )
    }

    #[test]
    fn any_prompt_can_leave_the_queue() {
        let mut dialog = PermissionDialog::new(sample_prompt("p1"));
        dialog.enqueue(sample_prompt("p2"));
        dialog.enqueue(sample_prompt("p3"));
        let ids = |dialog: &PermissionDialog| -> Vec<String> {
            dialog.waiting().map(|p| p.request_id.clone()).collect()
        };
        assert_eq!(ids(&dialog), ["p1", "p2", "p3"]);
        assert!(dialog.retain(|p| p.request_id != "p2"));
        assert_eq!(ids(&dialog), ["p1", "p3"]);
        dialog.submitted = Some(1);
        assert_eq!(ids(&dialog), ["p3"], "the first one has its answer");
        assert!(dialog.retain(|p| p.request_id != "p1"));
        assert_eq!(ids(&dialog), ["p3"]);
        assert_eq!(dialog.submitted, None, "the next one is not answered yet");
        assert!(!dialog.retain(|_| false));
    }

    #[test]
    fn shortcuts_map_to_expected_permission_decisions() {
        let mut dialog = PermissionDialog::new(sample_prompt("p1"));
        assert_eq!(
            dialog.key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE)),
            Some(PermissionDecision::Allow)
        );
        assert_eq!(
            dialog.key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE)),
            Some(PermissionDecision::AllowAlways)
        );
        assert_eq!(
            dialog.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
            Some(PermissionDecision::Deny)
        );

        let mut nav = PermissionDialog::new(sample_prompt("p2"));
        assert_eq!(
            nav.key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE)),
            None
        );
        assert_eq!(
            nav.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
            Some(PermissionDecision::AllowAlways)
        );
    }

    #[test]
    fn fifo_queue_advances_through_parallel_permission_prompts() {
        let mut dialog = PermissionDialog::new(sample_prompt("p1"));
        dialog.enqueue(sample_prompt("p2"));
        dialog.enqueue(sample_prompt("p2")); // deduped
        assert_eq!(dialog.active.request_id, "p1");
        assert!(dialog.advance());
        assert_eq!(dialog.active.request_id, "p2");
        assert!(!dialog.advance());
    }
}
