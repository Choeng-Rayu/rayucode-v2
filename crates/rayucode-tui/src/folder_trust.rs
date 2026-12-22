//! "Trust this folder?" screen, shown once before Rayu starts in a new folder.
//!
//! Runs before the daemon spawns, so nothing a project ships (MCP servers,
//! prompt overrides) can start until the user has said yes. The CLI decides when
//! to show it and saves the answer; this module only asks.

use anyhow::{Context, Result};
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::prelude::*;
use ratatui::widgets::{Paragraph, Wrap};
use rayucode_tui_style::theme::{ai_text, brand_color, warning_color};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderTrustPrompt {
    pub path: String,
    /// The home folder is never saved: it would trust everything below it.
    pub session_only: bool,
    /// Files in the folder that start or change things by themselves.
    pub active_files: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FolderTrustAnswer {
    Trust,
    Exit,
}

const CHOICES: [(FolderTrustAnswer, &str); 2] = [
    (FolderTrustAnswer::Trust, "Yes, I trust this folder"),
    (FolderTrustAnswer::Exit, "No, exit"),
];

struct TerminalGuard(ratatui::DefaultTerminal);

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        rayucode_tui_style::restore_terminal_quietly();
    }
}

/// Ask on the current terminal. The caller must have checked that it is a TTY.
pub fn ask(prompt: &FolderTrustPrompt) -> Result<FolderTrustAnswer> {
    let mut guard = TerminalGuard(
        rayucode_tui_style::init_terminal().context("failed to open the folder trust screen")?,
    );
    let mut selected = 0;
    loop {
        guard.0.draw(|frame| {
            render(frame, prompt, selected);
            rayucode_tui_style::adapt_buffer_for_display(frame.buffer_mut());
        })?;
        if let Event::Key(key) = event::read()?
            && let Some(answer) = handle_key(key, &mut selected)
        {
            return Ok(answer);
        }
    }
}

fn handle_key(key: KeyEvent, selected: &mut usize) -> Option<FolderTrustAnswer> {
    if key.kind == KeyEventKind::Release {
        return None;
    }
    if key.modifiers.contains(KeyModifiers::CONTROL) {
        return matches!(key.code, KeyCode::Char('c' | 'd')).then_some(FolderTrustAnswer::Exit);
    }
    match key.code {
        KeyCode::Up | KeyCode::Down | KeyCode::Tab | KeyCode::Char('j' | 'k') => {
            *selected = (*selected + 1) % CHOICES.len();
            None
        }
        KeyCode::Enter => Some(CHOICES[*selected].0),
        KeyCode::Char('y' | 'Y' | '1') => Some(FolderTrustAnswer::Trust),
        KeyCode::Char('n' | 'N' | '2') | KeyCode::Esc => Some(FolderTrustAnswer::Exit),
        _ => None,
    }
}

fn render(frame: &mut Frame, prompt: &FolderTrustPrompt, selected: usize) {
    let area = frame.area();
    if area.width < 4 || area.height < 2 {
        return;
    }
    frame.render_widget(
        Paragraph::new("─".repeat(area.width as usize)).style(Style::default().fg(brand_color())),
        Rect { height: 1, ..area },
    );
    let content = Rect {
        x: area.x + 2,
        y: area.y + 1,
        width: (area.width - 4).min(96),
        height: area.height - 1,
    };
    frame.render_widget(
        Paragraph::new(lines(prompt, selected)).wrap(Wrap { trim: false }),
        content,
    );
}

fn lines(prompt: &FolderTrustPrompt, selected: usize) -> Vec<Line<'static>> {
    let text = Style::default().fg(ai_text());
    let muted = Style::default().fg(rayucode_tui_style::color::rgb(130, 130, 145));
    let brand = Style::default()
        .fg(brand_color())
        .add_modifier(Modifier::BOLD);

    let mut lines = vec![
        Line::styled("Trust this folder?", brand),
        Line::default(),
        Line::styled(prompt.path.clone(), text.add_modifier(Modifier::BOLD)),
        Line::default(),
        Line::styled("Rayu can read, change and run files here.", text),
    ];
    if !prompt.active_files.is_empty() {
        lines.push(Line::styled(
            format!(
                "This project starts its own tools or instructions: {}",
                prompt.active_files.join(", ")
            ),
            Style::default().fg(warning_color()),
        ));
    }
    lines.push(Line::styled(
        if prompt.session_only {
            "This is your home folder, so Yes lasts for this session only."
        } else {
            "Rayu asks once, and remembers Yes for this folder and the folders in it."
        },
        muted,
    ));
    lines.push(Line::default());
    for (index, (_, label)) in CHOICES.iter().enumerate() {
        lines.push(if index == selected {
            Line::styled(format!("❯ {label}"), brand)
        } else {
            Line::styled(format!("  {label}"), text)
        });
    }
    lines.push(Line::default());
    lines.push(Line::styled("enter to confirm · esc to exit", muted));
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::backend::TestBackend;

    fn prompt() -> FolderTrustPrompt {
        FolderTrustPrompt {
            path: "/Users/dev/app".into(),
            session_only: false,
            active_files: Vec::new(),
        }
    }

    fn screen(prompt: &FolderTrustPrompt, selected: usize, width: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(width, 24)).unwrap();
        terminal
            .draw(|frame| render(frame, prompt, selected))
            .unwrap();
        terminal.backend().to_string()
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    #[test]
    fn enter_trusts_by_default_and_arrows_reach_exit() {
        let mut selected = 0;
        assert_eq!(
            handle_key(key(KeyCode::Enter), &mut selected),
            Some(FolderTrustAnswer::Trust)
        );
        assert_eq!(handle_key(key(KeyCode::Down), &mut selected), None);
        assert_eq!(
            handle_key(key(KeyCode::Enter), &mut selected),
            Some(FolderTrustAnswer::Exit)
        );
    }

    #[test]
    fn escape_and_ctrl_c_exit_and_other_keys_do_nothing() {
        let mut selected = 0;
        let ctrl_c = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
        for exit in [key(KeyCode::Esc), ctrl_c, key(KeyCode::Char('n'))] {
            assert_eq!(
                handle_key(exit, &mut selected),
                Some(FolderTrustAnswer::Exit)
            );
        }
        let ctrl_y = KeyEvent::new(KeyCode::Char('y'), KeyModifiers::CONTROL);
        let mut released = key(KeyCode::Enter);
        released.kind = KeyEventKind::Release;
        for ignored in [key(KeyCode::Char('x')), ctrl_y, released] {
            assert_eq!(handle_key(ignored, &mut selected), None);
        }
    }

    #[test]
    fn screen_names_the_folder_and_what_starts_by_itself() {
        let mut prompt = prompt();
        let plain = screen(&prompt, 0, 90);
        assert!(plain.contains("Trust this folder?"));
        assert!(plain.contains("/Users/dev/app"));
        assert!(plain.contains("❯ Yes, I trust this folder"));
        assert!(plain.contains("asks once"));
        assert!(!plain.contains("starts its own tools"));

        prompt.active_files = vec![".mcp.json".into()];
        prompt.session_only = true;
        let warned = screen(&prompt, 1, 90);
        assert!(warned.contains("starts its own tools or instructions: .mcp.json"));
        assert!(warned.contains("this session only"));
        assert!(warned.contains("❯ No, exit"));
    }

    #[test]
    fn choices_stay_visible_on_a_narrow_terminal() {
        let narrow = screen(&prompt(), 0, 34);
        assert!(narrow.contains("❯ Yes, I trust this folder"));
        assert!(narrow.contains("No, exit"));
    }
}
