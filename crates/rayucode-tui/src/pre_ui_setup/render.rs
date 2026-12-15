//! Rendering for the standalone pre-UI first-launch & Rayu Auth setup wizard.
//!
//! Uses semantic colors from `rayucode_tui_style::theme` so Dark and Light
//! theme previews stay readable, and delegates the Rayu Auth step directly to
//! `crate::rayu_auth_ui::render::build_auth_lines`.

use crate::rayu_auth_ui::render::build_auth_lines;
use crate::tui::brand_banner::{self, BannerVariant};
use ratatui::prelude::*;
use ratatui::widgets::{Paragraph, Wrap};
use rayucode_tui_style::theme::{
    accent_color, ai_text, brand_color, dim_color, error_color, success_color, warning_color,
};

use super::state::{PreUiSetupState, SetupStep, ThemeChoice};

pub(crate) fn render(frame: &mut Frame, state: &PreUiSetupState) {
    let area = frame.area();
    if area.width == 0 || area.height == 0 {
        return;
    }

    let max_content_width = area.width.saturating_sub(4).min(78);
    let left_margin = area.x + area.width.saturating_sub(max_content_width) / 2;
    let content_area = Rect {
        x: left_margin,
        y: area.y.saturating_add(1),
        width: max_content_width,
        height: area.height.saturating_sub(2),
    };

    let mut lines = build_header_lines(content_area.width, content_area.height);
    lines.push(Line::from(""));

    match state.current_step() {
        Some(SetupStep::Theme { selected }) => {
            append_theme_lines(&mut lines, *selected);
        }
        Some(SetupStep::RayuAuth(auth_state)) => {
            lines.extend(build_auth_lines(auth_state, content_area.width));
        }
        Some(SetupStep::Security) => {
            append_security_lines(&mut lines);
        }
        None => {}
    }

    if state.ctrl_c_pending() {
        lines.push(Line::from(""));
        lines.push(Line::from(Span::styled(
            "Press Ctrl+C again to exit",
            Style::default()
                .fg(warning_color())
                .add_modifier(Modifier::BOLD),
        )));
    }

    let paragraph = Paragraph::new(lines).wrap(Wrap { trim: false });
    frame.render_widget(paragraph, content_area);
}

fn build_header_lines(max_width: u16, max_height: u16) -> Vec<Line<'static>> {
    // Omit the tall ASCII banner on compact terminals (such as 80x24) so the
    // auth URL, error banner, and footer bar never clip off the bottom edge.
    let mut lines = if max_height >= 26 {
        brand_banner::banner_lines(BannerVariant::Welcome, max_width)
    } else {
        Vec::new()
    };
    if !lines.is_empty() {
        lines.push(Line::from(""));
    }
    let version = rayucode_build_meta::version();
    lines.push(
        Line::from(vec![
            Span::styled(
                format!("{} ", brand_banner::BRAND_GLYPH),
                Style::default().fg(accent_color()),
            ),
            Span::styled(
                format!("Welcome to Rayu-CLI {version}"),
                Style::default()
                    .fg(brand_color())
                    .add_modifier(Modifier::BOLD),
            ),
        ])
        .alignment(Alignment::Center),
    );
    lines.push(
        Line::from(Span::styled(
            "▲ Welcome!, Thank You For Choosing Rayu!",
            Style::default().fg(success_color()),
        ))
        .alignment(Alignment::Center),
    );
    lines
}

fn append_theme_lines(lines: &mut Vec<Line<'static>>, selected: usize) {
    let primary = ai_text();
    let muted = dim_color();
    let highlight = brand_color();

    lines.push(Line::from(Span::styled(
        "Let's get started.",
        Style::default().fg(primary),
    )));
    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        "Choose the text style that looks best with your terminal",
        Style::default().fg(primary).add_modifier(Modifier::BOLD),
    )));
    lines.push(Line::from(Span::styled(
        "To change this later, update display.theme in config.toml",
        Style::default().fg(muted),
    )));
    lines.push(Line::from(""));

    for (idx, choice) in ThemeChoice::ALL.iter().enumerate() {
        let is_selected = idx == selected;
        let pointer = if is_selected { "❯ " } else { "  " };
        let label_style = if is_selected {
            Style::default().fg(highlight).add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(primary)
        };
        lines.push(Line::from(vec![
            Span::styled(pointer, label_style),
            Span::styled(format!("{}. {}", idx + 1, choice.label()), label_style),
            Span::styled(
                format!("  — {}", choice.description()),
                Style::default().fg(muted),
            ),
        ]));
    }

    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        "Preview:",
        Style::default().fg(muted),
    )));
    lines.push(Line::from(vec![
        Span::styled("  + ", Style::default().fg(success_color())),
        Span::styled(
            "fn connect_rayu() -> Result<Session>",
            Style::default().fg(primary),
        ),
    ]));
    lines.push(Line::from(vec![
        Span::styled("  - ", Style::default().fg(error_color())),
        Span::styled(
            "// unauthenticated startup disabled",
            Style::default().fg(muted),
        ),
    ]));
    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        "↑/↓ navigate · Enter to continue · Ctrl+C twice to exit",
        Style::default().fg(muted),
    )));
}

fn append_security_lines(lines: &mut Vec<Line<'static>>) {
    let primary = ai_text();
    let muted = dim_color();
    let highlight = brand_color();

    lines.push(Line::from(Span::styled(
        "Security notes:",
        Style::default().fg(primary).add_modifier(Modifier::BOLD),
    )));
    lines.push(Line::from(""));

    lines.push(Line::from(vec![
        Span::styled(
            "  1. ",
            Style::default().fg(highlight).add_modifier(Modifier::BOLD),
        ),
        Span::styled("Rayu can make mistakes", Style::default().fg(primary)),
    ]));
    lines.push(Line::from(Span::styled(
        "     You should always review Rayu's responses, especially when running code.",
        Style::default().fg(muted),
    )));
    lines.push(Line::from(""));

    lines.push(Line::from(vec![
        Span::styled(
            "  2. ",
            Style::default().fg(highlight).add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            "Due to prompt injection risks, only use it with code you trust",
            Style::default().fg(primary),
        ),
    ]));
    lines.push(Line::from(Span::styled(
        "     Keep provider credentials scoped and review generated changes before applying them.",
        Style::default().fg(muted),
    )));
    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        "Press Enter to continue · Ctrl+C twice to exit",
        Style::default().fg(highlight).add_modifier(Modifier::BOLD),
    )));
}
