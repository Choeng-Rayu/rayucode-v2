//! Theme-aware ratatui renderer for `RayuAuthState`.
//!
//! Uses semantic colors from `rayucode_tui_style::theme` so Dark and Light
//! terminal palettes both remain crisp and legible.

use crate::rayu::mask_secret_input;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use rayucode_tui_render::truncate_line_with_ellipsis_to_width;
use rayucode_tui_style::theme::{
    accent_color, ai_text, brand_color, dim_color, error_color, spinner_glyph_color, warning_color,
};

use super::state::{AuthPromptReason, RayuAuthState, RayuAuthView};

pub fn build_auth_lines(state: &RayuAuthState, max_width: u16) -> Vec<Line<'static>> {
    let width = usize::from(max_width.max(1));
    let mut lines = Vec::new();
    match &state.view {
        RayuAuthView::Choose {
            selected,
            error,
            esc_hint,
        } => append_choose_lines(
            &mut lines,
            state,
            *selected,
            error.as_deref(),
            *esc_hint,
            width,
        ),
        RayuAuthView::OAuthLogin {
            auth_url,
            browser_suppressed,
            callback_input,
            cursor,
            status,
            error,
            exchanging_callback,
        } => append_oauth_lines(
            &mut lines,
            state,
            auth_url.as_deref(),
            *browser_suppressed,
            callback_input,
            *cursor,
            status,
            error.as_deref(),
            *exchanging_callback,
            width,
        ),
        RayuAuthView::ApiKeyInput {
            input,
            cursor,
            checking,
            unavailable_key,
            error,
        } => append_api_key_lines(
            &mut lines,
            state,
            input,
            *cursor,
            *checking,
            unavailable_key.is_some(),
            error.as_deref(),
            width,
        ),
    }
    lines
}

fn append_choose_lines(
    lines: &mut Vec<Line<'static>>,
    state: &RayuAuthState,
    selected: usize,
    error: Option<&str>,
    esc_hint: bool,
    width: usize,
) {
    let heading = match state.reason {
        Some(AuthPromptReason::FirstRun) | None => "Sign in to Rayu to continue",
        Some(AuthPromptReason::MissingCredentials) => "Rayu sign-in required",
        Some(AuthPromptReason::LoggedOut) => "Signed out of Rayu",
        Some(AuthPromptReason::RelaunchInvalidKey) => "Your Rayu API key needs attention",
        Some(AuthPromptReason::RelaunchNoCredit) => "No credits remaining on your Rayu API key",
    };
    lines.push(Line::from(Span::styled(
        heading,
        Style::default().fg(ai_text()).add_modifier(Modifier::BOLD),
    )));
    if let Some(notice) = state.notice.as_deref() {
        lines.push(Line::from(Span::styled(
            notice.to_string(),
            Style::default().fg(warning_color()),
        )));
    } else if state.reason == Some(AuthPromptReason::LoggedOut) {
        lines.push(Line::from(Span::styled(
            "Choose RayuCode Auth or a Rayu API key to continue.",
            Style::default().fg(dim_color()),
        )));
    }
    lines.push(Line::from(""));

    let options: [(&str, &str); 2] = [
        (
            "Sign in with RayuCode Auth (browser)",
            "Recommended · OAuth account, plan & credits via rayucode.com",
        ),
        (
            "Use a Rayu API key",
            "Paste a rayu_sk_live_… key (masked, saved to rayu.env)",
        ),
    ];
    for (idx, (title, desc)) in options.into_iter().enumerate() {
        push_numbered_option(lines, idx, idx == selected, title, desc, width);
    }

    if let Some(err) = error {
        lines.push(Line::from(Span::styled(
            format!("! {err}"),
            Style::default().fg(error_color()),
        )));
    }
    if esc_hint {
        lines.push(Line::from(Span::styled(
            "Rayu sign-in is required before entering the CLI. Choose option 1 or 2, or press Ctrl+C twice to exit.",
            Style::default().fg(warning_color()),
        )));
    }
    lines.push(Line::from(""));
    lines.push(truncate_line_with_ellipsis_to_width(
        &Line::from(Span::styled(
            "↑/↓ choose · Enter continue · 1/2 quick pick · Ctrl+C twice to exit",
            Style::default().fg(dim_color()),
        )),
        width,
    ));
}

#[allow(clippy::too_many_arguments)]
fn append_oauth_lines(
    lines: &mut Vec<Line<'static>>,
    state: &RayuAuthState,
    auth_url: Option<&str>,
    browser_suppressed: bool,
    callback_input: &str,
    cursor: usize,
    status: &str,
    error: Option<&str>,
    exchanging_callback: bool,
    width: usize,
) {
    lines.push(Line::from(Span::styled(
        "Sign in with RayuCode Auth",
        Style::default().fg(ai_text()).add_modifier(Modifier::BOLD),
    )));
    lines.push(Line::from(""));

    let status_line = if error.is_none() {
        Line::from(vec![
            Span::styled(
                format!("{} ", state.spinner_char()),
                Style::default().fg(spinner_glyph_color()),
            ),
            Span::styled(status.to_string(), Style::default().fg(ai_text())),
        ])
    } else {
        Line::from(Span::styled(
            status.to_string(),
            Style::default()
                .fg(error_color())
                .add_modifier(Modifier::BOLD),
        ))
    };
    lines.push(truncate_line_with_ellipsis_to_width(&status_line, width));

    if let Some(url) = auth_url {
        let label = if browser_suppressed {
            "Sign-in URL (open on your local device):"
        } else {
            "If the browser did not open, visit:"
        };
        lines.push(Line::from(Span::styled(
            label,
            Style::default().fg(dim_color()),
        )));
        lines.push(Line::from(Span::styled(
            url.to_string(),
            Style::default()
                .fg(accent_color())
                .add_modifier(Modifier::UNDERLINED),
        )));
    }

    lines.push(Line::from(Span::styled(
        "SSH / manual fallback — paste callback URL and press Enter:",
        Style::default().fg(dim_color()),
    )));
    lines.push(render_input_field(
        callback_input,
        cursor,
        false,
        "http://127.0.0.1:…/callback?code=…&state=…",
        exchanging_callback,
        width,
    ));

    let has_callback_text = !callback_input.trim().is_empty();
    if let Some(err) = error {
        lines.push(Line::from(Span::styled(
            format!("! {err}"),
            Style::default().fg(error_color()),
        )));
        let recovery_hint = if has_callback_text {
            "Edit/paste a valid callback URL and press Enter, Ctrl+U to clear, or Esc to go back."
        } else {
            "Press Enter to retry browser sign-in, or Esc to go back."
        };
        lines.push(Line::from(Span::styled(
            recovery_hint,
            Style::default().fg(dim_color()),
        )));
    }
    lines.push(Line::from(""));
    let footer = if exchanging_callback {
        "Completing sign-in… · Esc to cancel"
    } else if error.is_some() && has_callback_text {
        "Enter to submit URL · Ctrl+U clear · Esc to go back"
    } else if error.is_some() {
        "Enter to retry · Esc to go back · Ctrl+C twice to exit"
    } else {
        "Waiting for browser redirect… · Esc to cancel · Ctrl+C twice to exit"
    };
    lines.push(truncate_line_with_ellipsis_to_width(
        &Line::from(Span::styled(footer, Style::default().fg(dim_color()))),
        width,
    ));
}

#[allow(clippy::too_many_arguments)]
fn append_api_key_lines(
    lines: &mut Vec<Line<'static>>,
    state: &RayuAuthState,
    input: &str,
    cursor: usize,
    checking: bool,
    has_unavailable_key: bool,
    error: Option<&str>,
    width: usize,
) {
    lines.push(Line::from(Span::styled(
        "Use a Rayu API key",
        Style::default().fg(ai_text()).add_modifier(Modifier::BOLD),
    )));
    lines.push(Line::from(""));

    lines.push(Line::from(Span::styled(
        "Paste a Rayu API key (rayu_sk_live_…) — quotes and RAYU_API_KEY= are stripped automatically.",
        Style::default().fg(dim_color()),
    )));
    lines.push(truncate_line_with_ellipsis_to_width(
        &Line::from(vec![
            Span::styled("Get a key: ", Style::default().fg(dim_color())),
            Span::styled(
                crate::rayu::api_keys_url(),
                Style::default()
                    .fg(accent_color())
                    .add_modifier(Modifier::UNDERLINED),
            ),
        ]),
        width,
    ));

    lines.push(render_input_field(
        input,
        cursor,
        true,
        "rayu_sk_live_… (input is masked)",
        checking,
        width,
    ));

    if checking {
        lines.push(truncate_line_with_ellipsis_to_width(
            &Line::from(vec![
                Span::styled(
                    format!("{} ", state.spinner_char()),
                    Style::default().fg(spinner_glyph_color()),
                ),
                Span::styled(
                    "Checking your Rayu API key with the gateway…",
                    Style::default().fg(accent_color()),
                ),
            ]),
            width,
        ));
    } else if let Some(err) = error {
        let color = if has_unavailable_key {
            warning_color()
        } else {
            error_color()
        };
        lines.push(Line::from(Span::styled(
            format!("! {err}"),
            Style::default().fg(color),
        )));
    } else {
        lines.push(truncate_line_with_ellipsis_to_width(
            &Line::from(Span::styled(
                format!(
                    "Saved with 0600 permissions to {}. Never echoed to chat or history.",
                    state.snapshot.env_file_display
                ),
                Style::default().fg(dim_color()),
            )),
            width,
        ));
    }
    lines.push(Line::from(""));
    let footer = if checking {
        "Validating key against Rayu gateway… · Esc to cancel"
    } else if has_unavailable_key {
        "Enter to retry · S to save anyway · Ctrl+U clear · Esc to go back"
    } else {
        "Enter to validate · Ctrl+U clear · Esc to go back · Ctrl+C twice to exit"
    };
    lines.push(truncate_line_with_ellipsis_to_width(
        &Line::from(Span::styled(footer, Style::default().fg(dim_color()))),
        width,
    ));
}

fn push_numbered_option(
    lines: &mut Vec<Line<'static>>,
    idx: usize,
    is_selected: bool,
    title: &str,
    detail: &str,
    width: usize,
) {
    let prefix = if is_selected { "❯ " } else { "  " };
    let title_style = if is_selected {
        Style::default()
            .fg(brand_color())
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(ai_text())
    };
    let num_style = if is_selected {
        Style::default()
            .fg(accent_color())
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(dim_color())
    };
    let row = Line::from(vec![
        Span::styled(prefix, num_style),
        Span::styled(format!("{}. ", idx + 1), num_style),
        Span::styled(title.to_string(), title_style),
    ]);
    lines.push(truncate_line_with_ellipsis_to_width(&row, width));
    lines.push(truncate_line_with_ellipsis_to_width(
        &Line::from(Span::styled(
            format!("     {detail}"),
            Style::default().fg(dim_color()),
        )),
        width,
    ));
}

fn render_input_field(
    value: &str,
    cursor: usize,
    mask: bool,
    placeholder: &str,
    disabled: bool,
    width: usize,
) -> Line<'static> {
    let prompt_style = Style::default()
        .fg(if disabled {
            dim_color()
        } else {
            accent_color()
        })
        .add_modifier(Modifier::BOLD);
    if value.is_empty() {
        let mut spans = vec![Span::styled("❯ ", prompt_style)];
        if !disabled {
            spans.push(Span::styled("▌", Style::default().fg(accent_color())));
        }
        spans.push(Span::styled(
            placeholder.to_string(),
            Style::default().fg(dim_color()),
        ));
        return truncate_line_with_ellipsis_to_width(&Line::from(spans), width);
    }

    let rendered = if mask {
        mask_secret_input(value)
    } else {
        value.to_string()
    };
    // For masked secrets, char count == byte count of `*`, so map char index safely.
    let char_offset = value
        .get(..cursor.min(value.len()))
        .map(|prefix| prefix.chars().count())
        .unwrap_or_else(|| value.chars().count());
    let byte_split = rendered
        .char_indices()
        .nth(char_offset)
        .map(|(i, _)| i)
        .unwrap_or(rendered.len());
    let (before, after) = rendered.split_at(byte_split);
    let text_style = Style::default().fg(if disabled { dim_color() } else { ai_text() });
    let mut spans = vec![
        Span::styled("❯ ", prompt_style),
        Span::styled(before.to_string(), text_style),
    ];
    if !disabled {
        spans.push(Span::styled("▌", Style::default().fg(accent_color())));
    }
    if !after.is_empty() {
        spans.push(Span::styled(after.to_string(), text_style));
    }
    Line::from(spans)
}
