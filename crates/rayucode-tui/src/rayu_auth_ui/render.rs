//! Theme-aware ratatui renderer for `RayuAuthState`.
//!
//! Uses semantic colors from `rayucode_tui_style::theme` so Dark and Light
//! terminal palettes both remain crisp and legible. Shares one view builder
//! between fullscreen `pre_ui_setup` and the in-TUI docked bottom panel.

use crate::rayu::{ActiveRayuCredential, ApiKeyVerdict, RayuAuthSnapshot, mask_secret_input};
use crate::tui::markdown::wrap_line;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use rayucode_tui_render::truncate_line_with_ellipsis_to_width;
use rayucode_tui_style::theme::{
    accent_color, ai_text, border_color, brand_color, dim_color, error_color, spinner_glyph_color,
    success_color, warning_color,
};

use super::state::{AuthPromptReason, RayuAuthState, RayuAuthView};

pub fn build_auth_lines(state: &RayuAuthState, max_width: u16, compact: bool) -> Vec<Line<'static>> {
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
            compact,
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
            compact,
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
            compact,
        ),
        RayuAuthView::Logout {
            selected,
            options,
            error,
        } => append_logout_lines(&mut lines, state, *selected, options, error.as_deref(), width),
        RayuAuthView::AccountHub {
            selected,
            actions,
            notice,
        } => append_account_hub_lines(
            &mut lines,
            state,
            *selected,
            actions,
            notice.as_deref(),
            width,
        ),
    }
    lines
}

fn wrap_body_lines(lines: Vec<Line<'static>>, width: usize) -> Vec<Line<'static>> {
    let w = width.max(1);
    let mut wrapped = Vec::with_capacity(lines.len());
    for line in lines {
        if line.spans.is_empty() {
            wrapped.push(line);
        } else {
            wrapped.extend(wrap_line(line, w));
        }
    }
    wrapped
}

pub fn panel_height(state: &RayuAuthState, width: u16, budget: u16) -> u16 {
    if budget == 0 || width == 0 {
        return 0;
    }
    let body = wrap_body_lines(build_auth_lines(state, width, true), usize::from(width));
    // Top rule (1) + header (1) + wrapped body + footer (1) + bottom rule (1)
    let desired = body.len().saturating_add(4);
    (desired as u16).min(budget).max(budget.min(6))
}

pub fn draw_docked_panel(frame: &mut Frame<'_>, area: Rect, state: &RayuAuthState) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let w = usize::from(area.width);
    let rule = Line::from(Span::styled(
        "─".repeat(w),
        Style::default().fg(border_color()),
    ));
    let header = build_panel_header(state, w);
    let footer = build_panel_footer(state, w);
    let body = wrap_body_lines(build_auth_lines(state, area.width, true), w);

    let max_rows = usize::from(area.height);
    let mut rows = Vec::with_capacity(max_rows);
    rows.push(rule.clone());
    if rows.len() < max_rows {
        rows.push(header);
    }
    let body_budget = max_rows.saturating_sub(4);
    for line in body.into_iter().take(body_budget) {
        rows.push(line);
    }
    if rows.len() + 1 < max_rows {
        rows.push(footer);
    }
    if rows.len() < max_rows {
        rows.push(rule);
    }
    frame.render_widget(Paragraph::new(rows), area);
}

fn build_panel_header(state: &RayuAuthState, width: usize) -> Line<'static> {
    let bold = Style::default().fg(ai_text()).add_modifier(Modifier::BOLD);
    let (badge, badge_color, title) = match &state.view {
        RayuAuthView::Choose { .. } => ("SIGN IN", brand_color(), "Sign in to Rayu"),
        RayuAuthView::OAuthLogin { .. } => ("OAUTH", accent_color(), "Rayu browser sign-in"),
        RayuAuthView::ApiKeyInput { .. } => ("API KEY", accent_color(), "Use a Rayu API key"),
        RayuAuthView::Logout { .. } => ("SIGN OUT", warning_color(), "Sign out of Rayu"),
        RayuAuthView::AccountHub { .. } => ("ACCOUNT", brand_color(), "Rayu account"),
    };
    let status_dot = if state.snapshot.is_signed_in() {
        Span::styled("  ● ", Style::default().fg(success_color()))
    } else {
        Span::styled("  ○ ", Style::default().fg(dim_color()))
    };
    let status_text = Span::styled(
        state.snapshot.short_status_label(),
        Style::default().fg(dim_color()),
    );
    truncate_line_with_ellipsis_to_width(
        &Line::from(vec![
            Span::styled(
                format!("[{badge}] "),
                Style::default()
                    .fg(badge_color)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(title, bold),
            status_dot,
            status_text,
        ]),
        width,
    )
}

fn build_panel_footer(state: &RayuAuthState, width: usize) -> Line<'static> {
    let key = Style::default()
        .fg(accent_color())
        .add_modifier(Modifier::BOLD);
    let dim = Style::default().fg(dim_color());
    let spans = match &state.view {
        RayuAuthView::Choose { .. } => vec![
            Span::styled("[↑/↓]", key),
            Span::styled(" Choose  ", dim),
            Span::styled("[Enter]", key),
            Span::styled(" Continue  ", dim),
            Span::styled("[1/2]", key),
            Span::styled(" Quick pick  ", dim),
            Span::styled("[Esc]", key),
            Span::styled(" Close", dim),
        ],
        RayuAuthView::OAuthLogin {
            exchanging_callback,
            ..
        } => {
            if *exchanging_callback {
                vec![
                    Span::styled("[Esc]", key),
                    Span::styled(" Cancel sign-in", dim),
                ]
            } else {
                vec![
                    Span::styled("[Paste + Enter]", key),
                    Span::styled(" Manual callback  ", dim),
                    Span::styled("[Ctrl+U]", key),
                    Span::styled(" Clear  ", dim),
                    Span::styled("[Esc]", key),
                    Span::styled(" Back", dim),
                ]
            }
        }
        RayuAuthView::ApiKeyInput {
            checking,
            unavailable_key,
            ..
        } => {
            if *checking {
                vec![
                    Span::styled("[Esc]", key),
                    Span::styled(" Cancel validation", dim),
                ]
            } else if unavailable_key.is_some() {
                vec![
                    Span::styled("[Enter]", key),
                    Span::styled(" Retry  ", dim),
                    Span::styled("[S]", key),
                    Span::styled(" Save anyway  ", dim),
                    Span::styled("[Ctrl+U]", key),
                    Span::styled(" Clear  ", dim),
                    Span::styled("[Esc]", key),
                    Span::styled(" Back", dim),
                ]
            } else {
                vec![
                    Span::styled("[Enter]", key),
                    Span::styled(" Validate & save  ", dim),
                    Span::styled("[Ctrl+U]", key),
                    Span::styled(" Clear  ", dim),
                    Span::styled("[Esc]", key),
                    Span::styled(" Back", dim),
                ]
            }
        }
        RayuAuthView::Logout { .. } | RayuAuthView::AccountHub { .. } => vec![
            Span::styled("[↑/↓]", key),
            Span::styled(" Choose  ", dim),
            Span::styled("[Enter]", key),
            Span::styled(" Run  ", dim),
            Span::styled("[1-9]", key),
            Span::styled(" Quick pick  ", dim),
            Span::styled("[Esc]", key),
            Span::styled(" Close", dim),
        ],
    };
    truncate_line_with_ellipsis_to_width(&Line::from(spans), width)
}

fn append_choose_lines(
    lines: &mut Vec<Line<'static>>,
    state: &RayuAuthState,
    selected: usize,
    error: Option<&str>,
    esc_hint: bool,
    width: usize,
    compact: bool,
) {
    if !compact {
        let heading = match state.reason {
            Some(AuthPromptReason::FirstRun) | None => "Sign in to Rayu to continue",
            Some(AuthPromptReason::MissingCredentials) => "Rayu sign-in required",
            Some(AuthPromptReason::RelaunchInvalidKey) => "Your Rayu API key needs attention",
            Some(AuthPromptReason::RelaunchNoCredit) => "No credits remaining on your Rayu API key",
        };
        lines.push(Line::from(Span::styled(
            heading,
            Style::default().fg(ai_text()).add_modifier(Modifier::BOLD),
        )));
    }
    if let Some(notice) = state.notice.as_deref() {
        lines.push(Line::from(Span::styled(
            notice.to_string(),
            Style::default().fg(warning_color()),
        )));
    }
    if state.dismissible && state.snapshot.is_signed_in() {
        lines.push(truncate_line_with_ellipsis_to_width(
            &Line::from(vec![
                Span::styled("Active: ", Style::default().fg(dim_color())),
                Span::styled(
                    describe_active_credential(&state.snapshot),
                    Style::default().fg(ai_text()),
                ),
            ]),
            width,
        ));
    }
    if !compact {
        lines.push(Line::from(""));
    }

    let mut options: Vec<(&str, &str)> = vec![
        (
            "Sign in to Rayu (browser account)",
            "Recommended · OAuth account, plan & credits via rayucode.com",
        ),
        (
            "Use a Rayu API key",
            "Paste a rayu_sk_live_… key (masked, saved to rayu.env)",
        ),
    ];
    if state.choose_option_count() >= 3 {
        options.push((
            "Sign out or remove credentials…",
            "Inspect active credentials or clear saved sign-in",
        ));
    }
    for (idx, (title, desc)) in options.into_iter().enumerate() {
        push_numbered_option(lines, idx, idx == selected, title, desc, width, compact);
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
    if !compact {
        lines.push(Line::from(""));
        lines.push(truncate_line_with_ellipsis_to_width(
            &Line::from(Span::styled(
                "↑/↓ choose · Enter continue · 1/2 quick pick · Ctrl+C twice to exit",
                Style::default().fg(dim_color()),
            )),
            width,
        ));
    }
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
    compact: bool,
) {
    if !compact {
        lines.push(Line::from(Span::styled(
            "Sign in to Rayu",
            Style::default().fg(ai_text()).add_modifier(Modifier::BOLD),
        )));
        lines.push(Line::from(""));
    }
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

    if let Some(err) = error {
        lines.push(Line::from(Span::styled(
            format!("! {err}"),
            Style::default().fg(error_color()),
        )));
        lines.push(Line::from(Span::styled(
            "Press Enter to retry browser sign-in, or Esc to go back.",
            Style::default().fg(dim_color()),
        )));
    }
    if !compact {
        lines.push(Line::from(""));
        let footer = if exchanging_callback {
            "Completing sign-in… · Esc to cancel"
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
    compact: bool,
) {
    if !compact {
        lines.push(Line::from(Span::styled(
            "Use a Rayu API key",
            Style::default().fg(ai_text()).add_modifier(Modifier::BOLD),
        )));
        lines.push(Line::from(""));
    }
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
    if !compact {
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
}

fn append_logout_lines(
    lines: &mut Vec<Line<'static>>,
    state: &RayuAuthState,
    selected: usize,
    options: &[super::state::LogoutOption],
    error: Option<&str>,
    width: usize,
) {
    lines.push(truncate_line_with_ellipsis_to_width(
        &Line::from(vec![
            Span::styled("Current: ", Style::default().fg(dim_color())),
            Span::styled(
                describe_active_credential(&state.snapshot),
                Style::default().fg(ai_text()).add_modifier(Modifier::BOLD),
            ),
        ]),
        width,
    ));
    if let Some(env_masked) = state.snapshot.env_api_key_masked.as_deref() {
        lines.push(Line::from(Span::styled(
            format!("Shell $RAYU_API_KEY ({env_masked}) stays set until you run: unset RAYU_API_KEY"),
            Style::default().fg(warning_color()),
        )));
    }
    for (idx, opt) in options.iter().enumerate() {
        push_numbered_option(
            lines,
            idx,
            idx == selected,
            opt.title(),
            opt.detail(),
            width,
            true,
        );
    }
    if let Some(err) = error {
        lines.push(Line::from(Span::styled(
            format!("! {err}"),
            Style::default().fg(error_color()),
        )));
    }
}

fn append_account_hub_lines(
    lines: &mut Vec<Line<'static>>,
    state: &RayuAuthState,
    selected: usize,
    actions: &[super::state::AccountHubAction],
    notice: Option<&str>,
    width: usize,
) {
    lines.push(truncate_line_with_ellipsis_to_width(
        &Line::from(vec![
            Span::styled("Active: ", Style::default().fg(dim_color())),
            Span::styled(
                describe_active_credential(&state.snapshot),
                Style::default().fg(ai_text()).add_modifier(Modifier::BOLD),
            ),
        ]),
        width,
    ));
    if state.snapshot.oauth_shadows_api_key {
        let key_desc = state
            .snapshot
            .env_api_key_masked
            .as_deref()
            .or(state.snapshot.saved_api_key_masked.as_deref())
            .unwrap_or("API key");
        lines.push(truncate_line_with_ellipsis_to_width(
            &Line::from(Span::styled(
                format!("Info: browser session takes priority over {key_desc}."),
                Style::default().fg(dim_color()),
            )),
            width,
        ));
    } else if state.snapshot.env_overrides_saved_key {
        lines.push(truncate_line_with_ellipsis_to_width(
            &Line::from(Span::styled(
                "Warning: shell $RAYU_API_KEY overrides your saved rayu.env key.",
                Style::default().fg(warning_color()),
            )),
            width,
        ));
    }
    for (idx, &action) in actions.iter().enumerate() {
        push_numbered_option(
            lines,
            idx,
            idx == selected,
            action.title(&state.snapshot),
            action.detail(&state.snapshot),
            width,
            true,
        );
    }
    if let Some(msg) = notice {
        lines.push(truncate_line_with_ellipsis_to_width(
            &Line::from(Span::styled(
                msg.to_string(),
                Style::default().fg(success_color()),
            )),
            width,
        ));
    }
}

fn push_numbered_option(
    lines: &mut Vec<Line<'static>>,
    idx: usize,
    is_selected: bool,
    title: &str,
    detail: &str,
    width: usize,
    compact: bool,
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
    let row = if compact {
        Line::from(vec![
            Span::styled(prefix, num_style),
            Span::styled(format!("{}. ", idx + 1), num_style),
            Span::styled(title.to_string(), title_style),
            Span::styled(" — ", Style::default().fg(dim_color())),
            Span::styled(detail.to_string(), Style::default().fg(dim_color())),
        ])
    } else {
        Line::from(vec![
            Span::styled(prefix, num_style),
            Span::styled(format!("{}. ", idx + 1), num_style),
            Span::styled(title.to_string(), title_style),
        ])
    };
    lines.push(truncate_line_with_ellipsis_to_width(&row, width));
    if !compact {
        lines.push(truncate_line_with_ellipsis_to_width(
            &Line::from(Span::styled(
                format!("     {detail}"),
                Style::default().fg(dim_color()),
            )),
            width,
        ));
    }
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

fn describe_active_credential(snapshot: &RayuAuthSnapshot) -> String {
    match &snapshot.active {
        ActiveRayuCredential::OAuth {
            email,
            display_name,
            ..
        } => {
            let who = email
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .or_else(|| display_name.as_deref().filter(|s| !s.trim().is_empty()))
                .unwrap_or("signed in");
            format!("Browser account ({who})")
        }
        ActiveRayuCredential::ApiKey {
            source,
            masked_preview,
            verdict,
            plan_name,
        } => {
            let mut parts = vec![format!("API key ({masked_preview} · {})", source.label())];
            if let Some(plan) = plan_name.as_deref().filter(|s| !s.trim().is_empty()) {
                parts.push(plan.to_string());
            }
            match verdict {
                Some(ApiKeyVerdict::Invalid) => parts.push("rejected".to_string()),
                Some(ApiKeyVerdict::NoCredit) => parts.push("no credits".to_string()),
                _ => {}
            }
            parts.join(" · ")
        }
        ActiveRayuCredential::SignedOut => "Signed out".to_string(),
    }
}
