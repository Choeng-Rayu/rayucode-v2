use super::*;

#[path = "syntax_theme.rs"]
mod syntax_theme;

pub(super) fn line_plain_text(line: &Line<'_>) -> String {
    line.spans
        .iter()
        .map(|span| span.content.as_ref())
        .collect()
}

pub fn extract_copy_targets_from_rendered_lines(lines: &[Line<'static>]) -> Vec<RawCopyTarget> {
    let mut targets = Vec::new();

    let mut idx = 0usize;
    while idx < lines.len() {
        let text = line_plain_text(&lines[idx]);
        let trimmed = text.trim_start();
        // Successful LaTeX image renders emit a dim `math` label followed by an
        // image placeholder. The source is kept in a bounded hash registry so
        // both the inline badge and semantic text selection can recover the
        // original markup instead of copying an opaque image marker.
        if trimmed == "math"
            && let Some(marker) = lines.get(idx + 1)
            && let Some(source) = latex_image::copy_source_for_placeholder(marker)
        {
            let rows = mermaid::parse_inline_image_placeholder(marker)
                .map(|(_, rows, _)| rows as usize)
                .unwrap_or(1)
                .max(1);
            let end = (idx + 1 + rows).min(lines.len());
            targets.push(RawCopyTarget {
                kind: CopyTargetKind::Math {
                    display: source.display,
                },
                content: latex_image::copy_text(&source),
                start_raw_line: idx,
                end_raw_line: end,
                badge_raw_line: idx,
            });
            idx = end;
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("┌─ ") {
            let label = rest.trim();
            let language = if label.is_empty() || label == "code" {
                None
            } else {
                Some(label.to_string())
            };
            let start = idx;
            let badge_line = idx;
            idx += 1;
            let mut content_lines = Vec::new();
            while idx < lines.len() {
                let line_text = line_plain_text(&lines[idx]);
                let line_trimmed = line_text.trim_start();
                if line_trimmed.starts_with("└─") {
                    idx += 1;
                    break;
                }
                if let Some(code) = line_trimmed.strip_prefix("│ ") {
                    content_lines.push(code.to_string());
                }
                idx += 1;
            }
            // Unicode display-math frames copy their LaTeX source, not the
            // terminal approximation that is drawn.
            if label == "math"
                && let Some(source) = math_copy::display_math_source(&content_lines)
            {
                targets.push(RawCopyTarget {
                    kind: CopyTargetKind::Math { display: true },
                    content: format!("$$\n{source}\n$$"),
                    start_raw_line: start,
                    end_raw_line: idx,
                    badge_raw_line: badge_line,
                });
                continue;
            }
            targets.push(RawCopyTarget {
                kind: CopyTargetKind::CodeBlock { language },
                content: content_lines.join("\n"),
                start_raw_line: start,
                end_raw_line: idx,
                badge_raw_line: badge_line,
            });
            continue;
        }
        // Blockquote lines render flush-left with a `│ ` gutter (repeated when
        // nested). Code/math frame bodies also use the gutter, but those are
        // consumed by the `┌─` frame branch above, so any gutter line reached
        // here belongs to a blockquote.
        if is_blockquote_gutter_line(&text) {
            let start = idx;
            let mut content_lines = Vec::new();
            while idx < lines.len() {
                let line_text = line_plain_text(&lines[idx]);
                if is_blockquote_gutter_line(&line_text) {
                    content_lines.push(strip_blockquote_gutter(&line_text).to_string());
                    idx += 1;
                    continue;
                }
                // Nested quotes (and multi-paragraph quotes) render a blank
                // separator line between gutter runs. Bridge blank lines when
                // the run resumes with another gutter line so the whole quote
                // gets a single badge.
                if line_text.trim().is_empty() {
                    let mut probe = idx + 1;
                    while probe < lines.len() && line_plain_text(&lines[probe]).trim().is_empty() {
                        probe += 1;
                    }
                    if probe < lines.len()
                        && is_blockquote_gutter_line(&line_plain_text(&lines[probe]))
                    {
                        for _ in idx..probe {
                            content_lines.push(String::new());
                        }
                        idx = probe;
                        continue;
                    }
                }
                break;
            }
            targets.push(RawCopyTarget {
                kind: CopyTargetKind::Blockquote,
                content: content_lines.join("\n"),
                start_raw_line: start,
                end_raw_line: idx,
                badge_raw_line: start,
            });
            continue;
        }
        idx += 1;
    }

    targets
}

/// A rendered blockquote line starts (without indentation) with the `│ `
/// gutter or is a bare `│` continuation. Table rows use ` │ ` separators
/// mid-line and pad the first cell, so requiring a flush-left gutter avoids
/// misclassifying them.
fn is_blockquote_gutter_line(text: &str) -> bool {
    text.starts_with("│ ") || text.trim_end() == "│"
}

/// Strip every leading `│ ` gutter level (nested quotes repeat it) from a
/// rendered blockquote line.
fn strip_blockquote_gutter(text: &str) -> &str {
    let mut rest = text;
    loop {
        if let Some(next) = rest.strip_prefix("│ ") {
            rest = next;
        } else if rest.trim_end() == "│" {
            return "";
        } else {
            return rest;
        }
    }
}

/// Render a table as ASCII-style lines, honouring the delimiter row's
/// per-column alignment.
///
/// `max_width` bounds the whole table. `alignments` may be empty, in which case
/// every column is left-aligned: a right-aligned numeric column that renders
/// left-aligned misreads what the author wrote, and the alignment is the one
/// piece of table structure a front-end cannot recover from the cells alone.
pub(super) fn render_table_aligned(
    rows: &[Vec<String>],
    max_width: Option<usize>,
    alignments: &[rayucode_render_core::Alignment],
) -> Vec<Line<'static>> {
    match max_width {
        Some(width) => super::wrap::fit_lost_columns(width, |limit| {
            render_table_within(rows, Some(limit), alignments)
        }),
        None => render_table_within(rows, None, alignments),
    }
}

fn render_table_within(
    rows: &[Vec<String>],
    max_width: Option<usize>,
    alignments: &[rayucode_render_core::Alignment],
) -> Vec<Line<'static>> {
    if rows.is_empty() {
        return vec![];
    }

    let mut lines = Vec::new();

    // Calculate column widths
    let num_cols = rows.iter().map(|r| r.len()).max().unwrap_or(0);
    let mut col_widths: Vec<usize> = vec![0; num_cols];

    for row in rows {
        for (i, cell) in row.iter().enumerate() {
            if i < col_widths.len() {
                col_widths[i] = col_widths[i].max(UnicodeWidthStr::width(cell.as_str()));
            }
        }
    }

    // Apply max width constraint if specified
    if let Some(max_w) = max_width {
        // Account for separators: " │ " = 3 chars between each column
        let separator_space = if num_cols > 1 { (num_cols - 1) * 3 } else { 0 };
        let available = max_w.saturating_sub(separator_space);

        if available > 0 && num_cols > 0 {
            let total_width: usize = col_widths.iter().sum();
            if total_width > available {
                let min_col_width = (available / num_cols).clamp(1, 5);
                for width in &mut col_widths {
                    *width = (*width).max(min_col_width);
                }

                while col_widths.iter().sum::<usize>() > available {
                    if let Some((idx, _)) = col_widths
                        .iter()
                        .enumerate()
                        .filter(|(_, width)| **width > min_col_width)
                        .max_by_key(|(_, width)| **width)
                    {
                        col_widths[idx] -= 1;
                    } else {
                        break;
                    }
                }
            }
        }
    }

    // Render each row. Cells that exceed their allocated column width are
    // wrapped into multiple physical lines instead of being truncated, so table
    // output remains bounded to the terminal width without hiding content.
    for (row_idx, row) in rows.iter().enumerate() {
        let wrapped_cells: Vec<Vec<String>> = row
            .iter()
            .enumerate()
            .map(|(i, cell)| {
                let col_width = col_widths
                    .get(i)
                    .copied()
                    .unwrap_or_else(|| UnicodeWidthStr::width(cell.as_str()));
                wrap_table_cell(cell, col_width)
            })
            .collect();
        let physical_rows = wrapped_cells
            .iter()
            .map(|cell_lines| cell_lines.len())
            .max()
            .unwrap_or(1);

        for physical_idx in 0..physical_rows {
            let mut spans: Vec<Span<'static>> = Vec::new();

            for (i, cell_lines) in wrapped_cells.iter().enumerate() {
                let display_text = cell_lines
                    .get(physical_idx)
                    .map(String::as_str)
                    .unwrap_or("");
                let col_width = col_widths
                    .get(i)
                    .copied()
                    .unwrap_or_else(|| UnicodeWidthStr::width(display_text));
                let text_width = UnicodeWidthStr::width(display_text);
                let pad = col_width.saturating_sub(text_width);
                let padded = match alignments.get(i).copied().unwrap_or_default() {
                    rayucode_render_core::Alignment::Left => {
                        format!("{}{}", display_text, " ".repeat(pad))
                    }
                    rayucode_render_core::Alignment::Right => {
                        format!("{}{}", " ".repeat(pad), display_text)
                    }
                    rayucode_render_core::Alignment::Center => {
                        let left = pad / 2;
                        format!(
                            "{}{}{}",
                            " ".repeat(left),
                            display_text,
                            " ".repeat(pad - left)
                        )
                    }
                };

                // Header row gets bold styling
                let style = if row_idx == 0 {
                    Style::default().fg(bold_color()).bold()
                } else {
                    Style::default().fg(text_color())
                };

                if i > 0 {
                    spans.push(Span::styled(" │ ", Style::default().fg(table_color())));
                }
                spans.push(Span::styled(padded, style));
            }

            lines.push(Line::from(spans).left_aligned());
        }

        // Add separator after header row
        if row_idx == 0 {
            let separator: String = col_widths
                .iter()
                .map(|&w| "─".repeat(w))
                .collect::<Vec<_>>()
                .join("─┼─");
            lines.push(
                Line::from(Span::styled(separator, Style::default().fg(table_color())))
                    .left_aligned(),
            );
        }
    }

    lines
}

fn wrap_table_cell(cell: &str, width: usize) -> Vec<String> {
    if width == 0 || cell.is_empty() {
        return vec![String::new()];
    }

    let mut lines = Vec::new();
    let mut current = String::new();
    let mut current_width = 0usize;

    for word in cell.split(' ') {
        let word_width = UnicodeWidthStr::width(word);
        let space_width = usize::from(!current.is_empty());

        if !current.is_empty() && current_width + space_width + word_width <= width {
            current.push(' ');
            current.push_str(word);
            current_width += space_width + word_width;
            continue;
        }

        if !current.is_empty() {
            lines.push(std::mem::take(&mut current));
            current_width = 0;
        }

        if word_width <= width {
            current.push_str(word);
            current_width = word_width;
        } else {
            let mut chunks = wrap_long_table_word(word, width);
            // Only the last piece can take more text. Earlier ones may still be
            // short, when a wide letter did not fit.
            let last = chunks.pop().unwrap_or_default();
            lines.extend(chunks);
            if UnicodeWidthStr::width(last.as_str()) >= width {
                lines.push(last);
            } else {
                current_width = UnicodeWidthStr::width(last.as_str());
                current = last;
            }
        }
    }

    if !current.is_empty() || lines.is_empty() {
        lines.push(current);
    }

    lines
}

fn wrap_long_table_word(word: &str, width: usize) -> Vec<String> {
    let mut chunks = Vec::new();
    let mut current = String::new();
    let mut current_width = 0usize;

    let mut chars = word.chars();
    while let Some(ch) = chars.next() {
        let ch_width = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
        // A syllable and its padding stay on one line.
        let padding = chars
            .clone()
            .take_while(|next| *next == SYLLABLE_PADDING)
            .count();
        if ch != SYLLABLE_PADDING
            && current_width + ch_width + padding > width
            && !current.is_empty()
        {
            chunks.push(std::mem::take(&mut current));
            current_width = 0;
        }
        current.push(ch);
        current_width += ch_width;
    }

    if !current.is_empty() {
        chunks.push(current);
    }

    chunks
}

/// Render a table with a specific max width constraint
pub fn render_table_with_width(rows: &[Vec<String>], max_width: usize) -> Vec<Line<'static>> {
    render_table_aligned(rows, Some(max_width), &[])
}

/// Highlight a code block with syntax highlighting (cached)
/// This is the primary entry point for code highlighting - uses a cache
/// to avoid re-highlighting the same code multiple times during streaming.
pub(super) fn highlight_code_cached(code: &str, lang: Option<&str>) -> Vec<Line<'static>> {
    let hash = hash_code(code, lang);

    // Check cache first
    if let Ok(cache) = HIGHLIGHT_CACHE.lock()
        && let Some(lines) = cache.get(hash)
    {
        if let Ok(mut state) = MARKDOWN_DEBUG.lock() {
            state.stats.highlight_cache_hits += 1;
        }
        return lines;
    }

    // Cache miss - do the highlighting
    if let Ok(mut state) = MARKDOWN_DEBUG.lock() {
        state.stats.highlight_cache_misses += 1;
    }
    let lines = highlight_code(code, lang);

    // Store in cache
    if let Ok(mut cache) = HIGHLIGHT_CACHE.lock() {
        cache.insert(hash, lines.clone());
    }

    lines
}

/// Resolve a language name or file extension to a syntect syntax definition.
///
/// Maps common modern extensions/languages absent from `syntect`'s default set
/// (such as TypeScript, TSX, JSX, TOML, Zsh, SCSS, JSONC, Svelte, Vue) to the
/// closest rich built-in grammar so code stays color-highlighted instead of
/// falling back to monochrome plain text.
pub(super) fn resolve_syntax(lang_or_ext: Option<&str>) -> &'static SyntaxReference {
    let Some(raw) = lang_or_ext else {
        return SYNTAX_SET.find_syntax_plain_text();
    };
    // Fenced code blocks may have info strings like `rust,no_run` or `ts title="a.ts"`.
    let token = raw
        .trim()
        .split(|c: char| c.is_whitespace() || c == ',' || c == '{')
        .next()
        .unwrap_or("")
        .trim_start_matches('.')
        .to_ascii_lowercase();
    if token.is_empty() {
        return SYNTAX_SET.find_syntax_plain_text();
    }

    if let Some(syntax) = SYNTAX_SET
        .find_syntax_by_extension(&token)
        .or_else(|| SYNTAX_SET.find_syntax_by_token(&token))
    {
        return syntax;
    }

    let fallbacks: &[&str] = match token.as_str() {
        "ts" | "tsx" | "mts" | "cts" | "typescript" | "jsx" | "mjs" | "cjs" => &["js"],
        "toml" | "ini" | "cfg" | "conf" | "env" | "dotenv" | "properties" => &["rb", "py", "sh"],
        "zsh" | "fish" | "ksh" | "shell" | "sh" | "bash" | "shellsession" | "console" => {
            &["bash", "sh"]
        }
        "yml" => &["yaml"],
        "mdx" => &["md"],
        "scss" | "sass" | "less" | "styl" => &["css"],
        "jsonc" | "json5" | "jsonl" | "ndjson" => &["json"],
        "svelte" | "vue" | "astro" | "hbs" | "handlebars" => &["html"],
        "kt" | "kts" | "kotlin" => &["java"],
        "swift" | "zig" | "cs" | "csharp" => &["rs", "c"],
        "dockerfile" | "containerfile" => &["sh"],
        "proto" | "protobuf" => &["java", "c"],
        "graphql" | "gql" => &["js"],
        _ => &[],
    };

    for alias in fallbacks {
        if let Some(syntax) = SYNTAX_SET
            .find_syntax_by_extension(alias)
            .or_else(|| SYNTAX_SET.find_syntax_by_token(alias))
        {
            return syntax;
        }
    }

    SYNTAX_SET.find_syntax_plain_text()
}

/// Highlight one line using an active `HighlightLines` state.
///
/// `SYNTAX_SET` is built with `load_defaults_newlines`, so grammars expect a
/// trailing `\n` to close single-line scopes such as `//` or `#` comments.
/// Passing a `\n`-terminated buffer and stripping the newline from the output
/// ranges keeps multi-line block comments intact while preventing single-line
/// comments from bleeding into subsequent lines.
fn highlight_line_with_state(
    highlighter: &mut HighlightLines<'_>,
    line: &str,
    fallback_style: Style,
) -> Vec<Span<'static>> {
    let mut with_nl = String::with_capacity(line.len() + 1);
    with_nl.push_str(line.trim_end_matches(['\r', '\n']));
    with_nl.push('\n');

    match highlighter.highlight_line(&with_nl, &SYNTAX_SET) {
        Ok(ranges) => syntect_ranges_to_spans(ranges),
        Err(_) => vec![Span::styled(
            line.trim_end_matches(['\r', '\n']).to_string(),
            fallback_style,
        )],
    }
}

/// Highlight a code block with syntax highlighting
pub(super) fn highlight_code(code: &str, lang: Option<&str>) -> Vec<Line<'static>> {
    highlight_code_lines(code, lang)
        .into_iter()
        .map(Line::from)
        .collect()
}

/// Highlight multi-line source code using a single stateful `HighlightLines`
/// instance so multi-line comments and strings stay accurate across lines.
pub fn highlight_code_lines(code: &str, ext_or_lang: Option<&str>) -> Vec<Vec<Span<'static>>> {
    let syntax = resolve_syntax(ext_or_lang);
    let mut highlighter = HighlightLines::new(syntax, &syntax_theme::VSCODE_DARK_PLUS);
    let fallback = Style::default().fg(code_fg());
    code.lines()
        .map(|line| highlight_line_with_state(&mut highlighter, line, fallback))
        .collect()
}

/// Highlight an explicit slice of code lines with a shared stateful highlighter.
/// Preserves a strict 1-to-1 correspondence with the input slice length.
pub fn highlight_lines_slice(lines: &[&str], ext_or_lang: Option<&str>) -> Vec<Vec<Span<'static>>> {
    let syntax = resolve_syntax(ext_or_lang);
    let mut highlighter = HighlightLines::new(syntax, &syntax_theme::VSCODE_DARK_PLUS);
    let fallback = Style::default().fg(code_fg());
    lines
        .iter()
        .map(|line| highlight_line_with_state(&mut highlighter, line, fallback))
        .collect()
}

/// Convert syntect ranges to spans, merging neighbours whose terminal style is
/// identical. Syntect emits one range per scope token, so code lines produced
/// ~3 bytes per span; each `Span` is ~56 bytes, which made span structs the
/// dominant cost (20 MB of 26 MB) of a long session's prepared body cache.
fn syntect_ranges_to_spans(ranges: Vec<(SynStyle, &str)>) -> Vec<Span<'static>> {
    let mut spans: Vec<Span<'static>> = Vec::with_capacity(ranges.len().min(8));
    for (style, raw_text) in ranges {
        let text = raw_text.trim_end_matches(['\r', '\n']);
        if text.is_empty() {
            continue;
        }
        let style = syntect_to_ratatui_style(style);
        if let Some(last) = spans.last_mut() {
            // Whitespace shows no foreground colour, so a whitespace run can
            // join either neighbour when background and modifiers match.
            let same_ink = last.style.bg == style.bg
                && last.style.add_modifier == style.add_modifier
                && last.style.sub_modifier == style.sub_modifier
                && last.style.underline_color == style.underline_color;
            if last.style == style || (same_ink && text.trim().is_empty()) {
                last.content.to_mut().push_str(text);
                continue;
            }
            if same_ink && last.content.trim().is_empty() {
                last.content.to_mut().push_str(text);
                last.style = style;
                continue;
            }
        }
        spans.push(Span::styled(text.to_string(), style));
    }
    spans.shrink_to_fit();
    spans
}

/// Convert syntect style to ratatui style (preserving italic & bold font styles).
fn syntect_to_ratatui_style(style: SynStyle) -> Style {
    let fg = rgb(style.foreground.r, style.foreground.g, style.foreground.b);
    let mut out = Style::default().fg(fg);
    if style.font_style.contains(SynFontStyle::ITALIC) {
        out = out.italic();
    }
    if style.font_style.contains(SynFontStyle::BOLD) {
        out = out.bold();
    }
    out
}

/// Highlight a single line of code (for diff display)
/// Returns styled spans for the line.
/// `ext` is the file extension or language name (e.g., "rs", "ts", "py", "js")
pub fn highlight_line(code: &str, ext: Option<&str>) -> Vec<Span<'static>> {
    let syntax = resolve_syntax(ext);
    let mut highlighter = HighlightLines::new(syntax, &syntax_theme::VSCODE_DARK_PLUS);
    highlight_line_with_state(&mut highlighter, code, Style::default())
}

/// Highlight a full file and return spans for specific line numbers (1-indexed)
/// Used for comparison logging with single-line approach
pub fn highlight_file_lines(
    content: &str,
    ext: Option<&str>,
    line_numbers: &[usize],
) -> Vec<(usize, Vec<Span<'static>>)> {
    let syntax = resolve_syntax(ext);
    let mut highlighter = HighlightLines::new(syntax, &syntax_theme::VSCODE_DARK_PLUS);

    let mut results = Vec::new();
    let fallback = Style::default().fg(code_fg());

    for (i, line) in content.lines().enumerate() {
        let line_num = i + 1; // 1-indexed
        let spans = highlight_line_with_state(&mut highlighter, line, fallback);
        if line_numbers.contains(&line_num) {
            results.push((line_num, spans));
        }
    }

    results
}

/// Placeholder for code blocks that are not visible
/// Used by lazy rendering to avoid highlighting off-screen code
pub(super) fn placeholder_code_block(code: &str, lang: Option<&str>) -> Vec<Line<'static>> {
    let line_count = code.lines().count();
    let lang_str = lang.unwrap_or("code");

    // Return placeholder lines that will be replaced when visible
    vec![Line::from(Span::styled(
        format!("  [{} block: {} lines]", lang_str, line_count),
        Style::default().fg(md_dim_color()).italic(),
    ))]
}

/// Check if two ranges overlap
pub(super) fn ranges_overlap(a: std::ops::Range<usize>, b: std::ops::Range<usize>) -> bool {
    a.start < b.end && b.start < a.end
}
