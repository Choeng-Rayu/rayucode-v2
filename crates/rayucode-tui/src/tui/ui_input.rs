#[path = "ui_input/command_suggestions.rs"]
mod command_suggestions;
use command_suggestions::*;

use super::inline_interactive_ui::format_elapsed;
use super::selection_highlight::highlight_line_selection;
use super::tools_ui::{get_tool_activity_detail, summarize_batch_running_tools_compact};
use super::visual_debug::{self, FrameCaptureBuilder};
use super::{
    ProcessingStatus, TuiState, accent_color, ai_color, asap_color, dim_color, pending_color,
    queued_color, rainbow_prompt_color, truncate_line_with_ellipsis_to_width, user_bg, user_text,
};
use crate::message::ConnectionPhase;
use crate::tui::app;
use crate::tui::app::waiting_messages::WaitingAction;
use crate::tui::color_support::rgb;
use crate::tui::detect_kv_cache_problem;
use crate::tui::info_widget::occasional_status_tip;
use crate::tui::khmer_text;
use crate::tui::layout_utils;
use crate::tui::session_facts;
use ratatui::{prelude::*, style::Modifier, widgets::Paragraph};
use unicode_width::UnicodeWidthStr;

fn shell_mode_color() -> Color {
    rayucode_tui_style::theme::bash_border_color()
}

// The bang lives in the draft so history, selection and submission all see it.
const SHELL_PROMPT_INDENT: &str = " ";
pub(super) const CHAT_PROMPT: &str = "❯ ";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ComposerMode {
    Chat,
    SlashCommand,
    ShellLocal,
    ShellRemote,
}

impl ComposerMode {
    fn is_shell(self) -> bool {
        matches!(self, Self::ShellLocal | Self::ShellRemote)
    }
}

fn composer_mode(input: &str, is_remote_mode: bool) -> ComposerMode {
    if app::extract_input_shell_command(input).is_some() {
        if is_remote_mode {
            ComposerMode::ShellRemote
        } else {
            ComposerMode::ShellLocal
        }
    } else if app::has_safe_slash_command_token(input) {
        ComposerMode::SlashCommand
    } else {
        ComposerMode::Chat
    }
}

fn shell_mode_hint(mode: ComposerMode) -> Option<&'static str> {
    match mode {
        ComposerMode::ShellLocal => Some("  shell mode · Enter runs locally"),
        ComposerMode::ShellRemote => Some("  shell mode · Enter runs on server"),
        _ => None,
    }
}

fn normalize_repaint_sensitive_notice_text(text: &str) -> String {
    text.replace("⚠️", "⚠")
}

fn command_suggestion_window_start(
    selected: usize,
    suggestion_count: usize,
    limit: usize,
) -> usize {
    selected
        .saturating_add(1)
        .saturating_sub(limit)
        .min(suggestion_count.saturating_sub(limit))
}

/// Position a composer overlay on the side with room for the most rows.
/// The command palette prefers above the composer when both sides fit.
fn command_suggestions_overlay_rect(
    input_area: Rect,
    line_count: u16,
    frame_area: Rect,
    prefer_above: bool,
) -> Option<Rect> {
    let below_start = input_area.bottom();
    let below_rows = line_count.min(frame_area.bottom().saturating_sub(below_start));
    let above_rows = line_count.min(input_area.y.saturating_sub(frame_area.y));
    if input_area.width == 0 || (above_rows == 0 && below_rows == 0) {
        return None;
    }
    let (y, height) = if above_rows > below_rows || (prefer_above && above_rows == below_rows) {
        (input_area.y - above_rows, above_rows)
    } else {
        (below_start, below_rows)
    };
    Some(Rect::new(input_area.x, y, input_area.width, height))
}

/// Whether the command/mention palette is active for the current composer state.
fn command_suggestions_active(app: &dyn TuiState, suggestions: &[(String, &'static str)]) -> bool {
    let mode = composer_mode(app.input(), app.is_remote_mode());
    let mention_active =
        app::active_file_mention_before_cursor(app.input(), app.cursor_pos()).is_some();
    !suggestions.is_empty()
        && matches!(mode, ComposerMode::SlashCommand | ComposerMode::Chat)
        && (matches!(mode, ComposerMode::SlashCommand) || mention_active || !app.is_processing())
}

/// Draw the Ctrl+R reverse prompt-history search overlay. Reuses the
/// command-palette positioning: floats below (or above) the input without
/// reserving layout height. Shows the query line plus the match list with the
/// selected row highlighted.
pub(super) fn draw_prompt_history_search_overlay(
    frame: &mut Frame,
    app: &dyn TuiState,
    area: Rect,
) {
    let Some(view) = app.prompt_history_search() else {
        return;
    };
    const VISIBLE_LIMIT: usize = 8;

    let accent = Style::default().fg(rayucode_tui_style::theme::suggestion_color());
    let dim = Style::default().fg(dim_color());
    let normal = Style::default().fg(dim_color());

    let mut lines: Vec<Line<'static>> = Vec::new();
    lines.push(Line::from(vec![
        Span::styled("search prompts: ", dim),
        Span::styled(view.query.clone(), accent),
        Span::styled("█", accent),
        Span::styled(
            "  ↑↓ select · ↵ insert · Esc cancel",
            Style::default().fg(dim_color()),
        ),
    ]));

    if view.matches.is_empty() {
        if view.query.trim().is_empty() {
            lines.push(Line::from(Span::styled("  type to search history", dim)));
        } else {
            lines.push(Line::from(Span::styled("  no matches", dim)));
        }
    } else {
        // Keep the selected row inside the visible window.
        let window_start = view
            .selected
            .saturating_sub(VISIBLE_LIMIT.saturating_sub(1))
            .min(
                view.matches
                    .len()
                    .saturating_sub(VISIBLE_LIMIT.min(view.matches.len())),
            );
        let visible = view
            .matches
            .iter()
            .enumerate()
            .skip(window_start)
            .take(VISIBLE_LIMIT);
        for (index, preview) in visible {
            let is_selected = index == view.selected;
            let marker = if is_selected { "▸ " } else { "  " };
            let style = if is_selected { accent } else { normal };
            let mut spans = vec![
                Span::styled(marker.to_string(), style),
                Span::styled(preview.clone(), style),
            ];
            if index == window_start + VISIBLE_LIMIT - 1
                && view.matches.len() > window_start + VISIBLE_LIMIT
            {
                spans.push(Span::styled(
                    format!(
                        "  +{} more",
                        view.matches.len() - (window_start + VISIBLE_LIMIT)
                    ),
                    dim,
                ));
            }
            lines.push(Line::from(spans));
        }
    }

    let Some(rect) =
        command_suggestions_overlay_rect(area, lines.len() as u16, frame.area(), false)
    else {
        return;
    };
    lines.truncate(rect.height as usize);
    frame.render_widget(ratatui::widgets::Clear, rect);
    frame.render_widget(Paragraph::new(lines), rect);
}

/// Draw the command-suggestion popover as a late overlay pass.
///
/// Called after the chunked layout (and info widgets) have rendered so the
/// palette floats over existing rows instead of reserving layout height.
pub(super) fn draw_command_suggestions_overlay(frame: &mut Frame, app: &dyn TuiState, area: Rect) {
    // Cleared every frame; set again below only when the palette is drawn, so
    // a click can never land on a palette that is no longer on screen.
    super::record_command_suggestions_area(None);
    super::record_model_picker_area(None);
    let mut bounds = frame.area();
    if bounds.height <= 8 && !app.display_messages().is_empty() && area.y > bounds.y {
        // Keep a transcript row visible when the palette has only a few rows
        // to share with the composer.
        bounds.y += 1;
        bounds.height -= 1;
    }
    if let Some(picker) = app.inline_interactive_state()
        && picker.kind == crate::tui::PickerKind::Model
    {
        // Use the command palette surface, not a separate bordered picker.
        // Keep it above the composer and size the window before building rows
        // so the selected model remains visible even on short terminals.
        let height = area.y.saturating_sub(bounds.y);
        let mut lines =
            super::inline_interactive_ui::model_suggestion_lines(picker, height as usize);
        for line in &mut lines {
            *line = rayucode_tui_render::truncate_line_with_ellipsis_to_width(
                line,
                area.width as usize,
            );
        }
        if !lines.is_empty() && area.width > 0 {
            let rect = Rect::new(
                area.x,
                area.y - lines.len() as u16,
                area.width,
                lines.len() as u16,
            );
            frame.render_widget(ratatui::widgets::Clear, rect);
            frame.render_widget(Paragraph::new(lines), rect);
            // Model rows come first, one per row: make them clickable.
            if let Some((start, visible)) =
                super::inline_interactive_ui::model_suggestion_window(picker, height as usize)
            {
                let rows = Rect {
                    height: (visible as u16).min(rect.height),
                    ..rect
                };
                super::record_model_picker_area(Some((rows, start)));
            }
        }
        return;
    }
    let suggestions = app.command_suggestions();
    if !command_suggestions_active(app, &suggestions) {
        return;
    }
    let rows = suggestions.len().min(app::COMMAND_SUGGESTION_VISIBLE_LIMIT) as u16;
    let Some(rect) = command_suggestions_overlay_rect(area, rows, bounds, true) else {
        return;
    };
    let mut lines = command_suggestion_lines(app, &suggestions, usize::from(rect.height));
    for line in &mut lines {
        *line = rayucode_tui_render::truncate_line_with_ellipsis_to_width(
            line,
            usize::from(rect.width),
        );
    }
    if app.centered_mode() {
        lines = lines
            .into_iter()
            .map(|l| l.alignment(Alignment::Center))
            .collect();
    }
    frame.render_widget(ratatui::widgets::Clear, rect);
    frame.render_widget(Paragraph::new(lines), rect);
    // Centered mode shifts text inside the row but keeps one suggestion per
    // row, so row -> index still holds.
    let window_start = if suggestions.len() <= 1 {
        0
    } else {
        command_suggestion_window_start(
            app.command_suggestion_selected()
                .min(suggestions.len().saturating_sub(1)),
            suggestions.len(),
            usize::from(rect.height),
        )
    };
    super::record_command_suggestions_area(Some((rect, window_start)));
}

/// Extract the active slash-command or `@` file/folder mention query that
/// should be matched against suggestion labels for character highlighting.
fn command_suggestion_needle(input: &str, cursor_pos: usize) -> Option<String> {
    if let Some(mention) = app::active_file_mention_before_cursor(input, cursor_pos) {
        let needle = mention.highlight_needle();
        return (!needle.is_empty()).then_some(needle);
    }
    let trimmed = input.trim_start();
    if !trimmed.starts_with('/') {
        return None;
    }
    Some(trimmed.to_string())
}

/// Blend a palette color toward white to emphasize a matched character while
/// keeping its original hue.
pub(crate) fn brighten_command_color(color: Option<Color>) -> Color {
    match color {
        Some(Color::Rgb(r, g, b)) => {
            let lift = |c: u8| -> u8 { c.saturating_add((255 - c) / 2) };
            rgb(lift(r), lift(g), lift(b))
        }
        _ => rgb(255, 255, 255),
    }
}

/// Blend a palette color toward black so unmatched characters recede.
pub(crate) fn dim_command_color(color: Option<Color>) -> Color {
    match color {
        Some(Color::Rgb(r, g, b)) => rgb(r / 2, g / 2, b / 2),
        other => other.unwrap_or_else(dim_color),
    }
}

pub(super) fn input_hint_line_height(app: &dyn TuiState) -> u16 {
    if app.login_input_hint().is_some() || app.voice_composer_preview().is_some() {
        return 1;
    }
    // Command suggestions render as an overlay (see
    // `draw_command_suggestions_overlay`) and intentionally reserve no layout
    // height: opening the palette must not move the transcript or footer.
    if command_suggestions_active(app, &app.command_suggestions()) {
        return 0;
    }
    let mode = composer_mode(app.input(), app.is_remote_mode());

    u16::from(
        shell_mode_hint(mode).is_some()
            || app.next_prompt_new_session_armed()
            || (app.is_processing() && !app.input().is_empty()),
    )
}

pub(super) fn send_mode_reserved_width(app: &dyn TuiState) -> usize {
    use unicode_width::UnicodeWidthStr;

    let (icon, _) = send_mode_indicator(app);
    icon.width() + 1
}

pub(super) fn input_prompt(app: &dyn TuiState) -> (&'static str, Color) {
    if app.login_input_hint().is_some() {
        return (" login> ", accent_color());
    }
    let mode = composer_mode(app.input(), app.is_remote_mode());
    if mode.is_shell() {
        (SHELL_PROMPT_INDENT, shell_mode_color())
    } else if app.is_processing() {
        (CHAT_PROMPT, queued_color())
    } else if app.active_skill().is_some() {
        ("» ", accent_color())
    } else {
        (CHAT_PROMPT, rayucode_tui_style::theme::prompt_char_color())
    }
}

pub(crate) fn input_prompt_len(app: &dyn TuiState, next_prompt: usize) -> usize {
    use unicode_width::UnicodeWidthStr;

    let (prompt_char, _) = input_prompt(app);
    next_prompt.to_string().len() + prompt_char.width()
}

pub(crate) fn next_input_prompt_number(app: &dyn TuiState) -> usize {
    app.compacted_hidden_user_prompts()
        .saturating_add(app.display_user_message_count())
        .saturating_add(pending_prompt_count(app))
        .saturating_add(1)
}

pub(super) fn wrapped_input_line_count(
    app: &dyn TuiState,
    area_width: u16,
    next_prompt: usize,
) -> usize {
    let prompt_len = input_prompt_len(app, next_prompt);
    let Some(line_width) = composer_line_width(app, area_width, next_prompt) else {
        return 1;
    };

    let num_str = next_prompt.to_string();
    let (prompt_char, caret_color) = input_prompt(app);
    let preview = app.voice_composer_preview();
    let (lines, _, _) = wrap_input_text_with_ghost(
        app.input(),
        app.cursor_pos(),
        line_width,
        &num_str,
        prompt_char,
        caret_color,
        prompt_len,
        &|number| app.input_image_attached(number),
        &|number| app.input_pasted_attached(number),
        voice_ghost(preview.as_ref()),
    );
    lines.len().max(1)
}

pub(super) fn pending_prompt_count(app: &dyn TuiState) -> usize {
    let pending_count = if app.is_processing() {
        app.pending_soft_interrupts().len()
    } else {
        0
    };
    let interleave = app.is_processing()
        && app
            .interleave_message()
            .map(|msg| !msg.is_empty())
            .unwrap_or(false);
    app.queued_messages().len()
        + app.queued_commands().len()
        + pending_count
        + if interleave { 1 } else { 0 }
}

pub(super) fn pending_queue_preview(app: &dyn TuiState) -> Vec<String> {
    let mut previews = Vec::new();
    if app.is_processing() {
        for msg in app.pending_soft_interrupts() {
            if !msg.is_empty() {
                let normalized = normalize_repaint_sensitive_notice_text(msg);
                previews.push(format!(
                    "↻ {}",
                    normalized.chars().take(100).collect::<String>()
                ));
            }
        }
        if let Some(msg) = app.interleave_message()
            && !msg.is_empty()
        {
            let normalized = normalize_repaint_sensitive_notice_text(msg);
            previews.push(format!(
                "⚡ {}",
                normalized.chars().take(100).collect::<String>()
            ));
        }
    }
    for msg in app.queued_commands() {
        let normalized = normalize_repaint_sensitive_notice_text(msg);
        previews.push(format!(
            "⏳ {}",
            normalized.chars().take(100).collect::<String>()
        ));
    }
    for msg in app.queued_messages() {
        let normalized = normalize_repaint_sensitive_notice_text(msg);
        previews.push(format!(
            "⏳ {}",
            normalized.chars().take(100).collect::<String>()
        ));
    }
    previews
}

pub(super) fn draw_queued(frame: &mut Frame, app: &dyn TuiState, area: Rect, start_num: usize) {
    let mut items: Vec<(QueuedMsgType, &str)> = Vec::new();
    if app.is_processing() {
        for msg in app.pending_soft_interrupts() {
            if !msg.is_empty() {
                items.push((QueuedMsgType::Pending, msg.as_str()));
            }
        }
        if let Some(msg) = app.interleave_message()
            && !msg.is_empty()
        {
            items.push((QueuedMsgType::Interleave, msg));
        }
    }
    for msg in app.queued_commands() {
        items.push((QueuedMsgType::Queued, msg.as_str()));
    }
    for msg in app.queued_messages() {
        let kind = if crate::todo::is_auto_poke_message(msg) {
            QueuedMsgType::Auto
        } else {
            QueuedMsgType::Queued
        };
        items.push((kind, msg.as_str()));
    }

    let shown = items.len().min(MAX_WAITING_SHOWN).min(area.height.into());
    let left = |line: &Line| {
        let free = area.width.saturating_sub(line.width() as u16);
        area.x + if app.centered_mode() { free / 2 } else { 0 }
    };
    let mut y = area.y;
    for (index, (kind, text)) in items.iter().take(shown).enumerate() {
        let number_color = rainbow_prompt_color(items.len() - index);
        let number = Span::styled(
            format!("{}", start_num + index),
            Style::default().fg(number_color),
        );
        // Automatic follow-ups are long prompts for the AI; a short label shows that
        // Rayu queued them and not the user.
        if matches!(kind, QueuedMsgType::Auto) {
            let label = "auto: continue open todos (Esc to stop)";
            let line = Line::from(vec![
                number,
                Span::styled(" ↻ ", Style::default().fg(pending_color())),
                Span::styled(label, Style::default().fg(queued_color()).dim()),
            ]);
            let row = Rect::new(left(&line), y, area.width, 1).intersection(area);
            frame.render_widget(Paragraph::new(line), row);
            y += 1;
            continue;
        }
        const CANCEL: &str = " ✕ ";
        let back = Style::default().bg(user_bg());
        let one_line = text.split_whitespace().collect::<Vec<_>>().join(" ");
        let one_line = khmer_text::pack(&normalize_repaint_sensitive_notice_text(&one_line));
        let message = Line::from(vec![
            number,
            Span::styled("❯ ", back.fg(kind.color())),
            Span::styled(format!("{one_line} "), back.fg(user_text())),
        ]);
        let room = usize::from(area.width).saturating_sub(CANCEL.width());
        let mut line = truncate_line_with_ellipsis_to_width(&message, room);
        let before = line.width() as u16;
        let cancel = back.fg(rgb(230, 110, 110));
        line.spans.push(Span::styled(CANCEL, cancel));
        let row = Rect::new(left(&line), y, area.width, 1).intersection(area);
        let button = Rect::new(row.x + before, y, CANCEL.width() as u16, 1);
        super::record_waiting_action(
            button.intersection(area),
            WaitingAction::Cancel(text.to_string()),
        );
        // A bar over the whole row sets it apart from the chat.
        frame.buffer_mut().set_style(row, back);
        frame.render_widget(Paragraph::new(line), row);
        y += 1;
    }
    if y >= area.bottom() {
        return;
    }

    // One row for all of them, as they are sent together.
    let dim = Style::default().fg(dim_color());
    let button = Style::default().fg(accent_color()).bold();
    let waits = items
        .iter()
        .any(|(kind, _)| matches!(kind, QueuedMsgType::Queued));
    let mut state = match items.len() - shown {
        0 => String::new(),
        more => format!("+{more} more · "),
    };
    state.push_str(if waits {
        "Queued"
    } else {
        "The AI reads it at its next step"
    });
    let mut line = Line::from(Span::styled(format!("  └ {state}"), dim));
    let mut buttons = Vec::new();
    for (name, keys, action) in [
        ("Send now", " ctrl+x ctrl+s", WaitingAction::SendNow),
        ("Edit", " ctrl+↑", WaitingAction::Edit),
    ] {
        // Without room for the keys the name can still be clicked.
        for keys in [keys, ""] {
            let start = line.width() + 3;
            if start + name.width() + keys.width() <= area.width.into() {
                line.push_span(Span::styled(" · ", dim));
                line.push_span(Span::styled(name, button));
                line.push_span(Span::styled(keys, dim));
                buttons.push((start as u16, (name.width() + keys.width()) as u16, action));
                break;
            }
        }
    }
    let row = Rect::new(left(&line), y, area.width, 1).intersection(area);
    for (start, width, action) in buttons {
        super::record_waiting_action(Rect::new(row.x + start, y, width, 1), action);
    }
    frame.render_widget(Paragraph::new(line), row);
}

const MAX_WAITING_SHOWN: usize = 3;

/// Rows for `count` waiting messages, and one for what can be done with those of the user.
pub(super) fn waiting_rows(app: &dyn TuiState, count: usize) -> u16 {
    let mine = count > 0 && app.is_processing() && {
        let queued = app.queued_messages().iter();
        let automatic = queued.filter(|text| crate::todo::is_auto_poke_message(text));
        automatic.count() + app.queued_commands().len() < count
    };
    count.min(MAX_WAITING_SHOWN) as u16 + u16::from(mine)
}

fn format_stream_tokens(tokens: u64) -> String {
    if tokens >= 1_000_000 {
        format!("{:.1}M", tokens as f64 / 1_000_000.0)
    } else if tokens >= 1_000 {
        format!("{:.0}k", tokens as f64 / 1_000.0)
    } else {
        tokens.to_string()
    }
}

fn occasional_session_history_warning(
    total_tokens: u64,
    compaction_count: usize,
    context_limit: Option<usize>,
    width: usize,
    elapsed_secs: u64,
) -> Option<String> {
    let context_limit = context_limit.and_then(|limit| u64::try_from(limit).ok());
    let token_threshold = context_limit.unwrap_or(250_000).max(1);

    if total_tokens < token_threshold || width < 64 {
        return None;
    }

    // This is not current context usage, so keep it an occasional nudge rather
    // than a persistent warning. The first reminder is never shown before the
    // session has processed a full model context window, then it reappears at
    // context-window-sized token intervals as the session grows. Keep the
    // existing time gate as a short visibility window within each interval.
    let token_interval = token_threshold;
    let token_window = (token_interval / 20).clamp(10_000, 100_000);
    if (total_tokens - token_threshold) % token_interval >= token_window {
        return None;
    }
    if elapsed_secs % 300 >= 10 {
        return None;
    }

    let tokens = format_stream_tokens(total_tokens);
    let compactions = if compaction_count > 0 {
        format!(
            " and {compaction_count} compact{}",
            if compaction_count == 1 { "" } else { "s" }
        )
    } else {
        String::new()
    };

    Some(format!(
        "Session history: {tokens} tokens processed{compactions}; /clear starts fresh context"
    ))
}

fn connection_phase_label(phase: &ConnectionPhase) -> String {
    match phase {
        ConnectionPhase::Authenticating => "refreshing auth".to_string(),
        ConnectionPhase::Connecting => "connecting".to_string(),
        ConnectionPhase::SendingRequest => "sending context".to_string(),
        ConnectionPhase::WaitingForResponse => "waiting for response".to_string(),
        ConnectionPhase::Streaming => "streaming".to_string(),
        ConnectionPhase::Retrying { attempt, max } => format!("retrying {}/{}", attempt, max),
    }
}

fn display_connection_type(connection_type: &str) -> String {
    match connection_type.trim() {
        "https/sse" => "https".to_string(),
        "websocket/persistent-fresh" => "websocket".to_string(),
        "websocket/persistent-reuse" => "existing websocket".to_string(),
        other => other.to_string(),
    }
}

fn normalize_status_detail(detail: &str) -> Option<String> {
    let trimmed = detail.trim();
    if trimmed.is_empty() {
        return None;
    }

    Some(
        match trimmed {
            "fresh websocket" => "opening websocket",
            "reusing websocket" => "using existing websocket",
            "websocket healthcheck" => "verifying websocket",
            "https fallback" => "using https fallback",
            other => other,
        }
        .to_string(),
    )
}

fn transport_label_overlaps(left: &str, right: &str) -> bool {
    let left = left.trim().to_ascii_lowercase();
    let right = right.trim().to_ascii_lowercase();
    !left.is_empty()
        && !right.is_empty()
        && (left == right || left.contains(&right) || right.contains(&left))
}

fn collect_transport_context_labels(
    detail: Option<String>,
    connection: Option<String>,
    upstream: Option<String>,
) -> Vec<String> {
    let mut labels = Vec::new();

    if let Some(detail) = detail.filter(|detail| !detail.trim().is_empty()) {
        labels.push(detail);
    }

    if let Some(connection) = connection.filter(|conn| !conn.trim().is_empty()) {
        let overlaps_existing = labels
            .iter()
            .any(|existing| transport_label_overlaps(existing, &connection));
        if !overlaps_existing {
            labels.push(connection);
        }
    }

    if let Some(upstream) = upstream
        .map(|upstream| upstream.trim().to_string())
        .filter(|upstream| !upstream.is_empty())
    {
        labels.push(format!("via {}", upstream));
    }

    labels
}

fn streaming_liveness_label(
    time_str: String,
    stale_secs: Option<f32>,
    stream_message_ended: bool,
) -> String {
    if stream_message_ended {
        return time_str;
    }
    match stale_secs {
        Some(s) if s > 10.0 => format!("(stalled {:.0}s) · {}", s, time_str),
        Some(s) if s > 2.0 => format!("(no tokens {:.0}s) · {}", s, time_str),
        _ => time_str,
    }
}

fn batch_progress_state(
    batch_prog: Option<crate::bus::BatchProgress>,
    initial_total: Option<usize>,
) -> (usize, usize, Option<String>) {
    match batch_prog {
        Some(progress) => (progress.completed, progress.total, progress.last_completed),
        None => (0, initial_total.unwrap_or(0), None),
    }
}

fn batch_running_summary(batch_prog: &crate::bus::BatchProgress) -> Option<String> {
    summarize_batch_running_tools_compact(&batch_prog.running)
}

fn append_batch_progress_spans(
    spans: &mut Vec<Span<'static>>,
    anim_color: Color,
    batch_prog: Option<crate::bus::BatchProgress>,
    initial_total: Option<usize>,
) {
    let running_summary = batch_prog.as_ref().and_then(batch_running_summary);
    let (completed, total, last_completed) = batch_progress_state(batch_prog, initial_total);

    if total > 0 {
        spans.push(Span::styled(
            format!(" · {}/{} done", completed, total),
            Style::default().fg(anim_color).bold(),
        ));
    }

    if let Some(running) = running_summary {
        spans.push(Span::styled(
            format!(" · running: {}", running),
            Style::default().fg(dim_color()),
        ));
    }

    if let Some(tool_name) = last_completed.filter(|_| completed < total) {
        spans.push(Span::styled(
            format!(" · last done: {}", tool_name),
            Style::default().fg(dim_color()),
        ));
    }
}

/// Shared by the open session status line and its lightweight todo-lane observer.
/// No provider or worker state is inferred here: absent telemetry stays absent.
pub(super) fn live_processing_status_line(
    status: &crate::protocol::SwarmLiveStatus,
    stale_secs: Option<f32>,
    spinner: &'static str,
) -> Line<'static> {
    let single_line = |text: &str| text.split_whitespace().collect::<Vec<_>>().join(" ");
    let elapsed = format_elapsed(status.elapsed_ms as f32 / 1000.0);
    let transport = collect_transport_context_labels(
        status
            .status_detail
            .as_deref()
            .and_then(normalize_status_detail),
        status
            .connection_type
            .as_deref()
            .map(display_connection_type),
        None,
    );
    let tokens = match (status.input_tokens, status.output_tokens) {
        (None, None) => None,
        (input, output) => Some(format!(
            "↑{} ↓{}",
            input
                .map(format_stream_tokens)
                .unwrap_or_else(|| "?".into()),
            output
                .map(format_stream_tokens)
                .unwrap_or_else(|| "?".into())
        )),
    };
    let mut spans = match status.phase.as_str() {
        "running" => {
            let mut spans = vec![
                Span::styled(spinner, Style::default().fg(ai_color())),
                Span::styled(
                    format!(" working… {elapsed}"),
                    Style::default().fg(dim_color()),
                ),
            ];
            if let Some(activity) = &status.tool_intent {
                spans.push(Span::styled(
                    format!(" · {}", single_line(activity)),
                    Style::default().fg(ai_color()),
                ));
            }
            spans
        }
        "running_tool" => running_tool_header_spans(
            spinner,
            &single_line(status.tool_name.as_deref().unwrap_or("tool")),
            status.tool_intent.as_deref().map(single_line).as_deref(),
            ai_color(),
        ),
        "streaming" => {
            let mut label =
                streaming_liveness_label(elapsed.clone(), stale_secs, status.stream_message_ended);
            if let Some(tps) = status.output_tps_milli {
                label.push_str(&format!(" · {:.1} tps", tps as f64 / 1000.0));
            }
            streaming_status_spans(spinner, label, status.stream_message_ended, false, "")
        }
        "sending" | "thinking" | "connecting" => {
            let label = if status.phase == "connecting" {
                match status.connection_phase.as_deref().unwrap_or("connecting") {
                    "authenticating" => "refreshing auth",
                    "sending_request" => "sending context",
                    "waiting_for_response" => "waiting for response",
                    phase => phase,
                }
            } else {
                status.phase.as_str()
            };
            vec![
                Span::styled(spinner, Style::default().fg(ai_color())),
                Span::styled(
                    format!(" {}… {elapsed}", single_line(label)),
                    Style::default().fg(dim_color()),
                ),
            ]
        }
        _ => {
            let reason = status
                .stop_reason
                .as_deref()
                .or(status.status_detail.as_deref())
                .unwrap_or(match status.phase.as_str() {
                    "completed" | "done" => "completed",
                    "failed" | "crashed" => "failed",
                    "stopped" => "stopped",
                    "cancelled" => "cancelled",
                    "waiting" => "waiting",
                    "blocked" => "blocked",
                    "waiting_network" => "network disconnected, waiting to retry",
                    "ready" => "ready",
                    "queued" => "queued",
                    _ => "idle",
                });
            let glyph = match status.phase.as_str() {
                "completed" | "done" => "✓",
                "failed" | "crashed" => "✗",
                "waiting" => "◷",
                "blocked" => "⊘",
                _ => "◼",
            };
            return Line::from(vec![Span::styled(
                format!("{glyph} {} · {elapsed}", single_line(reason)),
                Style::default().fg(rgb(225, 165, 90)),
            )]);
        }
    };
    if let Some(tokens) = tokens {
        spans.push(Span::styled(
            format!(" · {tokens}"),
            Style::default().fg(dim_color()),
        ));
    }
    for label in transport {
        spans.push(Span::styled(
            format!(" · {}", single_line(&label)),
            Style::default().fg(dim_color()),
        ));
    }
    if status.phase == "running_tool" {
        spans.push(Span::styled(
            format!(" · {elapsed}"),
            Style::default().fg(dim_color()),
        ));
    }
    Line::from(spans)
}

fn live_status_snapshot(app: &dyn TuiState, elapsed: f32) -> crate::protocol::SwarmLiveStatus {
    let (input, output) = app.streaming_tokens();
    crate::protocol::SwarmLiveStatus {
        elapsed_ms: (elapsed * 1000.0) as u64,
        input_tokens: Some(input),
        output_tokens: Some(output),
        output_tps_milli: app.output_tps().map(|tps| (tps * 1000.0) as u64),
        connection_type: app.connection_type(),
        status_detail: app.status_detail(),
        stream_message_ended: app.stream_message_ended(),
        ..Default::default()
    }
}

pub(crate) fn turn_footer_metrics(
    stats: crate::tui::TurnFooterSnapshot,
    so_far: bool,
) -> Option<String> {
    let mut fields = turn_metric_fields(stats);
    fields.extend(
        stats
            .credits
            .map(|credits| rayucode_session_types::rayu_credits_label(credits, so_far)),
    );
    (!fields.is_empty()).then(|| fields.join(" · "))
}

pub(crate) fn turn_cache_metrics(
    read: Option<u64>,
    write: Option<u64>,
) -> impl Iterator<Item = String> {
    [
        read.filter(|count| *count > 0)
            .map(|n| format!("cache read {}", format_stream_tokens(n))),
        write
            .filter(|count| *count > 0)
            .map(|n| format!("cache write {}", format_stream_tokens(n))),
    ]
    .into_iter()
    .flatten()
}

fn turn_metric_fields(stats: crate::tui::TurnFooterSnapshot) -> Vec<String> {
    let mut fields = Vec::new();
    fields.extend(
        stats
            .elapsed
            .map(|elapsed| crate::message::Message::format_duration(elapsed.as_millis() as u64)),
    );
    fields.extend(stats.output_tps.map(|tps| format!("{tps:.1} tps")));
    let tokens = [
        stats
            .input_tokens
            .map(|n| format!("↑{}", format_stream_tokens(n))),
        stats
            .output_tokens
            .map(|n| format!("↓{}", format_stream_tokens(n))),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>();
    if !tokens.is_empty() {
        fields.push(tokens.join(" "));
    }
    fields
}

fn turn_footer_line(
    app: &dyn TuiState,
    stats: crate::tui::TurnFooterSnapshot,
    width: usize,
    pending_count: usize,
) -> Line<'static> {
    use crate::tui::TurnFooterOutcome::*;
    use unicode_width::UnicodeWidthStr;

    const VERBS: [(&str, &str); 5] = [
        ("brewing", "brewed"),
        ("building", "built"),
        ("working", "worked"),
        ("crunching", "crunched"),
        ("crafting", "crafted"),
    ];
    let (present, past) = VERBS[stats.verb % VERBS.len()];
    // Same clock as the one-cell fast path (`status_spinner_only_symbol`): the
    // turn's own elapsed time. Using the app-lifetime clock here made every
    // full frame jump the glyph to a different phase than the patched frames.
    let spinner = super::activity_indicator(
        app.elapsed()
            .map(|elapsed| elapsed.as_secs_f32())
            .unwrap_or(0.0),
        12.5,
    );
    let (glyph, phrase, short, color) = match stats.outcome {
        Running => {
            let (activity, color) = if app.rate_limit_remaining().is_some()
                || matches!(app.status(), ProcessingStatus::WaitingForNetwork { .. })
            {
                ("waiting", rgb(255, 193, 7))
            } else if matches!(
                app.status(),
                ProcessingStatus::Connecting(crate::message::ConnectionPhase::Retrying { .. })
            ) {
                ("retrying", rgb(255, 193, 7))
            } else {
                (present, ai_color())
            };
            // Waits tick once a second; an animated glyph would jump to a
            // random frame each repaint, so show a static clock instead.
            let glyph = if activity == "waiting" || activity == "retrying" {
                "◷"
            } else {
                spinner
            };
            (glyph, format!("Rayu’s {activity}…"), "Ra", color)
        }
        Completed => (
            "✓",
            format!("Rayu {past}"),
            "Ra",
            rayucode_tui_style::theme::success_color(),
        ),
        Interrupted => ("◼", "Rayu interrupted".into(), "Ra stop", rgb(225, 165, 90)),
        LimitReached => (
            "◷",
            "Usage limit reached".into(),
            "Ra limit",
            rgb(255, 193, 7),
        ),
        Failed => (
            "✗",
            "Rayu failed".into(),
            "Ra fail",
            rayucode_tui_style::theme::error_color(),
        ),
    };
    let prefix = format!("{glyph} {phrase}");
    let mut full = turn_footer_metrics(stats, stats.outcome == Running)
        .map_or(prefix.clone(), |metrics| format!("{prefix} · {metrics}"));
    let mut context = Vec::new();
    if width >= 50 && stats.outcome == Running {
        if let Some(remaining) = app.rate_limit_remaining() {
            context.push(format!("retry in {}s", remaining.as_secs()));
        } else if let ProcessingStatus::RunningTool(name) = app.status() {
            context.push(format!("running {name}"));
        }
        if pending_count > 0 {
            context.push(format!("+{pending_count} queued"));
        }
    }
    if width >= 50 {
        let running = app
            .background_task_rows()
            .iter()
            .filter(|task| task.status == crate::tui::BackgroundTaskRowStatus::Running)
            .count();
        if running > 0 {
            context.push(format!("{running} background"));
        }
    }
    if full.width() <= width {
        for label in context {
            if full.width() + 3 + label.width() <= width {
                full.push_str(" · ");
                full.push_str(&label);
            }
        }
    } else {
        let elapsed = stats
            .elapsed
            .map(|elapsed| crate::message::Message::format_duration(elapsed.as_millis() as u64));
        let credits = stats.credits.map(|credits| {
            format!(
                "{} cr",
                rayucode_session_types::format_rayu_credits(credits)
            )
        });
        let mut abbreviated = format!("{glyph} {short}");
        for value in elapsed.into_iter().chain(credits) {
            if abbreviated.width() + 1 + value.width() <= width {
                abbreviated.push(' ');
                abbreviated.push_str(&value);
            }
        }
        for token in [
            stats
                .output_tokens
                .map(|n| format!("↓{}", format_stream_tokens(n))),
            stats
                .input_tokens
                .map(|n| format!("↑{}", format_stream_tokens(n))),
        ]
        .into_iter()
        .flatten()
        {
            if abbreviated.width() + 1 + token.width() <= width {
                abbreviated.push(' ');
                abbreviated.push_str(&token);
            }
        }
        full = abbreviated;
    }
    super::truncate_line_with_ellipsis_to_width(
        &Line::styled(full, Style::default().fg(color)),
        width,
    )
}

pub(super) fn draw_status(frame: &mut Frame, app: &dyn TuiState, area: Rect, pending_count: usize) {
    if area.is_empty() {
        return;
    }
    if app.question_active() {
        let prompt_label = if app.permission_prompt_active() {
            "Waiting for permission approval"
        } else {
            "Waiting for your answer"
        };
        let line = Line::styled(prompt_label, Style::default().fg(accent_color()));
        frame.render_widget(
            Paragraph::new(super::truncate_line_with_ellipsis_to_width(
                &line,
                area.width.into(),
            )),
            area,
        );
        return;
    }
    let build_progress = crate::build::read_build_progress();
    if build_progress.is_none()
        && let Some(stats) = app.turn_footer()
    {
        let line = turn_footer_line(app, stats, area.width as usize, pending_count);
        frame.render_widget(Paragraph::new(line), area);
        return;
    }
    let elapsed = app.elapsed().map(|d| d.as_secs_f32()).unwrap_or(0.0);
    let stale_secs = app.time_since_activity().map(|d| d.as_secs_f32());
    let (cache_read, cache_creation) = app.streaming_cache_tokens();
    let user_turn_count = app.display_user_message_count();
    let (streaming_input_tokens, _) = app.streaming_tokens();
    let provider_name = app.provider_name();
    let upstream_provider = app.upstream_provider();
    let cache_ttl = app.cache_ttl_status();
    let kv_cache_problem = detect_kv_cache_problem(
        &provider_name,
        upstream_provider.as_deref(),
        user_turn_count,
        streaming_input_tokens,
        cache_read,
        cache_creation,
        cache_ttl.as_ref(),
    );

    let queued_suffix = if pending_count > 0 {
        format!(" · +{} queued", pending_count)
    } else {
        String::new()
    };

    let has_build_progress = build_progress.is_some();
    let line = if let Some(build_progress) = build_progress {
        let spinner = super::activity_indicator(elapsed, 12.5);
        Line::from(vec![
            Span::styled(spinner, Style::default().fg(rgb(255, 193, 7))),
            Span::styled(
                format!(" {}", build_progress),
                Style::default().fg(rgb(255, 193, 7)),
            ),
        ])
    } else if let Some(remaining) = app.rate_limit_remaining() {
        let secs = remaining.as_secs();
        let spinner = super::activity_indicator(elapsed, 4.0);
        let time_str = if secs >= 3600 {
            let hours = secs / 3600;
            let mins = (secs % 3600) / 60;
            format!("{}h {}m", hours, mins)
        } else if secs >= 60 {
            let mins = secs / 60;
            let s = secs % 60;
            format!("{}m {}s", mins, s)
        } else {
            format!("{}s", secs)
        };
        Line::from(vec![
            Span::styled(spinner, Style::default().fg(rgb(255, 193, 7))),
            Span::styled(
                format!(
                    " Rate limited. Auto-retry in {}...{}",
                    time_str, queued_suffix
                ),
                Style::default().fg(rgb(255, 193, 7)),
            ),
        ])
    } else if app.is_processing() {
        let spinner = super::activity_indicator(elapsed, 12.5);

        match app.status() {
            ProcessingStatus::Idle => Line::from(""),
            ProcessingStatus::Sending => {
                let mut snapshot = live_status_snapshot(app, elapsed);
                snapshot.phase = "sending".into();
                let mut spans = live_processing_status_line(&snapshot, stale_secs, spinner).spans;
                push_queued_suffix(&mut spans, &queued_suffix);
                Line::from(spans)
            }
            ProcessingStatus::Connecting(ref phase) => {
                let mut snapshot = live_status_snapshot(app, elapsed);
                snapshot.phase = "connecting".into();
                snapshot.connection_phase = Some(connection_phase_label(phase));
                // "Suspiciously long" is measured per connection attempt, not
                // across the whole turn, so later round-trips don't immediately
                // render yellow just because the turn has been running a while.
                let phase_elapsed = app
                    .connection_phase_elapsed()
                    .map_or(elapsed, |d| d.as_secs_f32());
                let label_color = match phase {
                    crate::message::ConnectionPhase::Retrying { .. } => rgb(255, 193, 7),
                    crate::message::ConnectionPhase::Authenticating if phase_elapsed > 10.0 => {
                        rgb(255, 193, 7)
                    }
                    crate::message::ConnectionPhase::Connecting if phase_elapsed > 10.0 => {
                        rgb(255, 193, 7)
                    }
                    crate::message::ConnectionPhase::SendingRequest if phase_elapsed > 10.0 => {
                        rgb(255, 193, 7)
                    }
                    _ => dim_color(),
                };
                let mut spans = live_processing_status_line(&snapshot, stale_secs, spinner).spans;
                if let Some(label) = spans.get_mut(1) {
                    label.style = label.style.fg(label_color);
                }
                push_queued_suffix(&mut spans, &queued_suffix);
                Line::from(spans)
            }
            ProcessingStatus::Thinking(_start) => {
                let mut snapshot = live_status_snapshot(app, elapsed);
                snapshot.phase = "thinking".into();
                let mut spans = live_processing_status_line(&snapshot, stale_secs, spinner).spans;
                push_queued_suffix(&mut spans, &queued_suffix);
                Line::from(spans)
            }
            ProcessingStatus::Streaming => {
                let mut snapshot = live_status_snapshot(app, elapsed);
                snapshot.phase = "streaming".into();
                let mut spans = live_processing_status_line(&snapshot, stale_secs, spinner).spans;
                if let Some(upstream) = app.upstream_provider() {
                    spans.push(Span::styled(
                        format!(" · via {upstream}"),
                        Style::default().fg(dim_color()),
                    ));
                }
                if let Some(problem) = kv_cache_problem {
                    let miss_tokens = problem.affected_tokens.unwrap_or(0);
                    let miss_str = if miss_tokens >= 1000 {
                        format!("{}k", miss_tokens / 1000)
                    } else if miss_tokens > 0 {
                        format!("{}", miss_tokens)
                    } else {
                        "kv".to_string()
                    };
                    spans.insert(
                        1,
                        Span::styled(
                            format!(" ⚠ {miss_str} cache miss ·"),
                            Style::default().fg(rgb(255, 193, 7)),
                        ),
                    );
                }
                push_queued_suffix(&mut spans, &queued_suffix);
                Line::from(spans)
            }
            ProcessingStatus::WaitingForNetwork { listener } => {
                let mut spans = vec![
                    Span::styled("↻ ", Style::default().fg(rgb(255, 193, 7))),
                    Span::styled(
                        format!(
                            "network disconnected, waiting to retry · {} · {}",
                            listener,
                            format_elapsed(elapsed)
                        ),
                        Style::default().fg(rgb(255, 193, 7)),
                    ),
                ];
                push_queued_suffix(&mut spans, &queued_suffix);
                Line::from(spans)
            }
            ProcessingStatus::RunningTool(ref name) => {
                let anim_color = ai_color();
                let batch_prog = app.batch_progress();
                let is_batch = name == "batch";
                // For batch: compute initial total from the streaming tool call input
                let batch_total_initial = if is_batch {
                    app.streaming_tool_calls()
                        .last()
                        .and_then(|tc| tc.input.get("tool_calls"))
                        .and_then(|v| v.as_array())
                        .map(|a| a.len())
                } else {
                    None
                };
                let tool_detail = if is_batch {
                    None // batch always uses progress display
                } else {
                    app.streaming_tool_calls()
                        .last()
                        .map(|tool| {
                            if super::tools_ui::is_shell_tool(tool) {
                                tool.intent.clone().unwrap_or_default()
                            } else {
                                get_tool_activity_detail(tool)
                            }
                        })
                        .filter(|s| !s.is_empty())
                };
                let experimental_notice = app.active_experimental_feature_notice();
                let subagent = app.subagent_status();

                let mut snapshot = live_status_snapshot(app, elapsed);
                snapshot.phase = "running_tool".into();
                snapshot.tool_name = Some(name.clone());
                snapshot.tool_intent = tool_detail;
                let mut spans = live_processing_status_line(&snapshot, stale_secs, spinner).spans;

                // For batch tool: show "completed/total · last_tool" progress
                if is_batch {
                    append_batch_progress_spans(
                        &mut spans,
                        anim_color,
                        batch_prog,
                        batch_total_initial,
                    );
                }

                if let Some(notice) = experimental_notice {
                    spans.push(Span::styled(
                        format!(" · ⚠ {}", notice),
                        Style::default().fg(rgb(255, 193, 7)).bold(),
                    ));
                }

                if let Some(status) = subagent {
                    spans.push(Span::styled(
                        format!(" ({})", status),
                        Style::default().fg(dim_color()),
                    ));
                }
                if let Some(label) = app
                    .upstream_provider()
                    .map(|provider| format!("via {provider}"))
                {
                    spans.push(Span::styled(
                        format!(" · {}", label),
                        Style::default().fg(dim_color()),
                    ));
                }

                if let Some(problem) = kv_cache_problem {
                    let miss_tokens = problem.affected_tokens.unwrap_or(0);
                    let miss_str = if miss_tokens >= 1000 {
                        format!("{}k", miss_tokens / 1000)
                    } else if miss_tokens > 0 {
                        format!("{}", miss_tokens)
                    } else {
                        "kv".to_string()
                    };
                    spans.push(Span::styled(
                        format!(" · ⚠ {} cache miss", miss_str),
                        Style::default().fg(rgb(255, 193, 7)),
                    ));
                }

                spans.push(Span::styled(
                    format!(" · {} bg", rayucode_tui_core::keybind::alt_chord("B")),
                    Style::default().fg(rgb(100, 100, 100)),
                ));

                push_queued_suffix(&mut spans, &queued_suffix);
                Line::from(spans)
            }
        }
    } else if let Some((total_in, total_out)) = app.total_session_tokens() {
        let total = total_in + total_out;
        if let Some(warning) = occasional_session_history_warning(
            total,
            app.session_compaction_count(),
            app.context_limit(),
            area.width as usize,
            app.animation_elapsed() as u64,
        ) {
            let severe_token_threshold = app
                .context_limit()
                .and_then(|limit| u64::try_from(limit).ok())
                .map(|limit| limit.saturating_mul(3))
                .unwrap_or(1_000_000);
            let warning_color =
                if total >= severe_token_threshold || app.session_compaction_count() >= 3 {
                    rgb(255, 100, 100)
                } else {
                    rgb(255, 193, 7)
                };
            Line::from(vec![
                Span::styled("⚠ ", Style::default().fg(warning_color)),
                Span::styled(warning, Style::default().fg(warning_color)),
            ])
        } else if let Some(tip) =
            occasional_status_tip(area.width as usize, app.animation_elapsed() as u64)
        {
            Line::from(vec![Span::styled(tip, Style::default().fg(dim_color()))])
        } else {
            Line::from("")
        }
    } else {
        if let Some(tip) =
            occasional_status_tip(area.width as usize, app.animation_elapsed() as u64)
        {
            Line::from(vec![Span::styled(tip, Style::default().fg(dim_color()))])
        } else {
            Line::from("")
        }
    };

    let line = status_with_background_tasks(
        line,
        app.background_task_rows(),
        area.width as usize,
        app.is_processing() || has_build_progress,
    );
    let line = if line.width() == 0 && !app.is_processing() && !has_build_progress {
        Line::styled(
            "Rayu ready enjoy your coding bro",
            Style::default().fg(dim_color()),
        )
    } else {
        line
    };

    crate::memory::check_staleness();

    if app.centered_mode() {
        frame.render_widget(Paragraph::new(line.alignment(Alignment::Center)), area);
        return;
    }
    frame.render_widget(Paragraph::new(line), area);
}

/// Background launches finish their tool call immediately, but the work and
/// its intent must remain visible while the agent moves on to another tool.
fn status_with_background_tasks(
    foreground: Line<'static>,
    tasks: &[crate::tui::BackgroundTaskRow],
    width: usize,
    processing: bool,
) -> Line<'static> {
    use crate::tui::BackgroundTaskRowStatus;
    use rayucode_tui_render::truncate_line_with_ellipsis_to_width as fit;

    let running: Vec<_> = tasks
        .iter()
        .filter(|task| task.status == BackgroundTaskRowStatus::Running)
        .collect();
    if running.is_empty() {
        return fit(&foreground, width);
    }
    let labels = running
        .iter()
        .map(|task| task.label.split_whitespace().collect::<Vec<_>>().join(" "))
        .collect::<Vec<_>>()
        .join(" · ");
    let background = Line::from(Span::styled(
        format!("bg {}: {}", running.len(), labels),
        Style::default().fg(ai_color()),
    ));
    // Idle tips must not displace actual work. While processing, reserve space
    // for both activities rather than letting a long foreground intent hide bg.
    if !processing || foreground.width() == 0 || width < 24 {
        return fit(&background, width);
    }
    let background_width = background.width().min(width / 2);
    let mut line = fit(&foreground, width.saturating_sub(background_width + 3));
    line.spans
        .push(Span::styled(" · ", Style::default().fg(dim_color())));
    line.spans.extend(fit(&background, background_width).spans);
    line
}

fn running_tool_header_spans(
    spinner: &'static str,
    name: &str,
    detail: Option<&str>,
    anim_color: Color,
) -> Vec<Span<'static>> {
    let mut spans = vec![
        Span::styled(spinner, Style::default().fg(anim_color)),
        Span::styled(
            format!(" running {}", name),
            Style::default().fg(dim_color()),
        ),
    ];
    if let Some(detail) = detail {
        spans.push(Span::styled(
            format!(" · {}", detail),
            Style::default().fg(anim_color).bold(),
        ));
    }
    spans
}

/// Append the "+N queued" suffix span (in the queued accent color) when there
/// are queued follow-up messages. Centralizes the repeated check/styling shared
/// by every processing-status branch in `draw_status`.
fn push_queued_suffix(spans: &mut Vec<Span<'static>>, queued_suffix: &str) {
    if !queued_suffix.is_empty() {
        spans.push(Span::styled(
            queued_suffix.to_string(),
            Style::default().fg(queued_color()),
        ));
    }
}

fn streaming_status_spans(
    spinner: &'static str,
    status_text: String,
    _stream_message_ended: bool,
    has_warning: bool,
    queued_suffix: &str,
) -> Vec<Span<'static>> {
    let mut spans = Vec::new();
    spans.push(Span::styled(spinner, Style::default().fg(ai_color())));
    spans.push(Span::styled(
        format!(" {}", status_text),
        Style::default().fg(if has_warning {
            rgb(255, 193, 7)
        } else {
            dim_color()
        }),
    ));
    push_queued_suffix(&mut spans, queued_suffix);
    spans
}

#[cfg(test)]
#[path = "ui_input/status_tests.rs"]
mod tests;

pub(super) fn build_notification_spans(app: &dyn TuiState) -> Vec<Span<'static>> {
    let mut spans: Vec<Span<'static>> = Vec::new();

    let push_sep = |spans: &mut Vec<Span<'static>>| {
        if !spans.is_empty() {
            spans.push(Span::styled(" · ", Style::default().fg(dim_color())));
        }
    };

    if let Some((recording, text)) = app.voice_input_status() {
        let color = if recording {
            rgb(255, 110, 110)
        } else {
            rgb(140, 200, 255)
        };
        spans.push(Span::styled(text, Style::default().fg(color).bold()));
    }

    if let Some(selection) = app.copy_selection_status() {
        let pane_label = selection.pane.label();
        let label = if selection.has_action {
            if selection.selected_lines > 1 {
                format!(
                    "{} selection · {} chars · {} lines · Enter/Y copy · Esc exit",
                    pane_label, selection.selected_chars, selection.selected_lines
                )
            } else {
                format!(
                    "{} selection · {} chars · Enter/Y copy · Esc exit",
                    pane_label, selection.selected_chars
                )
            }
        } else if selection.dragging {
            format!(
                "{} selection · dragging… · Enter/Y copy · Esc exit",
                pane_label
            )
        } else {
            format!("{} selection · drag to copy", pane_label)
        };
        spans.push(Span::styled(label, Style::default().fg(rgb(140, 220, 200))));
    }

    if let Some(flicker_notice) = super::recent_flicker_ui_notice() {
        let copy_badge_ui = app.copy_badge_ui();
        let copy_badge_now = std::time::Instant::now();
        let key = super::FLICKER_NOTICE_COPY_KEY;
        let alt_style = if copy_badge_ui.alt_active {
            Style::default().fg(accent_color()).bold()
        } else {
            Style::default().fg(dim_color())
        };
        let shift_style = if copy_badge_ui.shift_active {
            Style::default().fg(accent_color()).bold()
        } else {
            Style::default().fg(dim_color())
        };
        let key_style = if copy_badge_ui.key_is_active(key, copy_badge_now) {
            Style::default().fg(accent_color()).bold()
        } else {
            Style::default().fg(dim_color())
        };

        push_sep(&mut spans);
        spans.push(Span::styled(
            flicker_notice.summary,
            Style::default().fg(rgb(255, 193, 7)),
        ));
        push_sep(&mut spans);
        spans.push(Span::styled(
            flicker_notice.hint,
            Style::default().fg(rgb(140, 180, 255)),
        ));
        spans.push(Span::raw(" "));
        if let Some(success) = copy_badge_ui.feedback_for_key(key, copy_badge_now) {
            let feedback_style = if success {
                Style::default().fg(ai_color()).bold()
            } else {
                Style::default().fg(Color::Red).bold()
            };
            let feedback_text = if success {
                "✓ Copied! "
            } else {
                "✗ Copy failed "
            };
            spans.push(Span::styled(feedback_text, feedback_style));
        }
        spans.extend(super::viewport::shortcut_badge_spans(
            key,
            alt_style,
            shift_style,
            key_style,
        ));
    }

    if let Some(notice) = app.status_notice() {
        push_sep(&mut spans);
        spans.push(Span::styled(
            normalize_repaint_sensitive_notice_text(&notice),
            Style::default().fg(accent_color()),
        ));
    }

    // Learned-keybinding nudge: distinct bright color + bold so the user reads
    // it as "the system noticed I'm not using a shortcut", not a normal status.
    if let Some(hint) = app.learn_hint() {
        push_sep(&mut spans);
        spans.push(Span::styled(
            normalize_repaint_sensitive_notice_text(&hint),
            Style::default().fg(rgb(214, 122, 255)).bold(),
        ));
    }

    // Inline hotkey feedback: what a rarely-used chord just did, or the nearest
    // binding for an unbound chord. Cool cyan so it reads as informational.
    if let Some(feedback) = app.hotkey_feedback() {
        push_sep(&mut spans);
        spans.push(Span::styled(
            normalize_repaint_sensitive_notice_text(&feedback),
            Style::default().fg(rgb(102, 204, 221)),
        ));
    }

    if !app.is_processing() {
        let info = app.info_widget_data();
        if let Some(hint) = app.openai_reset_hint() {
            push_sep(&mut spans);
            spans.push(Span::styled(hint, Style::default().fg(rgb(255, 193, 7))));
        }
        if let Some(schedule_notice) =
            crate::tui::scheduled_notification_text(info.ambient_info.as_ref())
        {
            push_sep(&mut spans);
            spans.push(Span::styled(
                schedule_notice,
                Style::default().fg(rgb(140, 180, 255)),
            ));
        }

        if let Some(cache_info) = app.cache_ttl_status()
            && cache_info.expiry_notification_active()
        {
            if cache_info.is_cold {
                let tokens_str = cache_info.cached_tokens.map_or_else(String::new, |t| {
                    if t >= 1_000_000 {
                        format!(" ({:.1}M tok)", t as f64 / 1_000_000.0)
                    } else if t >= 1_000 {
                        format!(" ({}K tok)", t / 1000)
                    } else {
                        format!(" ({} tok)", t)
                    }
                });
                push_sep(&mut spans);
                spans.push(Span::styled(
                    format!("🧊 cache cold{}", tokens_str),
                    Style::default().fg(rgb(140, 180, 255)),
                ));
                // Small gray age since the retention window elapsed, e.g. `1h 1m`.
                spans.push(Span::styled(
                    format!(
                        " {}",
                        crate::tui::format_compact_age(cache_info.cold_for_secs)
                    ),
                    Style::default().fg(dim_color()),
                ));
            } else if cache_info.expiring_soon() {
                let tokens_str = cache_info.cached_tokens.map_or_else(String::new, |t| {
                    if t >= 1_000 {
                        format!(" {}K", t / 1000)
                    } else {
                        format!(" {}", t)
                    }
                });
                // Above a minute, a raw seconds count is hard to read at a
                // glance; show minutes granularity instead.
                let remaining = cache_info.remaining_secs;
                let time_str = if remaining > 60 {
                    format!("{}m", remaining.div_ceil(60))
                } else {
                    format!("{}s", remaining)
                };
                push_sep(&mut spans);
                spans.push(Span::styled(
                    format!("⏳ cache {}{}", time_str, tokens_str),
                    Style::default().fg(rgb(255, 193, 7)),
                ));
            }
        }
    }

    if app.has_stashed_input() {
        push_sep(&mut spans);
        spans.push(Span::styled(
            "📋 stash",
            Style::default().fg(rgb(255, 193, 7)),
        ));
    }

    spans
}

pub(crate) fn openai_reset_status_hint(
    auth_method: super::info_widget::AuthMethod,
    usage: &crate::usage::OpenAIUsageData,
    account_label: Option<&str>,
) -> Option<String> {
    if auth_method != super::info_widget::AuthMethod::OpenAIOAuth
        || !usage.banked_reset_available_for_account(account_label)
    {
        return None;
    }
    let credits = usage.openai_reset_credits.as_ref()?;
    let count = credits.available_count;
    let noun = if count == 1 { "reset" } else { "resets" };
    let mut expiries = Vec::new();
    for expiry in credits
        .available_expirations
        .iter()
        .take(count.try_into().unwrap_or(usize::MAX))
    {
        if let Some(expiry) = expiry
            .as_deref()
            .and_then(|expiry| chrono::DateTime::parse_from_rfc3339(expiry).ok())
        {
            expiries.push(expiry);
        }
    }
    let detail = expiries.into_iter().min().map_or_else(
        || "expiry unknown".to_string(),
        |expiry| {
            format!(
                "expires in {}",
                crate::usage::format_reset_time(&expiry.to_rfc3339())
            )
        },
    );
    Some(format!("{count} {noun} available · {detail} · /reset"))
}

fn notification_lines(app: &dyn TuiState, width: u16) -> Vec<Line<'static>> {
    let spans = build_notification_spans(app);
    if spans.is_empty() || width == 0 {
        return Vec::new();
    }
    let line = Line::from(spans);
    // Notifications must never occupy a second row on narrow terminals.
    let lines = vec![line];
    lines
        .into_iter()
        .map(|line| {
            if app.centered_mode() {
                line.alignment(Alignment::Center)
            } else {
                line
            }
        })
        .collect()
}

pub(super) fn notification_height(app: &dyn TuiState, width: u16) -> u16 {
    if app.openai_reset_hint().is_some() {
        notification_lines(app, width)
            .len()
            .try_into()
            .unwrap_or(u16::MAX)
    } else {
        u16::from(app.has_notification())
    }
}

pub(super) fn draw_notification(frame: &mut Frame, app: &dyn TuiState, area: Rect) {
    frame.render_widget(Paragraph::new(notification_lines(app, area.width)), area);
}

fn pop_message_tone_color(tone: &str) -> Color {
    match tone {
        "warning" => rayucode_tui_style::theme::warning_color(),
        "danger" => rayucode_tui_style::theme::error_color(),
        _ => rayucode_tui_style::theme::brand_color(),
    }
}

/// Strip light Markdown syntax into clean single-space plain paragraphs for the
/// compact inline CLI callout (full details remain readable in `/notifications`).
pub(crate) fn strip_pop_message_markdown(body: &str) -> Vec<String> {
    let mut paragraphs = Vec::new();
    let mut in_code_fence = false;
    for raw_line in body.lines() {
        let trimmed = raw_line.trim();
        if trimmed.starts_with("```") {
            in_code_fence = !in_code_fence;
            continue;
        }
        if trimmed.is_empty() {
            continue;
        }
        let cleaned = if in_code_fence {
            trimmed.to_string()
        } else {
            let line = trimmed
                .trim_start_matches('#')
                .trim_start()
                .trim_start_matches('>')
                .trim_start();
            let (bullet_prefix, rest) = if let Some(after) = line
                .strip_prefix("- ")
                .or_else(|| line.strip_prefix("* "))
                .or_else(|| line.strip_prefix("+ "))
            {
                ("• ", after)
            } else {
                ("", line)
            };
            let stripped = strip_inline_markdown_tokens(rest);
            if stripped.is_empty() {
                String::new()
            } else if bullet_prefix.is_empty() {
                stripped
            } else {
                format!("{bullet_prefix}{stripped}")
            }
        };
        if !cleaned.is_empty() {
            paragraphs.push(cleaned);
        }
    }
    paragraphs
}

fn strip_inline_markdown_tokens(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let chars: Vec<char> = input.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        // Skip markdown images ![alt](url) -> alt
        if chars[i] == '!'
            && i + 1 < chars.len()
            && chars[i + 1] == '['
            && let Some((label, next_i)) = parse_md_link(&chars, i + 1)
        {
            out.push_str(&label);
            i = next_i;
            continue;
        }
        // Convert markdown links [label](url) -> label
        if chars[i] == '['
            && let Some((label, next_i)) = parse_md_link(&chars, i)
        {
            out.push_str(&label);
            i = next_i;
            continue;
        }
        // Strip formatting delimiters **, ~~, *, `
        if chars[i] == '*' || chars[i] == '`' || chars[i] == '~' {
            i += 1;
            continue;
        }
        out.push(chars[i]);
        i += 1;
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn parse_md_link(chars: &[char], open_bracket: usize) -> Option<(String, usize)> {
    let mut j = open_bracket + 1;
    while j < chars.len() && chars[j] != ']' {
        j += 1;
    }
    if j + 1 >= chars.len() || chars[j + 1] != '(' {
        return None;
    }
    let label: String = chars[open_bracket + 1..j].iter().collect();
    let mut k = j + 2;
    while k < chars.len() && chars[k] != ')' {
        k += 1;
    }
    if k >= chars.len() {
        return None;
    }
    Some((label, k + 1))
}

fn wrap_plain_text(text: &str, max_width: usize) -> Vec<String> {
    use unicode_width::UnicodeWidthStr;
    if max_width == 0 {
        return Vec::new();
    }
    let mut lines = Vec::new();
    let mut current = String::new();
    let mut current_w = 0usize;

    for word in text.split_whitespace() {
        let word_w = word.width();
        if current.is_empty() {
            if word_w <= max_width {
                current.push_str(word);
                current_w = word_w;
            } else {
                // Hard-split oversized tokens (e.g. long URLs) cleanly by display width.
                let mut chunk = String::new();
                let mut chunk_w = 0usize;
                for ch in word.chars() {
                    let ch_w = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
                    if chunk_w + ch_w > max_width && !chunk.is_empty() {
                        lines.push(std::mem::take(&mut chunk));
                        chunk_w = 0;
                    }
                    chunk.push(ch);
                    chunk_w += ch_w;
                }
                if !chunk.is_empty() {
                    current = chunk;
                    current_w = chunk_w;
                }
            }
        } else if current_w + 1 + word_w <= max_width {
            current.push(' ');
            current.push_str(word);
            current_w += 1 + word_w;
        } else {
            lines.push(std::mem::take(&mut current));
            current.push_str(word);
            current_w = word_w;
            if current_w > max_width {
                let overflow = std::mem::take(&mut current);
                current_w = 0;
                for piece in wrap_plain_text(&overflow, max_width) {
                    if !current.is_empty() {
                        lines.push(std::mem::take(&mut current));
                    }
                    current_w = piece.width();
                    current = piece;
                }
            }
        }
    }
    if !current.is_empty() {
        lines.push(current);
    }
    lines
}

fn pop_message_callout_lines(app: &dyn TuiState, width: u16) -> Vec<Line<'static>> {
    use unicode_width::UnicodeWidthStr;
    let Some(callout) = app.active_pop_message_callout() else {
        return Vec::new();
    };
    if width < 16 {
        return Vec::new();
    }
    let content_width = usize::from(width.saturating_sub(4));
    let bar_style = Style::default().fg(pop_message_tone_color(&callout.message.tone));
    let dim_style = Style::default().fg(dim_color());
    let make_bar = || Span::styled(" ┃ ", bar_style);

    let mut out: Vec<Line<'static>> = Vec::new();

    // Title row (bold primary text + optional queue counter)
    if let Some(title) = callout
        .message
        .title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let counter = if callout.total_unseen > 1 {
            format!("  (1/{})", callout.total_unseen)
        } else {
            String::new()
        };
        let title_budget = content_width.saturating_sub(counter.width());
        let title_line = rayucode_tui_render::truncate_line_with_ellipsis_to_width(
            &Line::from(Span::styled(
                title.to_string(),
                Style::default().add_modifier(Modifier::BOLD),
            )),
            title_budget,
        );
        let mut spans = vec![make_bar()];
        spans.extend(title_line.spans);
        if !counter.is_empty() {
            spans.push(Span::styled(counter, dim_style));
        }
        out.push(Line::from(spans));
    }

    // Body rows (clean wrapped plain text, capped at 4 lines inline)
    const MAX_INLINE_BODY_LINES: usize = 4;
    let mut wrapped_body = Vec::new();
    for paragraph in strip_pop_message_markdown(&callout.message.body) {
        wrapped_body.extend(wrap_plain_text(&paragraph, content_width));
    }
    let truncated = wrapped_body.len() > MAX_INLINE_BODY_LINES;
    for (idx, line_text) in wrapped_body
        .into_iter()
        .take(MAX_INLINE_BODY_LINES)
        .enumerate()
    {
        let rendered = if truncated && idx == MAX_INLINE_BODY_LINES - 1 {
            let ellipsized = if line_text.ends_with('…') {
                line_text
            } else if line_text.width() < content_width {
                format!("{line_text}…")
            } else {
                let target_w = content_width.saturating_sub(1);
                let mut prefix = String::new();
                let mut w = 0usize;
                for ch in line_text.chars() {
                    let cw = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
                    if w + cw > target_w {
                        break;
                    }
                    prefix.push(ch);
                    w += cw;
                }
                format!("{}…", prefix.trim_end())
            };
            Line::from(vec![make_bar(), Span::raw(ellipsized)])
        } else {
            let style = if out.is_empty() && idx == 0 {
                Style::default().add_modifier(Modifier::BOLD)
            } else {
                Style::default()
            };
            Line::from(vec![make_bar(), Span::styled(line_text, style)])
        };
        out.push(rendered);
    }

    // Optional CTA link row
    let has_cta = callout.message.cta_label.is_some() && callout.message.cta_url.is_some();
    if let (Some(label), Some(url)) = (
        callout.message.cta_label.as_deref(),
        callout.message.cta_url.as_deref(),
    ) {
        let cta_line = rayucode_tui_render::truncate_line_with_ellipsis_to_width(
            &Line::from(vec![
                Span::styled(format!("{label}: "), bar_style),
                Span::styled(url.to_string(), dim_style),
            ]),
            content_width,
        );
        let mut spans = vec![make_bar()];
        spans.extend(cta_line.spans);
        out.push(Line::from(spans));
    }

    // Footer dismiss hint
    let hint = if callout.total_unseen > 1 || truncated || has_cta {
        "esc to dismiss · /notifications for all"
    } else {
        "esc to dismiss"
    };
    let hint_line = rayucode_tui_render::truncate_line_with_ellipsis_to_width(
        &Line::from(Span::styled(hint, dim_style)),
        content_width,
    );
    let mut hint_spans = vec![make_bar()];
    hint_spans.extend(hint_line.spans);
    out.push(Line::from(hint_spans));

    out
}

pub(super) fn pop_message_callout_height(app: &dyn TuiState, width: u16) -> u16 {
    pop_message_callout_lines(app, width)
        .len()
        .try_into()
        .unwrap_or(0)
}

pub(super) fn draw_pop_message_callout(frame: &mut Frame, app: &dyn TuiState, area: Rect) {
    if area.height == 0 || area.width == 0 {
        return;
    }
    let lines = pop_message_callout_lines(app, area.width);
    if !lines.is_empty() {
        frame.render_widget(Paragraph::new(lines), area);
    }
}

/// Draw the session status line, pinned directly below the input. Shows the
/// directory, branch, git status, context usage, access method, provider, and
/// model, compacting facts step by step as the terminal narrows.
pub(super) fn draw_overscroll_status(
    frame: &mut Frame,
    app: &dyn TuiState,
    area: Rect,
    model_in_composer: bool,
) {
    if area.height == 0 || area.width == 0 {
        return;
    }
    let data = app.info_widget_data();

    let model = data
        .model
        .clone()
        .filter(|m| !m.is_empty())
        .unwrap_or_else(|| app.provider_model());
    let provider = data
        .provider_name
        .clone()
        .filter(|p| !p.is_empty())
        .unwrap_or_else(|| app.provider_name());
    let facts = OverscrollFacts {
        machine: app.remote_machine(),
        dir: overscroll_directory_transition(
            data.original_working_dir.as_deref(),
            app.working_dir().as_deref(),
        ),
        branch: overscroll_git_branch(&data),
        git: overscroll_git_info(&data).cloned(),
        context: overscroll_context_usage(&data),
        account_remaining: overscroll_account_remaining(&data),
        auth: overscroll_auth_label(data.auth_method),
        provider: (!provider.is_empty() && !overscroll_is_runtime_placeholder(&provider))
            .then(|| overscroll_provider_display(&provider)),
        model: (!model_in_composer && !model.is_empty() && !overscroll_is_placeholder(&model))
            .then(|| session_facts::pretty_model(&model)),
        effort: data
            .reasoning_effort
            .as_deref()
            .and_then(overscroll_short_reasoning)
            .map(str::to_string),
    };

    let mut facts_area = area;
    let centered = app.centered_mode();
    let mode = app.permission_mode();
    let activity_summary = app.project_activity_summary();
    let has_return_session = app.has_session_return_target();
    let activity_focused = app.footer_activity_focused();
    let activity_badge_width: u16 =
        rayucode_tui_render::agent_activity::render_activity_footer_badge_tiers_with_focus(
            &activity_summary,
            has_return_session,
            activity_focused,
            usize::from(area.width),
        )
        .first()
        .map(|spans| {
            spans
                .iter()
                .map(|s| unicode_width::UnicodeWidthStr::width(s.content.as_ref()))
                .sum::<usize>()
                .saturating_add(3)
        })
        .unwrap_or(0) as u16;
    let extra_facts_reserve: u16 = if activity_badge_width > 0 {
        activity_badge_width.saturating_add(if has_return_session { 32 } else { 0 })
    } else {
        0
    };
    let hint = if !app.display_messages().is_empty() {
        crate::tui::keybind::transcript_toggle_key_label().map(|key| format!("{key} details"))
    } else if app.input().is_empty() && !app.is_processing() {
        Some("? for shortcuts".into())
    } else {
        None
    };
    if !centered
        && !app.is_replay()
        && !super::secondary_render_active()
        && app.login_input_hint().is_none()
        && app.inline_ui_state().is_none()
        && (hint.is_some() || mode != crate::protocol::PermissionMode::FullManage)
        && let Some((left_line, left_width)) = footer_left_line(
            mode,
            hint.as_deref(),
            area.width.saturating_sub(extra_facts_reserve),
        )
    {
        frame.render_widget(
            Paragraph::new(left_line),
            Rect::new(area.x, area.y, left_width, 1),
        );
        facts_area.x += left_width + 2;
        facts_area.width = facts_area.width.saturating_sub(left_width + 2);
    }
    let show_centered_mode = centered
        && !app.is_replay()
        && !super::secondary_render_active()
        && app.login_input_hint().is_none()
        && app.inline_ui_state().is_none()
        && (hint.is_some() || mode != crate::protocol::PermissionMode::FullManage);
    let spans = if show_centered_mode {
        let (mode_label, mode_style) = permission_mode_footer_label(mode);
        let dim = Style::default().fg(dim_color());
        let total = usize::from(facts_area.width);
        let min_facts_reserve = usize::from(extra_facts_reserve).saturating_add(27);
        let span_width = |list: &[Span<'_>]| -> usize {
            list.iter()
                .map(|s| unicode_width::UnicodeWidthStr::width(s.content.as_ref()))
                .sum()
        };
        let full_prefix = vec![
            Span::styled(mode_label, mode_style),
            Span::styled(" · Shift+Tab", dim),
        ];
        let short_prefix = vec![Span::styled(mode_label, mode_style)];
        if let Some((mut prefix, pw)) = [full_prefix, short_prefix]
            .into_iter()
            .map(|prefix| {
                let width = span_width(&prefix);
                (prefix, width)
            })
            .find(|(_, pw)| pw + 3 + min_facts_reserve <= total)
        {
            let fitted = overscroll_fit_facts_with_activity(
                &facts,
                &activity_summary,
                has_return_session,
                activity_focused,
                total.saturating_sub(pw + 3),
            );
            if !fitted.is_empty() {
                prefix.push(Span::styled(" · ", dim));
                prefix.extend(fitted);
            }
            prefix
        } else {
            let fitted = overscroll_fit_facts_with_activity(
                &facts,
                &activity_summary,
                has_return_session,
                activity_focused,
                total,
            );
            let facts_width = span_width(&fitted);
            let sep_w = if facts_width > 0 { 3 } else { 0 };
            let short = vec![Span::styled(mode_label, mode_style)];
            if span_width(&short) + sep_w + facts_width <= total {
                let mut out = short;
                if !fitted.is_empty() {
                    out.push(Span::styled(" · ", dim));
                    out.extend(fitted);
                }
                out
            } else {
                fitted
            }
        }
    } else {
        overscroll_fit_facts_with_activity(
            &facts,
            &activity_summary,
            has_return_session,
            activity_focused,
            usize::from(facts_area.width),
        )
    };
    let alignment = if centered {
        Alignment::Center
    } else {
        Alignment::Right
    };
    let line = Line::from(spans).alignment(alignment);
    frame.render_widget(Paragraph::new(line), facts_area);
}

/// Combine session facts with the minimal project activity footer badge within
/// `max_width` display cells without wrapping.
///
/// When there is no active project activity and no return-session target, the
/// badge is empty and this delegates identically to [`overscroll_fit_facts`].
/// When activity or attention (`⚠N`) is present, session facts compact down
/// their ladder first so the badge—and especially `⚠N`—remains visible even on
/// narrow terminals.
fn overscroll_fit_facts_with_activity(
    facts: &OverscrollFacts,
    summary: &impl rayucode_tui_render::swarm_tally::FooterActivity,
    has_return_session: bool,
    activity_focused: bool,
    max_width: usize,
) -> Vec<Span<'static>> {
    use rayucode_tui_render::agent_activity::{
        render_activity_footer_badge_tiers_with_focus, render_activity_footer_badge_with_focus,
    };
    use unicode_width::UnicodeWidthStr;

    if max_width == 0 {
        return Vec::new();
    }
    let badge_tiers = render_activity_footer_badge_tiers_with_focus(
        summary,
        has_return_session,
        activity_focused,
        max_width,
    );
    if badge_tiers.is_empty() {
        return overscroll_fit_facts(facts, max_width).0;
    }

    let span_width =
        |spans: &[Span<'static>]| -> usize { spans.iter().map(|s| s.content.width()).sum() };
    let sep = || Span::styled(" │ ", Style::default().fg(rgb(90, 90, 105)));
    const SEP_W: usize = 3;

    let render_facts_at = |levels: OverscrollLevels| {
        let mut out: Vec<Span<'static>> = Vec::new();
        for group in overscroll_fact_spans(facts, levels) {
            if !out.is_empty() {
                out.push(Span::raw(" "));
            }
            out.extend(group);
        }
        out
    };
    let combined_width = |fact_spans: &[Span<'static>], badge_w: usize| -> usize {
        let fw = span_width(fact_spans);
        if fw == 0 {
            badge_w
        } else {
            fw + SEP_W + badge_w
        }
    };
    let join_facts_and_badge =
        |mut fact_spans: Vec<Span<'static>>, badge: Vec<Span<'static>>| -> Vec<Span<'static>> {
            if fact_spans.is_empty() {
                return badge;
            }
            if badge.is_empty() {
                return fact_spans;
            }
            fact_spans.push(sep());
            fact_spans.extend(badge);
            fact_spans
        };

    // Precompute the session-fact compaction ladder (index 0 = full facts).
    let mut fact_steps: Vec<Vec<Span<'static>>> = Vec::with_capacity(OVERSCROLL_LADDER.len() + 1);
    let mut levels = OverscrollLevels::default();
    fact_steps.push(render_facts_at(levels));
    for step in OVERSCROLL_LADDER {
        step(&mut levels);
        fact_steps.push(render_facts_at(levels));
    }

    // Never prepend an orphaned separator when no session facts are present.
    if fact_steps[0].is_empty() {
        return badge_tiers.into_iter().next().unwrap_or_default();
    }

    // Interleave badge tier compaction (Tier 1 -> Tier 2 -> Tier 3 -> Tier 4)
    // with `OVERSCROLL_LADDER` so a wide Tier 1 badge never wipes out normal
    // session facts (git, context %, model) before compacting itself.
    for (tier_idx, badge) in badge_tiers.iter().enumerate() {
        let badge_w = span_width(badge);
        let max_step = match tier_idx {
            _ if tier_idx + 1 >= badge_tiers.len() => OVERSCROLL_LADDER.len(),
            // What agents do matters more than account, provider and git status.
            0 | 1 if summary.swarm().is_some() => 8.min(OVERSCROLL_LADDER.len()),
            0 => 3.min(OVERSCROLL_LADDER.len()),
            1 => 6.min(OVERSCROLL_LADDER.len()),
            _ => OVERSCROLL_LADDER.len(),
        };
        for fact_spans in &fact_steps[..=max_step] {
            if combined_width(fact_spans, badge_w) <= max_width {
                return join_facts_and_badge(fact_spans.clone(), badge.clone());
            }
        }
    }

    // Narrow / ultra-narrow fallback: reserve badge budget first so `⚠N` and
    // active counts stay visible instead of being pushed off by long facts.
    let badge_cap = if max_width < 24 {
        max_width
    } else {
        (max_width / 2).max(16).min(max_width)
    };
    let badge = render_activity_footer_badge_with_focus(
        summary,
        has_return_session,
        activity_focused,
        badge_cap,
    );
    let badge_w = span_width(&badge);
    if badge.is_empty() {
        return overscroll_fit_facts(facts, max_width).0;
    }
    let left_budget = max_width.saturating_sub(badge_w + SEP_W);
    if left_budget < 6 {
        return badge;
    }
    let left = overscroll_fit_facts(facts, left_budget).0;
    join_facts_and_badge(left, badge)
}

/// Render only the supplied session facts. Unlike the live adapter this never
/// falls back to the current App, process directory, SSH host or credentials.
#[cfg(test)]
pub(crate) fn preview_overscroll_line(
    data: &crate::tui::info_widget::InfoWidgetData,
    width: u16,
) -> Line<'static> {
    preview_overscroll_line_for_host(data, width, None)
}

/// The host belongs to the selected preview, never the attached live session.
#[cfg(test)]
pub(crate) fn preview_overscroll_line_for_host(
    data: &crate::tui::info_widget::InfoWidgetData,
    width: u16,
    host: Option<&str>,
) -> Line<'static> {
    let facts = OverscrollFacts {
        machine: host
            .filter(|host| !host.trim().is_empty())
            .map(str::to_owned),
        dir: overscroll_directory_transition(
            data.original_working_dir.as_deref(),
            data.working_dir.as_deref(),
        ),
        branch: overscroll_git_branch(data),
        git: overscroll_git_info(data).cloned(),
        context: overscroll_context_usage(data),
        account_remaining: overscroll_account_remaining(data),
        auth: overscroll_auth_label(data.auth_method),
        provider: data
            .provider_name
            .as_ref()
            .filter(|name| !name.is_empty() && !overscroll_is_runtime_placeholder(name))
            .map(|name| overscroll_provider_display(name)),
        model: data
            .model
            .as_ref()
            .filter(|name| !name.is_empty() && !overscroll_is_placeholder(name))
            .map(|name| session_facts::pretty_model(name)),
        effort: data
            .reasoning_effort
            .as_deref()
            .and_then(overscroll_short_reasoning)
            .map(str::to_string),
    };
    let label = if data.historical_context {
        "saved · "
    } else {
        ""
    };
    let label_width = unicode_width::UnicodeWidthStr::width(label);
    let mut spans = overscroll_fit_facts(&facts, (width as usize).saturating_sub(label_width)).0;
    if !label.is_empty() && width as usize > label_width {
        spans.insert(0, Span::styled(label, Style::default().fg(dim_color())));
    }
    Line::from(spans).alignment(Alignment::Right)
}

/// Model name color on the overscroll status line.
const OVERSCROLL_MODEL_PINK: Color = Color::Rgb(255, 135, 200);

/// Raw facts for the overscroll status line, before width fitting.
struct OverscrollFacts {
    /// Remote machine this session runs on (cloud VM or SSH host).
    machine: Option<String>,
    dir: Option<String>,
    branch: Option<String>,
    git: Option<crate::tui::info_widget::GitInfo>,
    context: Option<(usize, usize)>,
    account_remaining: Option<u8>,
    auth: Option<(&'static str, Color)>,
    provider: Option<String>,
    model: Option<String>,
    effort: Option<String>,
}

/// Per-fact detail level. 0 is the fullest form. Higher levels are more
/// compact, and the last level of each optional fact hides it.
#[derive(Clone, Copy, Default)]
struct OverscrollLevels {
    machine: u8,
    dir: u8,
    branch: u8,
    git: u8,
    context: u8,
    account_bar: u8,
    context_bar: u8,
    auth: u8,
    provider: u8,
    model: u8,
}

/// Compaction ladder, applied one step at a time until the line fits.
///
/// Priority (most to least important): directory, model, context usage,
/// git branch, git status, provider, auth. Low-value facts are shortened or
/// hidden first. The directory, model, and context usage are never hidden,
/// only shortened, so the line always answers "where am I, what am I running,
/// how full is the context".
const OVERSCROLL_LADDER: &[fn(&mut OverscrollLevels)] = &[
    |l| l.account_bar = 1, // drop account bar before shortening other facts
    |l| l.context_bar = 1, // keep token counts when the context bar cannot fit
    |l| l.auth = 1,        // hide auth ("OAuth"/"API key")
    |l| l.git = 1,         // "~3 +1 ?2 ↑1" -> "±6 ↑1"
    |l| l.branch = 1,      // long branch -> 12 chars
    |l| l.provider = 1,    // hide provider
    |l| l.context = 1,     // "74k/256k 29%" -> "29%"
    |l| l.git = 2,         // hide git status
    |l| l.branch = 2,      // hide branch
    |l| l.model = 1,       // drop reasoning effort
    |l| l.machine = 1,     // "☁ rayu-cloud:" -> "☁ "
    |l| l.dir = 1,         // "~/…/rayu" -> "rayu"
];

fn overscroll_fact_spans(
    facts: &OverscrollFacts,
    levels: OverscrollLevels,
) -> Vec<Vec<Span<'static>>> {
    let muted = Style::default().fg(rgb(140, 140, 150));
    let mut out: Vec<Vec<Span<'static>>> = Vec::new();

    let machine_spans = |levels: OverscrollLevels| -> Vec<Span<'static>> {
        let Some(machine) = &facts.machine else {
            return Vec::new();
        };
        let cloud = Style::default().fg(rgb(170, 200, 255));
        let mut spans = vec![Span::styled("☁ ", cloud)];
        if levels.machine == 0 {
            spans.push(Span::styled(
                overscroll_truncate_label(machine, 24),
                cloud.bold(),
            ));
            if facts.dir.is_some() {
                spans.push(Span::styled(":", muted));
            }
        }
        spans
    };

    if let Some(dir) = &facts.dir {
        let label = if levels.dir == 0 {
            dir.clone()
        } else {
            dir.split(" → ")
                .map(|path| path.rsplit('/').find(|seg| !seg.is_empty()).unwrap_or(path))
                .collect::<Vec<_>>()
                .join(" → ")
        };
        let mut group = machine_spans(levels);
        if group.is_empty() {
            group.push(Span::styled(" ", Style::default().fg(rgb(140, 180, 255))));
        }
        group.push(Span::styled(label, muted));
        out.push(group);
    } else if facts.machine.is_some() {
        out.push(machine_spans(levels));
    }

    if let Some(branch) = &facts.branch {
        let label = match levels.branch {
            0 => Some(branch.clone()),
            1 => Some(overscroll_truncate_label(branch, 12)),
            _ => None,
        };
        if let Some(label) = label {
            out.push(vec![Span::styled(
                format!(" {label}"),
                Style::default().fg(rgb(150, 170, 140)),
            )]);
        }
    }

    if let Some(git) = &facts.git
        && let Some(spans) = overscroll_git_status_spans(git, levels.git)
    {
        out.push(spans);
    }

    if let Some((used, limit)) = facts.context {
        let mut spans = Vec::new();
        if levels.context == 0 {
            spans.push(Span::styled(
                format!(
                    "{}/{} ",
                    overscroll_format_tokens(used),
                    overscroll_format_tokens(limit)
                ),
                muted,
            ));
        }
        if levels.context == 0 && levels.context_bar == 0 {
            let pct = ((used as f64 / limit.max(1) as f64).clamp(0.0, 1.0) * 100.0).round() as u8;
            spans.extend(crate::tui::info_widget::render_inline_limit_bar(
                100 - pct,
                4,
                true,
            ));
        } else {
            spans.push(overscroll_context_percentage(used, limit));
        }
        out.push(spans);
    }

    if levels.auth == 0
        && let Some((label, color)) = facts.auth
    {
        out.push(vec![Span::styled(
            label.to_string(),
            Style::default().fg(color),
        )]);
    }

    if levels.provider == 0
        && let Some(provider) = &facts.provider
    {
        let mut group = vec![Span::styled(provider.clone(), muted)];
        if let Some(remaining) = facts.account_remaining {
            let cells = if levels.account_bar == 0 { 4 } else { 0 };
            if cells > 0 {
                group.push(Span::raw(" "));
            }
            group.extend(crate::tui::info_widget::render_inline_limit_bar(
                remaining, cells, false,
            ));
        }
        out.push(group);
    }

    let mut group = Vec::new();
    if let Some(model) = &facts.model {
        group.push(Span::styled(
            model.clone(),
            Style::default().fg(OVERSCROLL_MODEL_PINK).bold(),
        ));
    }
    if levels.model == 0
        && let Some(effort) = &facts.effort
    {
        let space = if group.is_empty() { "" } else { " " };
        group.push(Span::styled(format!("{space}{effort}"), muted));
    }
    if !group.is_empty() {
        out.push(group);
    }

    out
}

/// Fit the facts into `max_width` by walking the compaction ladder. Returns
/// the spans and whether they fit without last-resort character truncation.
fn overscroll_fit_facts(facts: &OverscrollFacts, max_width: usize) -> (Vec<Span<'static>>, bool) {
    use unicode_width::UnicodeWidthStr;
    let render = |levels: OverscrollLevels| {
        let mut out: Vec<Span<'static>> = Vec::new();
        for group in overscroll_fact_spans(facts, levels) {
            if !out.is_empty() {
                out.push(Span::raw(" "));
            }
            out.extend(group);
        }
        out
    };
    let width = |spans: &[Span<'static>]| spans.iter().map(|s| s.content.width()).sum::<usize>();

    let mut levels = OverscrollLevels::default();
    let mut spans = render(levels);
    for step in OVERSCROLL_LADDER {
        if width(&spans) <= max_width {
            return (spans, true);
        }
        step(&mut levels);
        spans = render(levels);
    }
    if width(&spans) <= max_width {
        return (spans, true);
    }
    (overscroll_truncate_spans(spans, max_width), false)
}

fn overscroll_truncate_label(label: &str, max_chars: usize) -> String {
    if label.chars().count() <= max_chars {
        return label.to_string();
    }
    let mut out: String = label.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// Truncate a list of spans to at most `max_width` display columns, appending a
/// single-cell ellipsis when content is dropped. Preserves per-span styling.
fn overscroll_truncate_spans(spans: Vec<Span<'static>>, max_width: usize) -> Vec<Span<'static>> {
    use unicode_width::UnicodeWidthStr;
    if max_width == 0 {
        return Vec::new();
    }
    let total: usize = spans.iter().map(|s| s.content.width()).sum();
    if total <= max_width {
        return spans;
    }
    // Leave room for a trailing ellipsis.
    let budget = max_width.saturating_sub(1);
    let mut out: Vec<Span<'static>> = Vec::new();
    let mut used = 0usize;
    for span in spans {
        let w = span.content.width();
        if used + w <= budget {
            used += w;
            out.push(span);
            continue;
        }
        // Partial: take as many chars as fit within the remaining budget.
        let remaining = budget - used;
        if remaining > 0 {
            let mut taken = String::new();
            let mut tw = 0usize;
            for ch in span.content.chars() {
                let cw = UnicodeWidthStr::width(ch.to_string().as_str());
                if tw + cw > remaining {
                    break;
                }
                tw += cw;
                taken.push(ch);
            }
            if !taken.is_empty() {
                out.push(Span::styled(taken, span.style));
            }
        }
        break;
    }
    out.push(Span::styled("…", Style::default().fg(rgb(100, 100, 110))));
    out
}

/// Format a working dir path home-relative (~/foo/bar), keeping the last 2 segments.
/// Git facts for the status line. Cloud sessions keep their repository in
/// `dual_git_info.cloud`, so prefer that over the (absent) local `git_info`.
fn overscroll_git_info(
    data: &crate::tui::info_widget::InfoWidgetData,
) -> Option<&crate::tui::info_widget::GitInfo> {
    if let Some(dual) = &data.dual_git_info
        && let crate::tui::cloud_git::RepoState::Ready(info) = &dual.cloud
    {
        return Some(info);
    }
    data.git_info.as_ref()
}

/// Compact git branch label for the status line and fact stack. Truncated so
/// long branch names cannot crowd out the other facts.
fn overscroll_git_branch(data: &crate::tui::info_widget::InfoWidgetData) -> Option<String> {
    let branch = overscroll_git_info(data)?.branch.trim();
    if branch.is_empty() {
        return None;
    }
    let mut label: String = branch.chars().take(24).collect();
    if branch.chars().count() > 24 {
        label.push('…');
    }
    Some(label)
}

/// Git status counts using the git widget palette. Level 0 is the full
/// `~modified +staged ?untracked ↑ahead ↓behind` form, level 1 collapses the
/// local changes into a single `±N` count, and level 2 hides it. `None` when
/// the tree is clean and in sync.
fn overscroll_git_status_spans(
    info: &crate::tui::info_widget::GitInfo,
    level: u8,
) -> Option<Vec<Span<'static>>> {
    let parts: Vec<(usize, &str, Color)> = match level {
        0 => vec![
            (info.modified, "~", rgb(240, 200, 80)),
            (info.staged, "+", rgb(100, 200, 100)),
            (info.untracked, "?", rgb(140, 140, 150)),
            (info.ahead, "↑", rgb(100, 200, 100)),
            (info.behind, "↓", rgb(255, 140, 100)),
        ],
        1 => vec![
            (
                info.modified + info.staged + info.untracked,
                "±",
                rgb(240, 200, 80),
            ),
            (info.ahead, "↑", rgb(100, 200, 100)),
            (info.behind, "↓", rgb(255, 140, 100)),
        ],
        _ => return None,
    };
    let mut spans: Vec<Span<'static>> = Vec::new();
    for (count, symbol, color) in parts {
        if count == 0 {
            continue;
        }
        if !spans.is_empty() {
            spans.push(Span::raw(" "));
        }
        spans.push(Span::styled(
            format!("{symbol}{count}"),
            Style::default().fg(color),
        ));
    }
    (!spans.is_empty()).then_some(spans)
}

fn overscroll_dir_label(path: &str) -> Option<String> {
    session_facts::dir_label_short(path)
}

fn overscroll_directory_transition(
    original: Option<&str>,
    current: Option<&str>,
) -> Option<String> {
    let current = current.filter(|path| !path.trim().is_empty())?;
    let label = overscroll_dir_label(current).unwrap_or_else(|| current.to_string());
    let Some(original) = original.filter(|path| !path.trim().is_empty()) else {
        return Some(label);
    };
    if std::path::Path::new(original) == std::path::Path::new(current) {
        return Some(label);
    }
    let origin_label = overscroll_dir_label(original).unwrap_or_else(|| original.to_string());
    // Elision can hide the differing ancestor. Keep both paths distinguishable.
    if origin_label == label {
        Some(format!("{original} → {current}"))
    } else {
        Some(format!("{origin_label} → {label}"))
    }
}

/// Placeholder header strings used during remote startup; not real model names.
fn overscroll_is_placeholder(model: &str) -> bool {
    let m = model.trim().to_ascii_lowercase();
    m.starts_with("connecting")
        || m.starts_with("loading")
        || m == "connected"
        || m.contains("connecting to server")
}

/// Inert runtime provider labels (remote/replay/test-harness) shown before the
/// real provider name is known; not real provider names.
fn overscroll_is_runtime_placeholder(provider: &str) -> bool {
    matches!(
        provider.trim().to_ascii_lowercase().as_str(),
        "remote" | "replay" | "test-harness"
    )
}

fn overscroll_provider_display(provider: &str) -> String {
    match provider.to_ascii_lowercase().as_str() {
        // Keep provider labels credential-neutral: the adjacent auth chip
        // (`overscroll_auth_label`) reports OAuth vs API key from the canonical
        // credential resolution. Baking a credential into the provider name
        // used to produce contradictions like "Claude OAuth · API key" when
        // the Anthropic route was pinned to the API key.
        "claude" => "Claude".to_string(),
        "anthropic" => "Anthropic".to_string(),
        "openai" => "OpenAI".to_string(),
        "openrouter" => "OpenRouter".to_string(),
        "opencode" => "OpenCode".to_string(),
        "gemini" => "Gemini".to_string(),
        "copilot" => "GitHub Copilot".to_string(),
        "cursor" => "Cursor".to_string(),
        "bedrock" => "AWS Bedrock".to_string(),
        "antigravity" => "Antigravity".to_string(),
        _ => provider.to_string(),
    }
}

fn overscroll_auth_label(
    method: crate::tui::info_widget::AuthMethod,
) -> Option<(&'static str, Color)> {
    use crate::tui::info_widget::AuthMethod;
    match method {
        AuthMethod::Unknown => None,
        AuthMethod::ApiKey | AuthMethod::AnthropicApiKey | AuthMethod::OpenAIApiKey => {
            Some(("API key", rgb(180, 180, 190)))
        }
        AuthMethod::OpenRouterApiKey | AuthMethod::OpenCodeApiKey => {
            Some(("API key", rgb(140, 180, 255)))
        }
        AuthMethod::AnthropicOAuth => Some(("OAuth", rgb(255, 160, 100))),
        AuthMethod::OpenAIOAuth => Some(("OAuth", rgb(100, 200, 180))),
        AuthMethod::CopilotOAuth => Some(("OAuth", rgb(110, 200, 140))),
        AuthMethod::GeminiOAuth => Some(("OAuth", rgb(120, 190, 255))),
    }
}

fn overscroll_short_reasoning(effort: &str) -> Option<&str> {
    let effort = effort.trim();
    if effort.is_empty() {
        return None;
    }
    Some(match effort {
        "swarm" => crate::tui::app::effort_display_label(effort),
        "max" => "max",
        "xhigh" => "xhigh",
        "high" => "high",
        "medium" => "medium",
        "low" => "low",
        "none" => "none",
        other => other,
    })
}

fn overscroll_context_usage(
    data: &crate::tui::info_widget::InfoWidgetData,
) -> Option<(usize, usize)> {
    let used_tokens = if let Some(observed) = data.observed_context_tokens {
        observed as usize
    } else {
        let info = data.context_info.as_ref()?;
        if info.total_chars == 0 {
            return None;
        }
        info.estimated_tokens()
    };
    let limit = data
        .context_limit
        .unwrap_or(crate::provider::DEFAULT_CONTEXT_LIMIT)
        .max(1);
    Some((used_tokens, limit))
}

/// The tightest subscription window determines the remaining account allowance.
/// Never turn missing usage or an API-key cost total into a fictional quota.
fn overscroll_account_remaining(data: &crate::tui::info_widget::InfoWidgetData) -> Option<u8> {
    use crate::tui::info_widget::{AuthMethod, UsageProvider};
    let info = data.usage_info.as_ref()?;
    if !matches!(
        (data.auth_method, info.provider),
        (AuthMethod::OpenAIOAuth, UsageProvider::OpenAI)
            | (AuthMethod::AnthropicOAuth, UsageProvider::Anthropic)
    ) {
        return None;
    }
    if info.limit_reached {
        return Some(0);
    }
    if !info.available
        || !info.five_hour.is_finite()
        || !info.seven_day.is_finite()
        || info.spark.is_some_and(|value| !value.is_finite())
    {
        return None;
    }
    Some(100u8.saturating_sub(info.max_usage_pct()))
}

/// Format context counts compactly while retaining useful precision.
fn overscroll_format_tokens(tokens: usize) -> String {
    if tokens >= 1_000_000 {
        format!("{:.1}M", tokens as f64 / 1_000_000.0)
    } else if tokens >= 10_000 {
        format!("{}k", tokens / 1000)
    } else if tokens >= 1_000 {
        format!("{:.1}k", tokens as f64 / 1000.0)
    } else {
        tokens.to_string()
    }
}

/// Render the colored percentage alongside the context token counts.
fn overscroll_context_percentage(used: usize, limit: usize) -> Span<'static> {
    let limit = limit.max(1);
    let ratio = (used as f64 / limit as f64).clamp(0.0, 1.0);
    let pct = (ratio * 100.0).round() as u16;

    // Match the info widget usage bar palette (based on remaining context).
    let left_pct = 100u16.saturating_sub(pct);
    let fill_color = if left_pct <= 20 {
        rgb(255, 100, 100)
    } else if left_pct <= 50 {
        rgb(255, 200, 100)
    } else {
        rgb(100, 200, 100)
    };
    Span::styled(format!("{}%", pct), Style::default().fg(fill_color).bold())
}

/// The idle resume composer uses the live input wrapper, but never reads the
/// currently open session's draft, queue, selection, or cursor state.
#[cfg(test)]
pub(crate) fn draw_preview_input(frame: &mut Frame, area: Rect, next_prompt: usize) {
    let number = next_prompt.to_string();
    let prompt_len = number.len() + 2;
    let line_width = usize::from(area.width).saturating_sub(prompt_len + 1);
    if area.height == 0 || line_width == 0 {
        return;
    }
    let (lines, _, _) = wrap_input_text_with_images(
        "",
        0,
        line_width,
        &number,
        CHAT_PROMPT,
        rayucode_tui_style::theme::prompt_char_color(),
        prompt_len,
        &|_| false,
    );
    frame.render_widget(Paragraph::new(lines), area);
}

pub(super) fn composer_rule_rows(width: u16, spare_rows: u16) -> u16 {
    if width >= 8 && spare_rows >= 2 { 2 } else { 0 }
}

/// An empty row between Khmer text and the rule below it. Letters written below
/// others reach into the next row, where the rule would cut them off.
pub(super) fn khmer_room_rows(input: &str, rule_rows: u16, spare_rows: u16) -> u16 {
    u16::from(rule_rows > 0 && spare_rows > rule_rows && khmer_text::has_khmer(input))
}

pub(super) fn composer_input_area(area: Rect, show_rules: bool) -> Rect {
    if show_rules {
        Rect::new(area.x, area.y + 1, area.width, area.height - 2)
    } else {
        area
    }
}

/// Draw the REPL composer rules outside the editable and selection area.
/// Returns whether the active model was rendered in the top rule.
pub(super) fn draw_composer_rules(frame: &mut Frame, app: &dyn TuiState, area: Rect) -> bool {
    let mode = app.permission_mode();
    let border_color = if composer_mode(app.input(), app.is_remote_mode()).is_shell() {
        shell_mode_color()
    } else {
        permission_mode_border_color(mode)
    };
    let border = Style::default().fg(border_color);
    let width = usize::from(area.width);
    let model = app.provider_model();
    let session_title = app.custom_session_title();
    let (top, model_shown) = composer_top_rule(&model, session_title.as_deref(), width, border);
    frame.render_widget(top, Rect::new(area.x, area.y, area.width, 1));
    frame.render_widget(
        Span::styled("─".repeat(width), border),
        Rect::new(area.x, area.bottom() - 1, area.width, 1),
    );
    model_shown
}

fn permission_mode_border_color(mode: crate::protocol::PermissionMode) -> Color {
    match mode {
        crate::protocol::PermissionMode::Plan => rgb(90, 195, 220),
        crate::protocol::PermissionMode::Orchestrator => rgb(186, 130, 255),
        crate::protocol::PermissionMode::AcceptEdits => rgb(110, 210, 140),
        crate::protocol::PermissionMode::Default | crate::protocol::PermissionMode::FullManage => {
            rayucode_tui_style::theme::prompt_border_color()
        }
    }
}

fn permission_mode_footer_label(mode: crate::protocol::PermissionMode) -> (&'static str, Style) {
    match mode {
        crate::protocol::PermissionMode::FullManage => {
            ("» Full Manage", Style::default().fg(dim_color()))
        }
        crate::protocol::PermissionMode::Plan => {
            ("⏸ Plan Mode", Style::default().fg(rgb(90, 195, 220)).bold())
        }
        crate::protocol::PermissionMode::Default => {
            ("Ask", Style::default().fg(rgb(255, 193, 7)).bold())
        }
        crate::protocol::PermissionMode::AcceptEdits => (
            "⏵⏵ Auto-edit",
            Style::default().fg(rgb(110, 210, 140)).bold(),
        ),
        crate::protocol::PermissionMode::Orchestrator => (
            "✦ Orchestrator",
            Style::default().fg(rgb(186, 130, 255)).bold(),
        ),
    }
}

/// Build the left-aligned footer spans (`<mode> · Shift+Tab · <hint>`) displayed
/// in the pinned footer row alongside right-aligned session facts.
fn footer_left_line(
    mode: crate::protocol::PermissionMode,
    hint: Option<&str>,
    total_width: u16,
) -> Option<(Line<'static>, u16)> {
    let (mode_label, mode_style) = permission_mode_footer_label(mode);
    let dim = Style::default().fg(dim_color());

    let mut candidates: Vec<(Line<'static>, u16)> = Vec::with_capacity(4);
    if let Some(hint_text) = hint {
        candidates.push((
            Line::from(vec![
                Span::styled(mode_label, mode_style),
                Span::styled(format!(" · Shift+Tab · {hint_text}"), dim),
            ]),
            30,
        ));
        candidates.push((
            Line::from(vec![
                Span::styled(mode_label, mode_style),
                Span::styled(format!(" · {hint_text}"), dim),
            ]),
            30,
        ));
    }
    candidates.push((
        Line::from(vec![
            Span::styled(mode_label, mode_style),
            Span::styled(" · Shift+Tab", dim),
        ]),
        28,
    ));
    candidates.push((Line::from(Span::styled(mode_label, mode_style)), 27));

    for (line, min_facts_width) in candidates {
        let line_width = line.width() as u16;
        if line_width > 0 && total_width >= line_width.saturating_add(min_facts_width) {
            return Some((line, line_width));
        }
    }
    None
}

fn sanitize_rule_text(raw: &str) -> String {
    raw.chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn composer_session_badge_style() -> Style {
    Style::default()
        .fg(accent_color())
        .add_modifier(Modifier::REVERSED)
}

/// Build a `" {title} "` pill span fitting within `max_cells` display cells
/// (including the 1-cell padding on each side). Returns `None` if `max_cells < 3`.
fn fit_session_badge_span(title: &str, max_cells: usize) -> Option<Span<'static>> {
    if max_cells < 3 {
        return None;
    }
    let inner_budget = max_cells - 2;
    let fitted = rayucode_tui_render::truncate_line_with_ellipsis_to_width(
        &Line::from(title.to_string()),
        inner_budget,
    );
    let inner: String = fitted
        .spans
        .into_iter()
        .map(|s| s.content.into_owned())
        .collect();
    if inner.trim().is_empty() {
        return None;
    }
    Some(Span::styled(
        format!(" {inner} "),
        composer_session_badge_style(),
    ))
}

fn composer_top_rule(
    model: &str,
    session_title: Option<&str>,
    width: usize,
    border: Style,
) -> (Line<'static>, bool) {
    if width < 8 {
        return (Line::from(Span::styled("─".repeat(width), border)), false);
    }

    let model_trimmed = model.trim();
    let model_clean = if model_trimmed.is_empty() || overscroll_is_placeholder(model_trimmed) {
        None
    } else {
        let cleaned = session_facts::pretty_model(model_trimmed)
            .chars()
            .filter(|ch| !ch.is_control())
            .collect::<String>();
        (!cleaned.is_empty()).then_some(cleaned)
    };

    let title_clean = session_title
        .map(sanitize_rule_text)
        .filter(|s| !s.is_empty());

    match (model_clean, title_clean) {
        (None, None) => (Line::from(Span::styled("─".repeat(width), border)), false),
        (Some(model_text), None) => {
            let raw_spans = vec![Span::styled(model_text, Style::default().fg(dim_color()))];
            let label = rayucode_tui_render::truncate_line_with_ellipsis_to_width(
                &Line::from(raw_spans),
                width - 5,
            );
            if label.width() == 0 {
                return (Line::from(Span::styled("─".repeat(width), border)), false);
            }
            let mut rule = vec![Span::styled(
                format!("{} ", "─".repeat(width - label.width() - 4)),
                border,
            )];
            rule.extend(label.spans);
            rule.push(Span::styled(" ──", border));
            (Line::from(rule), true)
        }
        (None, Some(title_text)) => {
            let max_badge = width.saturating_sub(4);
            let Some(badge) = fit_session_badge_span(&title_text, max_badge) else {
                return (Line::from(Span::styled("─".repeat(width), border)), false);
            };
            let leading = width.saturating_sub(badge.width() + 3);
            let mut rule = vec![Span::styled(format!("{} ", "─".repeat(leading)), border)];
            rule.push(badge);
            rule.push(Span::styled("──", border));
            (Line::from(rule), false)
        }
        (Some(model_text), Some(title_text)) => {
            // Mirror the Node CLI top input bar:
            // `─...─ <dim model> <reversed-badge session-title>──`
            let max_pair = width.saturating_sub(5);
            if max_pair < 6 {
                return composer_top_rule(model, None, width, border);
            }
            let model_full = Line::from(Span::styled(model_text, Style::default().fg(dim_color())));
            let model_full_w = model_full.width();
            let badge_full_w = Line::from(title_text.as_str()).width() + 2;

            let (model_budget, badge_budget) = if model_full_w + badge_full_w <= max_pair {
                (model_full_w, badge_full_w)
            } else {
                let half = max_pair / 2;
                let m_budget = model_full_w
                    .min(half.max(max_pair.saturating_sub(badge_full_w)))
                    .max(1);
                let b_budget = max_pair.saturating_sub(m_budget);
                if b_budget < 3 {
                    return composer_top_rule(model, None, width, border);
                }
                (m_budget, b_budget)
            };

            let model_label = rayucode_tui_render::truncate_line_with_ellipsis_to_width(
                &model_full,
                model_budget,
            );
            let Some(badge) = fit_session_badge_span(&title_text, badge_budget) else {
                return composer_top_rule(model, None, width, border);
            };
            if model_label.width() == 0 {
                return composer_top_rule("", Some(&title_text), width, border);
            }
            let used = 1 + model_label.width() + 1 + badge.width() + 2;
            let leading = width.saturating_sub(used);
            let mut rule = vec![Span::styled(format!("{} ", "─".repeat(leading)), border)];
            rule.extend(model_label.spans);
            rule.push(Span::raw(" "));
            rule.push(badge);
            rule.push(Span::styled("──", border));
            (Line::from(rule), true)
        }
    }
}

/// What the empty message box says: the longest wording that fits whole.
fn composer_placeholder(
    processing: bool,
    queue_mode: bool,
    line_width: usize,
) -> Option<&'static str> {
    use unicode_width::UnicodeWidthStr;
    let wordings: &[&str] = match (processing, queue_mode) {
        (false, _) => &[
            "Ask anything · / for commands · /resume to find old chats",
            "Ask anything · / for commands",
            "Ask anything",
        ],
        (true, false) => &["Add to what Rayu is doing"],
        (true, true) => &[
            "Write the next message, sent when Rayu finishes",
            "Next message",
        ],
    };
    // One column stays free for the caret.
    wordings
        .iter()
        .copied()
        .find(|wording| wording.width() < line_width)
}

pub(super) fn draw_input(
    frame: &mut Frame,
    app: &dyn TuiState,
    area: Rect,
    next_prompt: usize,
    debug_capture: &mut Option<FrameCaptureBuilder>,
) -> Option<Position> {
    let input_text = app.input();
    let cursor_pos = app.cursor_pos();

    let mode = composer_mode(input_text, app.is_remote_mode());
    // Command suggestions render later as an overlay pass
    // (`draw_command_suggestions_overlay`), never inline: they must not shift
    // the input rows or anything below them.
    let has_suggestions = command_suggestions_active(app, &app.command_suggestions());

    let (prompt_char, caret_color) = input_prompt(app);
    let num_str = format!("{}", next_prompt);
    let prompt_len = input_prompt_len(app, next_prompt);
    let line_width = composer_line_width(app, area.width, next_prompt)?;
    if area.height == 0 {
        return None;
    }

    let voice_preview = app.voice_composer_preview();
    let mask_secret = app.mask_composer_input();
    let masked_pair =
        mask_secret.then(|| crate::rayu::mask_secret_input_with_cursor(input_text, cursor_pos));
    let (display_input_text, display_cursor_pos) = masked_pair
        .as_ref()
        .map_or((input_text, cursor_pos), |(s, c)| (s.as_str(), *c));
    let (mut all_lines, cursor_line, cursor_col) = wrap_input_text_with_ghost(
        display_input_text,
        display_cursor_pos,
        line_width,
        &num_str,
        prompt_char,
        caret_color,
        prompt_len,
        &|number| app.input_image_attached(number),
        &|number| app.input_pasted_attached(number),
        voice_ghost(voice_preview.as_ref()),
    );

    if input_text.is_empty()
        && !mask_secret
        && voice_preview.is_none()
        && app.login_input_hint().is_none()
        && let Some(first) = all_lines.first_mut()
        && let Some(placeholder) =
            composer_placeholder(app.is_processing(), app.queue_mode(), line_width)
    {
        first.spans.push(Span::styled(
            placeholder,
            Style::default().fg(rgb(130, 130, 145)),
        ));
    }

    let mut lines: Vec<Line> = Vec::new();
    let mut hint_shown = false;
    let mut hint_line: Option<String> = None;
    if area.height <= 1 {
        // Keep the only row editable.
    } else if let Some(preview) = voice_preview.as_ref() {
        hint_shown = true;
        let line = voice_waveform_line(preview, area.width as usize);
        hint_line = Some(line.spans.iter().map(|s| s.content.as_ref()).collect());
        lines.push(line);
    } else if let Some(hint) = app.login_input_hint() {
        hint_shown = true;
        hint_line = Some(hint.to_string());
        lines.push(Line::from(Span::styled(
            hint,
            Style::default().fg(accent_color()),
        )));
    } else if has_suggestions {
        // Overlay pass owns the palette rows; no inline hint line competes
        // with it.
    } else if let Some(shell_hint) = shell_mode_hint(mode) {
        hint_shown = true;
        hint_line = Some(shell_hint.trim().to_string());
        lines.push(Line::from(Span::styled(
            shell_hint,
            Style::default().fg(shell_mode_color()),
        )));
    } else if app.next_prompt_new_session_armed() {
        hint_shown = true;
        let hint = "  ↗ Next prompt opens a new session";
        hint_line = Some(hint.trim().to_string());
        lines.push(Line::from(Span::styled(
            hint,
            Style::default().fg(rgb(120, 200, 255)),
        )));
    } else if app.is_processing() && !input_text.is_empty() {
        hint_shown = true;
        let hint = if app.queue_mode() {
            "  Ctrl/Cmd+Enter to send now"
        } else {
            "  Ctrl/Cmd+Enter to queue"
        };
        hint_line = Some(hint.trim().to_string());
        lines.push(Line::from(Span::styled(
            hint,
            Style::default().fg(dim_color()),
        )));
    }

    if let Some(capture) = debug_capture {
        capture.rendered_text.input_area = if mask_secret {
            "[redacted]".into()
        } else {
            input_text.to_string()
        };
        if let Some(hint) = &hint_line {
            capture.rendered_text.input_hint = Some(hint.clone());
        }
        visual_debug::check_shift_enter_anomaly(
            capture,
            app.is_processing(),
            input_text,
            hint_shown,
        );
    }

    let suggestions_offset = lines.len();
    let total_input_lines = all_lines.len();
    let visible_height = area.height as usize;

    let scroll_offset = if let Some(scroll) = app.input_drag_scroll_offset() {
        // Selection scrolling is independent of the editing caret.
        let available = visible_height.saturating_sub(suggestions_offset).max(1);
        scroll.min(total_input_lines.saturating_sub(available))
    } else if total_input_lines + suggestions_offset <= visible_height {
        0
    } else {
        let available_for_input = visible_height.saturating_sub(suggestions_offset);
        if cursor_line < available_for_input {
            0
        } else {
            cursor_line.saturating_sub(available_for_input.saturating_sub(1))
        }
    };

    for mut line in all_lines.into_iter().skip(scroll_offset) {
        // Drawn as one-column stand-ins; `unpack_cells` puts the text back.
        for span in &mut line.spans {
            span.content = khmer_text::pack(&span.content).into();
        }
        lines.push(line);
        if lines.len() >= visible_height {
            break;
        }
    }
    let visible_input_rows = lines.len().saturating_sub(suggestions_offset);

    let centered = app.centered_mode();

    // Register visible composer rows with copy-selection (skipped when masked).
    if visible_input_rows > 0 && !mask_secret {
        let (wrapped_plain, raw_plain, line_map) =
            input_copy_snapshot_parts(input_text, line_width);
        let left_margins: Vec<u16> = (0..visible_input_rows)
            .map(|rel| {
                let abs = scroll_offset + rel;
                let text_width = wrapped_plain
                    .get(abs)
                    .map(|text| unicode_width::UnicodeWidthStr::width(text.as_str()))
                    .unwrap_or(0);
                let mut margin = prompt_len;
                if centered {
                    margin += (area.width as usize).saturating_sub(prompt_len + text_width) / 2;
                }
                margin.min(area.width as usize) as u16
            })
            .collect();
        let input_rows_area = Rect::new(
            area.x,
            area.y.saturating_add(suggestions_offset as u16),
            area.width,
            visible_input_rows as u16,
        );
        super::record_input_copy_snapshot(
            wrapped_plain,
            raw_plain,
            line_map,
            scroll_offset,
            scroll_offset + visible_input_rows,
            input_rows_area,
            &left_margins,
        );
    }

    // Highlight an active copy selection over the composer text, mirroring the
    // chat/side-pane selection rendering. Columns are selection-space (typed
    // text only), so shift them right by the prompt width for display.
    if let Some(range) = app.copy_selection_range().filter(|range| {
        range.start.pane == crate::tui::CopySelectionPane::Input
            && range.end.pane == crate::tui::CopySelectionPane::Input
    }) {
        let (start, end) = if (range.start.abs_line, range.start.column)
            <= (range.end.abs_line, range.end.column)
        {
            (range.start, range.end)
        } else {
            (range.end, range.start)
        };
        for rel in 0..visible_input_rows {
            let abs = scroll_offset + rel;
            if abs < start.abs_line || abs > end.abs_line {
                continue;
            }
            if let Some(line) = lines.get_mut(suggestions_offset + rel) {
                let start_col = if abs == start.abs_line {
                    prompt_len + start.column
                } else {
                    prompt_len
                };
                let end_col = if abs == end.abs_line {
                    prompt_len + end.column
                } else {
                    line.width()
                };
                let text: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
                let (start_col, end_col) = khmer_text::whole_letters(&text, start_col, end_col);
                *line = highlight_line_selection(line, start_col, end_col);
            }
        }
    }

    let paragraph = if centered {
        Paragraph::new(
            lines
                .iter()
                .map(|l| l.clone().alignment(Alignment::Center))
                .collect::<Vec<_>>(),
        )
    } else {
        Paragraph::new(lines.clone())
    };
    frame.render_widget(paragraph, area);
    khmer_text::unpack_cells(frame.buffer_mut(), area);

    let cursor_screen_line = cursor_line.saturating_sub(scroll_offset) + suggestions_offset;
    let cursor_y = area.y + (cursor_screen_line as u16).min(area.height.saturating_sub(1));

    let cursor_x = if centered {
        let actual_line_width = lines
            .get(cursor_screen_line)
            .map(|l| l.width())
            .unwrap_or(prompt_len);
        let center_offset = (area.width as usize).saturating_sub(actual_line_width) / 2;
        let cursor_offset = prompt_len + cursor_col;
        area.x + center_offset as u16 + cursor_offset as u16
    } else {
        area.x + prompt_len as u16 + cursor_col as u16
    };

    let cursor = Position::new(cursor_x.min(area.right() - 1), cursor_y);
    khmer_text::hide_waiting_sign(
        frame.buffer_mut(),
        cursor.into(),
        cursor.x.saturating_sub(cursor_col as u16),
    );
    draw_send_mode_indicator(frame, app, area);
    if app.input_drag_scroll_offset().is_some() {
        return None;
    }
    if !super::secondary_render_active()
        && !app.setting_picker_open()
        && !app.footer_activity_focused()
    {
        frame.set_cursor_position(cursor);
    }
    Some(cursor)
}

#[cfg(test)]
mod placeholder_tests {
    use super::composer_placeholder;

    #[test]
    fn says_what_to_type_and_never_shows_a_cut_wording() {
        let idle = |width| composer_placeholder(false, false, width);
        assert_eq!(
            idle(80),
            Some("Ask anything · / for commands · /resume to find old chats")
        );
        assert_eq!(idle(40), Some("Ask anything · / for commands"));
        assert_eq!(idle(13), Some("Ask anything"));
        assert_eq!(idle(12), None);
        assert_eq!(
            composer_placeholder(true, false, 80),
            Some("Add to what Rayu is doing")
        );
        assert_eq!(composer_placeholder(true, true, 20), Some("Next message"));
    }
}

#[cfg(test)]
mod khmer_typing_tests {
    use super::*;
    use unicode_width::UnicodeWidthStr;

    const TEXT: &str = "ខ្មែរ ហើយ ស្រុកខ្ញុំ";

    #[test]
    fn the_caret_follows_the_letters_while_typing() {
        let mut last = 0;
        for end in 1..=TEXT.chars().count() {
            let typed: String = TEXT.chars().take(end).collect();
            let rows = wrap_input_segments(&typed, 80);
            let caret = cursor_col_for_segment(&rows[0], end);
            assert_eq!(caret, rows[0].display_width, "{typed}");
            assert!(caret >= last, "{typed}");
            last = caret;
        }
    }

    #[test]
    fn khmer_gets_an_empty_row_above_the_rule() {
        assert_eq!(khmer_room_rows("អង្គរវត្ត", 2, 9), 1);
        assert_eq!(khmer_room_rows("fix ខ្មែរ", 2, 9), 1);
        assert_eq!(khmer_room_rows("hello", 2, 9), 0);
        assert_eq!(khmer_room_rows("", 2, 9), 0);
        assert_eq!(khmer_room_rows("ខ្មែរ", 0, 9), 0, "no rule to cut it");
        assert_eq!(khmer_room_rows("ខ្មែរ", 2, 2), 0, "no room");
    }

    #[test]
    fn a_line_never_breaks_inside_a_syllable() {
        for width in 6..24 {
            let rows = wrap_input_segments(TEXT, width);
            let joined: String = rows.iter().map(|row| row.text.as_str()).collect();
            assert_eq!(joined, TEXT);
            for row in rows {
                assert!(row.display_width <= width);
                let first = row.text.chars().next().unwrap();
                assert!(
                    !('\u{17b4}'..='\u{17d3}').contains(&first),
                    "{:?}",
                    row.text
                );
                assert!(!row.text.ends_with('\u{17d2}'), "{:?}", row.text);
            }
        }
    }

    #[test]
    fn a_click_lands_between_syllables() {
        let rows = wrap_input_segments(TEXT, 80);
        for column in 0..rows[0].display_width + 2 {
            let at = char_offset_for_clicked_column(TEXT, column, rows[0].display_width);
            let rest: String = TEXT.chars().skip(at).collect();
            let before: String = TEXT.chars().take(at).collect();
            assert!(
                !rest.starts_with(|ch| ('\u{17b4}'..='\u{17d3}').contains(&ch))
                    && !before.ends_with('\u{17d2}'),
                "{column}: {before:?} | {rest:?}"
            );
        }
    }

    #[test]
    fn copied_rows_use_the_drawn_columns() {
        let (wrapped, raw, map) = input_copy_snapshot_parts(TEXT, 8);
        assert_eq!(khmer_text::unpack(&raw[0]), TEXT);
        for (row, map) in wrapped.iter().zip(&map) {
            assert_eq!(row.width(), map.end_col - map.start_col);
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct WrappedInputSegment {
    text: String,
    start_char: usize,
    end_char: usize,
    display_width: usize,
}

/// Wrapped/raw text plus the wrapped-to-raw line map for the composer's
/// copy-selection snapshot. Wrapped rows mirror `wrap_input_segments` exactly
/// (the same function that lays out the rendered rows), while raw lines are
/// the logical `\n`-separated input lines, so copying a selection that spans
/// a soft wrap yields the original text without injected line breaks.
fn input_copy_snapshot_parts(
    input: &str,
    line_width: usize,
) -> (Vec<String>, Vec<String>, Vec<super::WrappedLineMap>) {
    let segments = wrap_input_segments(input, line_width);
    let raw_lines: Vec<String> = input.split('\n').map(khmer_text::pack).collect();

    // (raw_line, display_col) at each char boundary of the input.
    let mut boundaries = Vec::with_capacity(input.chars().count() + 1);
    let mut raw_line = 0usize;
    let mut col = 0usize;
    boundaries.push((raw_line, col));
    for (ch, columns) in input.chars().zip(khmer_text::char_columns(input)) {
        if ch == '\n' {
            raw_line += 1;
            col = 0;
        } else {
            col += columns;
        }
        boundaries.push((raw_line, col));
    }

    let mut wrapped_plain = Vec::with_capacity(segments.len());
    let mut line_map = Vec::with_capacity(segments.len());
    for segment in &segments {
        let (raw_line, start_col) = boundaries
            .get(segment.start_char)
            .copied()
            .unwrap_or((0, 0));
        line_map.push(super::WrappedLineMap {
            raw_line,
            start_col,
            end_col: start_col + segment.display_width,
        });
        wrapped_plain.push(khmer_text::pack(&segment.text));
    }
    (wrapped_plain, raw_lines, line_map)
}

fn wrap_input_segments(input: &str, line_width: usize) -> Vec<WrappedInputSegment> {
    let chars: Vec<char> = input.chars().collect();
    let columns = khmer_text::char_columns(input);
    let lost = khmer_text::char_lost_columns(input);
    if chars.is_empty() {
        return vec![WrappedInputSegment {
            text: String::new(),
            start_char: 0,
            end_char: 0,
            display_width: 0,
        }];
    }

    let mut segments = Vec::new();
    let mut pos = 0;
    let mut char_count = 0;

    while pos <= chars.len() {
        let newline_pos = chars[pos..].iter().position(|&c| c == '\n');
        let segment_end = match newline_pos {
            Some(rel_pos) => pos + rel_pos,
            None => chars.len(),
        };

        let segment = &chars[pos..segment_end];
        let columns = &columns[pos..segment_end];
        let lost = &lost[pos..segment_end];
        let mut seg_pos = 0;
        loop {
            let mut display_width = 0;
            let mut unreachable = 0;
            let mut end = seg_pos;
            while end < segment.len() {
                let cw = columns[end];
                if display_width + cw + unreachable + lost[end] > line_width {
                    break;
                }
                display_width += cw;
                unreachable += lost[end];
                end += 1;
            }
            if end == seg_pos && seg_pos < segment.len() {
                end = seg_pos + 1;
                display_width = columns[seg_pos];
            }

            let text: String = segment[seg_pos..end].iter().collect();
            let start_char = char_count;
            let end_char = char_count + (end - seg_pos);
            segments.push(WrappedInputSegment {
                text,
                start_char,
                end_char,
                display_width,
            });
            char_count = end_char;

            if end >= segment.len() {
                break;
            }
            seg_pos = end;
        }

        if newline_pos.is_some() {
            char_count += 1;
            pos = segment_end + 1;
        } else {
            break;
        }
    }

    segments
}

fn cursor_col_for_segment(segment: &WrappedInputSegment, cursor_char_pos: usize) -> usize {
    let chars_before = cursor_char_pos.saturating_sub(segment.start_char);
    khmer_text::char_columns(&segment.text)
        .into_iter()
        .take(chars_before)
        .sum()
}

fn char_offset_for_clicked_column(text: &str, target_col: usize, display_width: usize) -> usize {
    if target_col >= display_width {
        return text.chars().count();
    }

    let columns = khmer_text::char_columns(text);
    let mut display_col = 0;
    let mut chars_before = 0;
    for &cw in &columns {
        if cw == 0 {
            chars_before += 1;
            continue;
        }
        if target_col < display_col + cw {
            if (target_col - display_col).saturating_mul(2) >= cw {
                chars_before += 1;
                // Step past the marks that belong to the clicked letter.
                chars_before += columns[chars_before..]
                    .iter()
                    .take_while(|cw| **cw == 0)
                    .count();
            }
            return chars_before;
        }
        display_col += cw;
        chars_before += 1;
    }

    chars_before
}

pub(crate) fn input_cursor_pos_from_screen(
    app: &dyn TuiState,
    area: Rect,
    next_prompt: usize,
    column: u16,
    row: u16,
) -> Option<usize> {
    if !layout_utils::point_in_rect(column, row, area) {
        return None;
    }

    let input_text = app.input();
    let prompt_len = input_prompt_len(app, next_prompt);
    let Some(line_width) = composer_line_width(app, area.width, next_prompt) else {
        return Some(app.cursor_pos().min(input_text.len()));
    };

    let wrapped_lines = wrap_input_segments(input_text, line_width);
    let visible_height = area.height as usize;
    let hint_lines = usize::from(input_hint_line_height(app)).min(visible_height.saturating_sub(1));
    let total_input_lines = wrapped_lines.len().max(1);

    let scroll_offset = if total_input_lines + hint_lines <= visible_height {
        0
    } else {
        let available_for_input = visible_height.saturating_sub(hint_lines);
        let cursor_char_pos =
            crate::tui::core::byte_offset_to_char_index(input_text, app.cursor_pos());
        let cursor_line = wrapped_lines
            .iter()
            .position(|segment| {
                cursor_char_pos >= segment.start_char && cursor_char_pos <= segment.end_char
            })
            .unwrap_or_else(|| wrapped_lines.len().saturating_sub(1));
        if cursor_line < available_for_input {
            0
        } else {
            cursor_line.saturating_sub(available_for_input.saturating_sub(1))
        }
    };

    let screen_line = row.saturating_sub(area.y) as usize;
    if screen_line < hint_lines {
        return None;
    }

    let max_visible_input_lines = visible_height.saturating_sub(hint_lines).max(1);
    let input_screen_line = screen_line.saturating_sub(hint_lines);
    let line_index = (scroll_offset
        + input_screen_line.min(max_visible_input_lines.saturating_sub(1)))
    .min(wrapped_lines.len().saturating_sub(1));
    let segment = &wrapped_lines[line_index];

    let actual_line_width = prompt_len + segment.display_width;
    let text_start_x = if app.centered_mode() {
        let center_offset = (area.width as usize).saturating_sub(actual_line_width) / 2;
        area.x as usize + center_offset + prompt_len
    } else {
        area.x as usize + prompt_len
    };
    let target_col = column.saturating_sub(text_start_x as u16) as usize;
    let char_offset =
        char_offset_for_clicked_column(&segment.text, target_col, segment.display_width);
    let char_index = segment.start_char + char_offset;

    Some(crate::tui::core::char_index_to_byte_offset(
        input_text, char_index,
    ))
}

#[cfg(test)]
pub(crate) fn wrap_input_text<'a>(
    input: &str,
    cursor_pos: usize,
    line_width: usize,
    num_str: &str,
    prompt_char: &'a str,
    caret_color: Color,
    prompt_len: usize,
) -> (Vec<Line<'a>>, usize, usize) {
    wrap_input_text_with_images(
        input,
        cursor_pos,
        line_width,
        num_str,
        prompt_char,
        caret_color,
        prompt_len,
        &|_| false,
    )
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn wrap_input_text_with_images<'a>(
    input: &str,
    cursor_pos: usize,
    line_width: usize,
    num_str: &str,
    prompt_char: &'a str,
    caret_color: Color,
    prompt_len: usize,
    attached: &dyn Fn(usize) -> bool,
) -> (Vec<Line<'a>>, usize, usize) {
    wrap_input_text_with_ghost(
        input,
        cursor_pos,
        line_width,
        num_str,
        prompt_char,
        caret_color,
        prompt_len,
        attached,
        &|_| false,
        None,
    )
}

/// Find character-index ranges of `[Pasted text #N +M lines]` / `[Pasted text #N +M chars]`
/// tags in `input`, paired with whether slot `#N` currently has a stored payload.
fn find_pasted_text_tag_ranges(
    input: &str,
    pasted_attached: &dyn Fn(usize) -> bool,
) -> Vec<(std::ops::Range<usize>, bool)> {
    const PREFIX: &str = "[Pasted text #";
    input
        .match_indices(PREFIX)
        .filter_map(|(start, _)| {
            let after_prefix = &input[start + PREFIX.len()..];
            let id_digits = after_prefix.bytes().take_while(u8::is_ascii_digit).count();
            if id_digits == 0 {
                return None;
            }
            let after_id = &after_prefix[id_digits..];
            let after_plus = after_id.strip_prefix(" +")?;
            let count_digits = after_plus.bytes().take_while(u8::is_ascii_digit).count();
            if count_digits == 0 {
                return None;
            }
            let after_count = &after_plus[count_digits..];
            let suffix_len = [" lines]", " line]", " chars]", " char]"]
                .iter()
                .find(|suffix| after_count.starts_with(**suffix))?
                .len();
            let total_ascii_chars = PREFIX.len() + id_digits + 2 + count_digits + suffix_len;
            let char_start = input[..start].chars().count();
            let present = after_prefix[..id_digits]
                .parse::<usize>()
                .is_ok_and(pasted_attached);
            Some((char_start..char_start + total_ascii_chars, present))
        })
        .collect()
}

/// Like [`wrap_input_text_with_images`], with an optional live voice
/// transcript appended as ghost text. The ghost wraps with the input but is
/// never editable, so the cursor stays at its real position.
#[allow(clippy::too_many_arguments)]
fn wrap_input_text_with_ghost<'a>(
    input: &str,
    cursor_pos: usize,
    line_width: usize,
    num_str: &str,
    prompt_char: &'a str,
    caret_color: Color,
    prompt_len: usize,
    attached: &dyn Fn(usize) -> bool,
    pasted_attached: &dyn Fn(usize) -> bool,
    ghost: Option<(&str, Style)>,
) -> (Vec<Line<'a>>, usize, usize) {
    let shell_bang = if prompt_char == SHELL_PROMPT_INDENT {
        input.chars().position(|ch| !ch.is_whitespace())
    } else {
        None
    };
    let ghost_start = input.chars().count();
    let combined;
    let (input, ghost_style) = match ghost.filter(|(text, _)| !text.is_empty()) {
        Some((text, style)) => {
            let sep = if input.is_empty() || input.ends_with(char::is_whitespace) {
                ""
            } else {
                " "
            };
            combined = format!("{input}{sep}{text}");
            (combined.as_str(), Some(style))
        }
        None => (input, None),
    };
    let image_ranges: Vec<(std::ops::Range<usize>, bool)> = input
        .match_indices("[image ")
        .filter_map(|(start, _)| {
            let suffix = &input[start + 7..];
            let digits = suffix.bytes().take_while(u8::is_ascii_digit).count();
            if digits == 0 || !suffix[digits..].starts_with(']') {
                return None;
            }
            let char_start = input[..start].chars().count();
            let present = suffix[..digits].parse::<usize>().is_ok_and(attached);
            Some((char_start..char_start + 8 + digits, present))
        })
        .collect();
    let pasted_ranges = find_pasted_text_tag_ranges(input, pasted_attached);
    let mention_ranges = app::find_file_mention_char_ranges(input);
    let cursor_char_pos = crate::tui::core::byte_offset_to_char_index(input, cursor_pos);
    let wrapped_segments = wrap_input_segments(input, line_width);
    let mut lines: Vec<Line> = Vec::new();
    let mut cursor_line = 0;
    let mut cursor_col = 0;
    let mut found_cursor = false;

    for (idx, segment) in wrapped_segments.iter().enumerate() {
        if !found_cursor
            && cursor_char_pos >= segment.start_char
            && cursor_char_pos <= segment.end_char
        {
            cursor_line = idx;
            cursor_col = cursor_col_for_segment(segment, cursor_char_pos);
            found_cursor = true;
        }

        let mut spans = if idx == 0 {
            // The prompt number takes the caret's color so `2❯` reads as one
            // unit in every state (idle, busy/queued, shell, skill). It used
            // to be rainbow red next to a green caret.
            vec![
                Span::styled(num_str.to_string(), Style::default().fg(caret_color)),
                Span::styled(prompt_char.to_string(), Style::default().fg(caret_color)),
            ]
        } else {
            vec![Span::raw(" ".repeat(prompt_len))]
        };
        // Apply styling after wrapping, preserving cursor and click geometry
        // even when an attachment tag crosses a terminal row boundary.
        let mut text = String::new();
        let mut previous_style = Style::default();
        for (offset, ch) in segment.text.chars().enumerate() {
            let position = segment.start_char + offset;
            let style = if Some(position) == shell_bang && ch == '!' {
                Style::default().fg(caret_color)
            } else if let Some(ghost_style) = ghost_style.filter(|_| position >= ghost_start) {
                ghost_style
            } else if let Some((_, present)) = image_ranges
                .iter()
                .find(|(range, _)| range.contains(&position))
            {
                let color = if *present {
                    rgb(102, 204, 221)
                } else {
                    rgb(255, 193, 7)
                };
                Style::default().fg(color).bold()
            } else if let Some((_, present)) = pasted_ranges
                .iter()
                .find(|(range, _)| range.contains(&position))
            {
                let color = if *present {
                    rgb(130, 190, 255)
                } else {
                    rgb(255, 193, 7)
                };
                Style::default().fg(color).bold()
            } else if mention_ranges.iter().any(|range| range.contains(&position)) {
                Style::default().fg(rgb(130, 210, 170)).bold()
            } else {
                Style::default()
            };
            if style != previous_style && !text.is_empty() {
                spans.push(Span::styled(std::mem::take(&mut text), previous_style));
            }
            previous_style = style;
            text.push(ch);
        }
        if !text.is_empty() {
            spans.push(Span::styled(text, previous_style));
        }
        lines.push(Line::from(spans));
    }

    if !found_cursor {
        cursor_line = wrapped_segments.len().saturating_sub(1);
        cursor_col = wrapped_segments
            .last()
            .map(|segment| segment.display_width)
            .unwrap_or(0);
    }

    (lines, cursor_line, cursor_col)
}

/// Ghost text for the live voice transcript: italic and dim while
/// recording, accent colored while the final pass runs.
fn voice_ghost(preview: Option<&crate::tui::VoiceComposerPreview>) -> Option<(&str, Style)> {
    let preview = preview?;
    let color = if preview.recording {
        rgb(200, 200, 210)
    } else {
        rgb(140, 200, 255)
    };
    Some((
        preview.live.as_str(),
        Style::default().fg(dim_color_of(color)).italic(),
    ))
}

fn dim_color_of(color: Color) -> Color {
    match color {
        Color::Rgb(r, g, b) => rgb(
            (r as u16 * 3 / 4) as u8,
            (g as u16 * 3 / 4) as u8,
            (b as u16 * 3 / 4) as u8,
        ),
        other => other,
    }
}

/// Truncate to `width` terminal cells, ending in `…` when cut.
fn truncate_cells(text: &str, width: usize) -> String {
    use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};
    if text.width() <= width {
        return text.to_string();
    }
    let mut out = String::new();
    let mut used = 0;
    for ch in text.chars() {
        let w = ch.width().unwrap_or(0);
        if used + w + 1 > width {
            break;
        }
        used += w;
        out.push(ch);
    }
    if width > 0 {
        out.push('…');
    }
    out
}

/// Smooth level to a 0..=1 bar height. Speech RMS sits around 0.02 to 0.2,
/// so the curve is compressed to keep normal speech visibly moving.
fn voice_level_height(level: f32) -> f32 {
    (level.max(0.0) * 4.0).sqrt().min(1.0)
}

#[path = "ui_input/voice_indicator.rs"]
mod voice_indicator;
use voice_indicator::{draw_send_mode_indicator, send_mode_indicator, voice_waveform_line};

#[derive(Clone, Copy)]
enum QueuedMsgType {
    Pending,
    Interleave,
    Queued,
    /// Automatic follow-up (auto-poke) queued by rayu, not typed by the user.
    Auto,
}

impl QueuedMsgType {
    fn color(self) -> Color {
        match self {
            Self::Pending | Self::Auto => pending_color(),
            Self::Interleave => asap_color(),
            Self::Queued => queued_color(),
        }
    }
}

/// The usable text width of one composer row, i.e. the width used by
/// `wrap_input_segments` when the composer is rendered into `area_width`.
/// Returns `None` when there is no room for text.
pub(crate) fn composer_line_width(
    app: &dyn TuiState,
    area_width: u16,
    next_prompt: usize,
) -> Option<usize> {
    let prompt_len = input_prompt_len(app, next_prompt);
    let reserved = send_mode_reserved_width(app);
    let width = (area_width as usize).saturating_sub(prompt_len + reserved);
    (width > 0).then_some(width)
}

/// Move the cursor one *visual* (wrapped) row up (`delta = -1`) or down
/// (`delta = 1`) within the composer, keeping the display column.
///
/// Returns the new byte offset, or `None` when the cursor is already on the
/// first/last visual row (so callers can fall through to prompt history).
pub(crate) fn visual_line_move(
    input: &str,
    cursor_pos: usize,
    line_width: usize,
    delta: isize,
) -> Option<usize> {
    if line_width == 0 {
        return None;
    }
    let cursor_char_pos = crate::tui::core::byte_offset_to_char_index(input, cursor_pos);
    let segments = wrap_input_segments(input, line_width);
    if segments.len() < 2 {
        return None;
    }
    let current = segments
        .iter()
        .position(|s| cursor_char_pos >= s.start_char && cursor_char_pos <= s.end_char)?;
    let target_idx = current.checked_add_signed(delta)?;
    let target = segments.get(target_idx)?;
    let col = cursor_col_for_segment(&segments[current], cursor_char_pos);

    // Walk the target row to the same display column.
    let mut display = 0usize;
    let mut chars_in = 0usize;
    for columns in khmer_text::char_columns(&target.text) {
        // Marks after the last letter belong to it, so step past them too.
        if display >= col && (columns > 0 || display == 0) {
            break;
        }
        display += columns;
        chars_in += 1;
    }
    Some(crate::tui::core::char_index_to_byte_offset(
        input,
        target.start_char + chars_in,
    ))
}
