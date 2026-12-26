//! Live reasoning/streaming section preparation and clickable file-link /
//! per-tool toggle remapping helpers for `ui_prepare`.

use super::*;
use rayucode_tui_messages::{PreparedFileLink, PreparedToolToggle};
use std::cell::OnceCell;
use std::collections::BTreeMap;
use std::ops::Range;
use std::path::{Path, PathBuf};

pub(super) fn empty_prepared_messages() -> PreparedMessages {
    PreparedMessages {
        wrapped_lines: Vec::new(),
        wrapped_plain_lines: Arc::new(Vec::new()),
        wrapped_copy_offsets: Arc::new(Vec::new()),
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

pub(super) fn resolve_working_dir(app: &dyn TuiState) -> Option<PathBuf> {
    app.working_dir()
        .map(PathBuf::from)
        .filter(|p| !p.as_os_str().is_empty())
        .or_else(|| {
            let Ok(dir) = std::env::current_dir() else {
                return None;
            };
            Some(dir)
        })
}

/// Linkify the unwrapped lines of a message in-place BEFORE line wrapping so
/// long file paths that split across multiple visual rows keep their styling and
/// remain clickable on every wrapped segment.
pub(super) fn linkify_message_range_into(
    lines: &mut [Line<'static>],
    start_line: usize,
    working_dir: Option<&Path>,
    messages: &[DisplayMessage],
    session_paths_cache: &OnceCell<Vec<String>>,
    out_links: &mut Vec<PreparedFileLink>,
) {
    let Some(dir) = working_dir else {
        return;
    };
    if start_line >= lines.len() {
        return;
    }
    let session_paths = session_paths_cache
        .get_or_init(|| crate::tui::ui_file_links::collect_session_file_paths(messages));
    let found = crate::tui::ui_file_links::linkify_rendered_lines_with_context(
        &mut lines[start_line..],
        dir,
        session_paths,
    );
    out_links.extend(found.into_iter().map(|mut link| {
        link.abs_line += start_line;
        link
    }));
}

/// Where to stop looking for paths in a message that the user sent. It can be a
/// pasted log with thousands of them, and each one is looked up on the disk.
pub(super) fn linked_prompt_end(lines: &[Line<'_>], start_line: usize) -> usize {
    const MAX_BYTES: usize = 16 * 1024;
    let mut bytes = 0;
    let linked = lines[start_line..].iter().take_while(|line| {
        bytes += line.spans.iter().map(|s| s.content.len()).sum::<usize>();
        bytes <= MAX_BYTES
    });
    start_line + linked.count()
}

pub(super) fn remap_wrapped_links_and_toggles(
    raw_file_links: &[PreparedFileLink],
    raw_tool_toggles: &[PreparedToolToggle],
    raw_to_wrapped: &[usize],
    wrapped_lines: &mut [Line<'static>],
    assistant_line_ranges: &[Range<usize>],
    working_dir: Option<&Path>,
) -> (Vec<PreparedFileLink>, Vec<PreparedToolToggle>) {
    let mut by_raw_line: BTreeMap<usize, Vec<PreparedFileLink>> = BTreeMap::new();
    for link in raw_file_links {
        by_raw_line
            .entry(link.abs_line)
            .or_default()
            .push(link.clone());
    }

    let mut file_links: Vec<PreparedFileLink> = Vec::with_capacity(raw_file_links.len());
    for (orig_line, links_on_line) in by_raw_line {
        let Some(&w_start) = raw_to_wrapped.get(orig_line) else {
            continue;
        };
        let w_end = raw_to_wrapped
            .get(orig_line + 1)
            .copied()
            .unwrap_or(wrapped_lines.len())
            .min(wrapped_lines.len());
        if w_start < w_end {
            file_links.extend(crate::tui::ui_file_links::remap_wrapped_links_for_line(
                &links_on_line,
                &wrapped_lines[w_start..w_end],
                w_start,
            ));
        }
    }

    let tool_toggles: Vec<PreparedToolToggle> = raw_tool_toggles
        .iter()
        .filter_map(|toggle| {
            let abs_line = raw_to_wrapped.get(toggle.abs_line).copied()?;
            Some(PreparedToolToggle {
                abs_line,
                col_start: toggle.col_start,
                col_width: toggle.col_width,
                tool_key: toggle.tool_key.clone(),
            })
        })
        .collect();

    if let Some(dir) = working_dir {
        for range in assistant_line_ranges {
            let w_start = raw_to_wrapped.get(range.start).copied().unwrap_or(0);
            let w_end = raw_to_wrapped
                .get(range.end)
                .copied()
                .unwrap_or(wrapped_lines.len())
                .min(wrapped_lines.len());
            if w_start < w_end {
                let mut found = crate::tui::ui_file_links::linkify_rendered_lines(
                    &mut wrapped_lines[w_start..w_end],
                    dir,
                );
                for link in &mut found {
                    link.abs_line += w_start;
                }
                file_links.extend(found);
            }
        }
    }

    (file_links, tool_toggles)
}

pub(super) fn extend_prepared_links_and_toggles(
    prepared: &mut PreparedMessages,
    new_links: Vec<PreparedFileLink>,
    new_toggles: Vec<PreparedToolToggle>,
    prev_len: usize,
) {
    prepared
        .file_links
        .extend(new_links.into_iter().map(|link| PreparedFileLink {
            abs_line: link.abs_line + prev_len,
            ..link
        }));
    prepared
        .tool_toggles
        .extend(new_toggles.into_iter().map(|toggle| PreparedToolToggle {
            abs_line: toggle.abs_line + prev_len,
            ..toggle
        }));
}

pub(super) fn prepend_prepared_links_and_toggles(
    prepared: &mut PreparedMessages,
    mut head_links: Vec<PreparedFileLink>,
    mut head_toggles: Vec<PreparedToolToggle>,
    cut_wrapped: usize,
    head_wrapped_len: usize,
) {
    let shift = |idx: usize| idx - cut_wrapped + head_wrapped_len;
    head_links.extend(
        prepared
            .file_links
            .iter()
            .filter(|link| link.abs_line >= cut_wrapped)
            .map(|link| PreparedFileLink {
                abs_line: shift(link.abs_line),
                ..link.clone()
            }),
    );
    prepared.file_links = head_links;

    head_toggles.extend(
        prepared
            .tool_toggles
            .iter()
            .filter(|toggle| toggle.abs_line >= cut_wrapped)
            .map(|toggle| PreparedToolToggle {
                abs_line: shift(toggle.abs_line),
                ..toggle.clone()
            }),
    );
    prepared.tool_toggles = head_toggles;
}

pub(super) fn prepare_live_reasoning(text: &str, width: u16, compact: bool) -> PreparedMessages {
    let indentation = if width > 3 { "  " } else { "" };
    let cells = width.saturating_sub(indentation.len() as u16).max(1);
    let text = if compact {
        // Each reasoning source line carries its own styling markup. Keep
        // enough whole lines to produce the three-row tail after wrapping.
        let start = text.rmatch_indices('\n').nth(3).map_or(0, |(i, _)| i + 1);
        &text[start..]
    } else {
        text
    };
    let text = crate::tui::khmer_text::pack(text);
    let rendered = markdown::render_markdown_with_width(&text, Some(usize::from(cells)));
    let prepared = wrap_lines(rendered, &[], &[], &[], cells);
    let skip = if compact {
        prepared.wrapped_lines.len().saturating_sub(3)
    } else {
        0
    };
    let mut lines = vec![super::super::truncate_line_with_ellipsis_to_width(
        &Line::styled("⣿ Thinking…", Style::default().fg(dim_color()).italic()),
        usize::from(width),
    )];
    for mut line in prepared.wrapped_lines.into_iter().skip(skip) {
        line.alignment = Some(ratatui::layout::Alignment::Left);
        line.spans.insert(0, Span::raw(indentation));
        lines.push(line);
    }
    wrap_lines(lines, &[], &[], &[], width)
}

pub(super) fn prepare_streaming_cached(
    app: &dyn TuiState,
    streaming: &str,
    width: u16,
    prefix_blank: bool,
) -> PreparedMessages {
    if streaming.is_empty() {
        return empty_prepared_messages();
    }

    // Read before rendering: see `stamp_mermaid_pending`.
    let mermaid_epoch_before = crate::tui::mermaid::deferred_render_epoch();
    let centered = app.centered_mode();
    markdown::set_center_code_blocks(centered);
    let display_width = width.saturating_sub(4) as usize;

    let content_width = if centered {
        display_width.clamp(1, 96)
    } else {
        display_width
    };
    let mut md_lines = if streaming.len() == app.streaming_text().len() {
        app.render_streaming_markdown(content_width)
    } else {
        markdown::render_markdown_with_width(
            &crate::tui::khmer_text::pack(streaming),
            Some(content_width),
        )
    };
    if centered {
        markdown::recenter_structured_blocks_for_display(&mut md_lines, display_width);
    }
    let align = if centered {
        ratatui::layout::Alignment::Center
    } else {
        ratatui::layout::Alignment::Left
    };

    let mut lines: Vec<Line<'static>> = Vec::new();
    if prefix_blank {
        lines.push(Line::from(""));
    }
    for line in md_lines {
        lines.push(align_if_unset(line, align));
    }

    let raw_links = if let Some(dir) = resolve_working_dir(app) {
        let session_paths =
            crate::tui::ui_file_links::collect_session_file_paths(app.display_messages());
        crate::tui::ui_file_links::linkify_rendered_lines_with_context(
            &mut lines,
            &dir,
            &session_paths,
        )
    } else {
        Vec::new()
    };

    let mut prepared = wrap_lines_with_map(
        lines,
        &[],
        &[],
        &[],
        &[],
        &[],
        width,
        &[],
        &[],
        &raw_links,
        &[],
        &[],
        None,
        &[],
    );
    stamp_mermaid_pending(&mut prepared, mermaid_epoch_before);
    prepared
}

#[cfg(test)]
#[test]
fn compact_thinking_caps_the_wrapped_tail_and_keeps_the_partial_line() {
    let mut text = String::new();
    for row in ["earliest", "next", "third", "fourth"] {
        text.push_str(&rayucode_tui_markdown::reasoning_line_markup(row));
    }
    text.push_str(&rayucode_tui_markdown::reasoning_partial_markup(&format!(
        "{} newest",
        "界👩‍💻e\u{301} ".repeat(20)
    )));
    for width in [20, 34, 80, 100] {
        let compact = prepare_live_reasoning(&text, width, true);
        assert_eq!(compact.wrapped_lines.len(), 4);
        let compact_text = compact.wrapped_plain_lines.join("\n");
        assert!(!compact_text.contains("earliest"));
        assert!(compact_text.contains("newest"));
        let expanded = prepare_live_reasoning(&text, width, false);
        assert!(expanded.wrapped_plain_lines.join("\n").contains("earliest"));
    }
}
