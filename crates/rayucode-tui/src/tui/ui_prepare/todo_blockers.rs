use super::*;

pub(super) fn prepare_todo_blockers(
    app: &dyn TuiState,
    width: u16,
    prefix_blank: bool,
) -> PreparedMessages {
    let todo_prepared = wrap_lines(
        messages::todo_blocker_notes(app.pinned_todos_payload()),
        &[],
        &[],
        &[],
        width,
    );
    let Some(snapshot) = app.file_changes().filter(|s| !s.is_empty()) else {
        return todo_prepared;
    };
    let empty_expanded = std::collections::HashSet::new();
    let expanded = app.expanded_file_change_paths().unwrap_or(&empty_expanded);
    let card = crate::tui::ui::file_changes_card::render_card_cached(
        snapshot,
        app.file_changes_version(),
        expanded,
        app.file_changes_card_expanded(),
        app.is_processing(),
        width,
        app.centered_mode(),
        prefix_blank,
    );
    if card.lines.is_empty() {
        return todo_prepared;
    }
    let mut wrapped_lines = card.lines.clone();
    wrapped_lines.extend(todo_prepared.wrapped_lines);
    let count = wrapped_lines.len();
    let wrapped_plain_lines = Arc::new(wrapped_lines.iter().map(ui::line_plain_text).collect());
    PreparedMessages {
        wrapped_lines,
        wrapped_plain_lines,
        wrapped_copy_offsets: Arc::new(vec![0; count]),
        raw_plain_lines: Arc::new(Vec::new()),
        wrapped_line_map: Arc::new(Vec::new()),
        wrapped_user_indices: Vec::new(),
        wrapped_user_prompt_starts: Vec::new(),
        wrapped_user_prompt_ends: Vec::new(),
        user_prompt_texts: Vec::new(),
        image_regions: Vec::new(),
        edit_tool_ranges: Vec::new(),
        copy_targets: Vec::new(),
        file_links: Vec::new(),
        tool_toggles: Vec::new(),
        message_boundaries: Vec::new(),
        mermaid_pending_epoch: None,
    }
}

/// Build the inline "what changed" delta lines for a `todo` tool message, if it
/// is a successful write. `messages` is the full transcript and `abs_idx` is the
/// absolute index of the todo message, so the previous todo list can be found.
pub(super) fn todo_change_lines(
    messages: &[DisplayMessage],
    abs_idx: usize,
    msg: &DisplayMessage,
    width: u16,
) -> Vec<Line<'static>> {
    if tools_ui::tool_output_looks_failed(&msg.content) {
        return Vec::new();
    }
    let Some(tc) = msg.tool_data.as_ref() else {
        return Vec::new();
    };
    if tools_ui::canonical_tool_name(&tc.name) != "todo" {
        return Vec::new();
    }
    let prev = crate::tui::ui::todo_changes::previous_todos(messages, abs_idx);
    let Some(next) = crate::tui::ui::todo_changes::todos_from_tool_input(tc)
        .or_else(|| crate::tui::ui::todo_changes::apply_display_patch(prev.as_deref(), tc))
    else {
        return Vec::new();
    };
    crate::tui::ui::todo_changes::render_todo_change_lines(prev.as_deref(), &next, width)
}

#[expect(
    clippy::too_many_arguments,
    reason = "User prompt rendering updates the prepared-line side tables together"
)]
pub(super) fn push_user_prompt_lines(
    lines: &mut Vec<Line<'static>>,
    raw_plain_lines: &mut Vec<String>,
    line_raw_overrides: &mut Vec<Option<WrappedLineMap>>,
    line_copy_offsets: &mut Vec<usize>,
    user_line_indices: &mut Vec<usize>,
    prompt_num: usize,
    num_color: Color,
    content: &str,
    align: ratatui::layout::Alignment,
) {
    let prefix_width = unicode_width::UnicodeWidthStr::width(prompt_num.to_string().as_str())
        + unicode_width::UnicodeWidthStr::width("› ");
    // Voice prompts carry <transcription> tags for the model. Show the spoken
    // words with a mic marker instead, like RayuCode Desktop.
    let (visible, transcribed) = rayucode_session_types::strip_transcription(content);
    let content: &str = if transcribed {
        &format!("🎙 {visible}")
    } else {
        content
    };
    let normalized = content.replace("\r\n", "\n").replace('\r', "\n");
    for (line_idx, content_line) in normalized.split('\n').enumerate() {
        let raw_line = raw_plain_lines.len();
        raw_plain_lines.push(content_line.to_string());
        let prompt_width = unicode_width::UnicodeWidthStr::width(content_line);
        let rendered_line_idx = lines.len();
        let is_first_line = line_idx == 0;
        if is_first_line {
            user_line_indices.push(rendered_line_idx);
        }

        let prefix_spans = if is_first_line {
            vec![
                Span::styled(
                    format!("{}", prompt_num),
                    user_prompt_number_style(num_color),
                ),
                // The chevron shares the number's color so each prompt reads
                // as one unit (`2›`), like the composer's `3❯`.
                Span::styled(
                    "› ",
                    user_prompt_number_style(num_color).add_modifier(Modifier::BOLD),
                ),
            ]
        } else {
            vec![Span::styled(
                " ".repeat(prefix_width),
                user_prompt_accent_style(),
            )]
        };
        let mut spans = prefix_spans;
        spans.push(Span::styled(
            content_line.to_string(),
            user_prompt_text_style(),
        ));
        lines.push(Line::from(spans).alignment(align));
        line_raw_overrides.push(Some(WrappedLineMap {
            raw_line,
            start_col: 0,
            end_col: prompt_width,
        }));
        line_copy_offsets.push(prefix_width);
    }
}
