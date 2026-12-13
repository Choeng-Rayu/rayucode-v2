//! Unified structured diff engine shared across main chat, `Ctrl+O` transcript
//! details, File Changes Card, File Review Overlay (`Alt+R`), and side-pane
//! file diffs.
//!
//! Renders context-preserving hunks with aligned line numbers, stateful VS Code
//! Dark+ syntax highlighting, full-width theme-token row backgrounds
//! (`diff_added_bg` / `diff_removed_bg`), and code-token word-level highlights
//! (`diff_added_word_bg` / `diff_removed_word_bg`).

use super::markdown;
use crate::file_changes::FileChangeHunk;
use crate::message::ToolCall;
use crate::tui::ui::file_changes_card::{left_truncate_path, right_truncate_cells};
use crate::tui::ui::tools_ui;
use crate::tui::ui_diff::diff_file_path;
use ratatui::prelude::*;
use rayucode_tui_messages::{PreparedFileLink, PreparedToolToggle};
use rayucode_tui_style::theme::{
    self, border_color, diff_added_bg, diff_added_word_bg, diff_removed_bg, diff_removed_word_bg,
    dim_color, ensure_contrast_on_bg, error_color, file_link_color, success_color,
};
use similar::{ChangeTag, TextDiff};
use std::ops::Range;
use std::path::Path;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

/// Default inline diff fold threshold in main chat.
/// If `rows.len() == MAX_INLINE_DIFF_LINES + 1`, all 13 lines are shown directly
/// so a single trailing line is never hidden behind `+1 more line`.
pub(crate) const MAX_INLINE_DIFF_LINES: usize = 12;

/// Safety cap when a user clicks to expand a huge inline diff in main chat.
pub(crate) const MAX_EXPANDED_INLINE_DIFF_LINES: usize = 500;

/// Maximum fraction of changed bytes on a paired Del/Add line for word-level
/// diff highlights to remain visually clear rather than noisy.
const MAX_WORD_DIFF_CHANGE_RATIO: f32 = 0.45;

/// Skip word-level diffing on extremely long single lines (e.g. minified bundles).
const MAX_WORD_DIFF_LINE_BYTES: usize = 2000;

/// Maximum local file size to read when resolving exact 1-based line numbers
/// for an `edit` / `multiedit` hunk.
const MAX_LINE_ANCHOR_FILE_BYTES: u64 = 512 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StructuredDiffRowKind {
    Context,
    Add,
    Del,
    HunkHeader,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct StructuredDiffRow {
    pub old_line: Option<usize>,
    pub new_line: Option<usize>,
    pub kind: StructuredDiffRowKind,
    pub content: String,
    pub file_path: Option<String>,
}

/// Output of rendering an inline structured diff card for main chat or `Ctrl+O`.
#[derive(Clone, Debug, Default)]
pub(crate) struct RenderedInlineDiff {
    pub lines: Vec<Line<'static>>,
    /// Relative line indices (0-based within `lines`) for clickable file paths.
    pub file_links: Vec<PreparedFileLink>,
    /// Relative line index for clickable expand/collapse toggle row, if emitted.
    pub toggle: Option<PreparedToolToggle>,
}

/// Build context-preserving structured diff rows from `(old, new)` text.
pub(crate) fn rows_from_strings(
    old: &str,
    new: &str,
    context_lines: usize,
    file_path: Option<&str>,
    base_old_line: usize,
    base_new_line: usize,
) -> Vec<StructuredDiffRow> {
    let diff = TextDiff::from_lines(old, new);
    let groups = diff.grouped_ops(context_lines);
    let mut rows = Vec::new();
    let fp = file_path.map(str::to_string);

    for (group_idx, group) in groups.iter().enumerate() {
        if group_idx > 0 {
            rows.push(StructuredDiffRow {
                old_line: None,
                new_line: None,
                kind: StructuredDiffRowKind::HunkHeader,
                content: "…".to_string(),
                file_path: fp.clone(),
            });
        }
        for op in group {
            for change in diff.iter_changes(op) {
                let raw = change.value();
                let content = raw
                    .strip_suffix("\r\n")
                    .or_else(|| raw.strip_suffix('\n'))
                    .unwrap_or(raw)
                    .to_string();
                let old_line = change.old_index().map(|i| base_old_line + i);
                let new_line = change.new_index().map(|i| base_new_line + i);
                let kind = match change.tag() {
                    ChangeTag::Equal => StructuredDiffRowKind::Context,
                    ChangeTag::Delete => StructuredDiffRowKind::Del,
                    ChangeTag::Insert => StructuredDiffRowKind::Add,
                };
                rows.push(StructuredDiffRow {
                    old_line,
                    new_line,
                    kind,
                    content,
                    file_path: fp.clone(),
                });
            }
        }
    }

    rows
}

fn parse_usize(raw: &str) -> Option<usize> {
    let Ok(value) = raw.parse::<usize>() else {
        return None;
    };
    Some(value)
}

/// Read a local anchor file (≤ 512 KiB) once so `edit` / `multiedit` hunks
/// can resolve 1-based line numbers without repeating disk I/O.
fn read_anchor_file(file_path: &str, working_dir: Option<&Path>) -> Option<String> {
    let candidate = Path::new(file_path);
    let resolved = if candidate.is_absolute() {
        candidate.to_path_buf()
    } else if let Some(dir) = working_dir {
        dir.join(candidate)
    } else {
        candidate.to_path_buf()
    };
    let Ok(meta) = std::fs::metadata(&resolved) else {
        return None;
    };
    if !meta.is_file() || meta.len() > MAX_LINE_ANCHOR_FILE_BYTES {
        return None;
    }
    let Ok(content) = std::fs::read_to_string(&resolved) else {
        return None;
    };
    Some(content)
}

/// Resolve the 1-based starting line of `needle` inside pre-loaded file text.
fn locate_base_line_in_text(content: &str, needle: &str) -> Option<usize> {
    if needle.is_empty() {
        return None;
    }
    if let Some(byte_idx) = content.find(needle) {
        return Some(content[..byte_idx].bytes().filter(|&b| b == b'\n').count() + 1);
    }
    // Fallback when line endings differ (`\r\n` vs `\n`): match first non-empty trimmed line.
    let first_line = needle.lines().find(|l| !l.trim().is_empty())?.trim();
    content
        .lines()
        .position(|l| l.trim() == first_line)
        .map(|idx| idx + 1)
}

/// Parse a `@@ -old_start[,old_len] +new_start[,new_len] @@` unified diff header.
fn parse_hunk_header_starts(line: &str) -> Option<(usize, usize)> {
    let rest = line.trim().strip_prefix("@@")?;
    let (coords, _) = rest.split_once("@@")?;
    let mut old_start = None;
    let mut new_start = None;
    for part in coords.split_whitespace() {
        if let Some(old) = part.strip_prefix('-') {
            old_start = parse_usize(old.split(',').next()?);
        } else if let Some(new) = part.strip_prefix('+') {
            new_start = parse_usize(new.split(',').next()?);
        }
    }
    Some((old_start.unwrap_or(1), new_start.unwrap_or(1)))
}

/// Parse unified diff, `apply_patch`, or Rayu numbered diff output while
/// preserving context lines and tracking file boundaries + line numbers.
pub(crate) fn rows_from_unified_diff(
    content: &str,
    default_file_path: Option<&str>,
) -> Vec<StructuredDiffRow> {
    let mut rows = Vec::new();
    let mut current_file = default_file_path.map(str::to_string);
    let mut in_hunk = false;
    let mut old_ln: Option<usize> = None;
    let mut new_ln: Option<usize> = None;

    for raw_line in content.lines() {
        let trimmed = raw_line.trim();
        if trimmed == "*** Begin Patch" || trimmed == "*** End Patch" {
            continue;
        }
        let can_be_file_header = !raw_line.starts_with(' ')
            && (!in_hunk
                || raw_line.starts_with("*** ")
                || raw_line.starts_with("+++ ")
                || raw_line.starts_with("--- "));
        if can_be_file_header && let Some(path) = diff_file_path(raw_line) {
            current_file = Some(path);
            in_hunk = false;
            old_ln = None;
            new_ln = None;
            continue;
        }
        if trimmed.starts_with("diff --git ")
            || trimmed.starts_with("index ")
            || trimmed.starts_with("\\ No newline")
            || trimmed.starts_with("*** Move to: ")
        {
            continue;
        }
        if trimmed.starts_with("@@") {
            in_hunk = true;
            if let Some((o, n)) = parse_hunk_header_starts(trimmed) {
                old_ln = Some(o);
                new_ln = Some(n);
            } else {
                old_ln = None;
                new_ln = None;
            }
            if !rows.is_empty() {
                rows.push(StructuredDiffRow {
                    old_line: None,
                    new_line: None,
                    kind: StructuredDiffRowKind::HunkHeader,
                    content: trimmed.to_string(),
                    file_path: current_file.clone(),
                });
            }
            continue;
        }

        // Numbered tool summary format (`42+ code` / `42- code`) only applies
        // outside unified `@@ ... @@` hunks so indented context lines such as
        // ` 1+ 2` inside a hunk stay `Context` rows.
        if !in_hunk {
            let numbered = raw_line.trim_start();
            let digits = numbered.bytes().take_while(u8::is_ascii_digit).count();
            if digits > 0 {
                let rest = &numbered[digits..];
                if let Some(code) = rest.strip_prefix("+ ") {
                    let n = parse_usize(&numbered[..digits]);
                    rows.push(StructuredDiffRow {
                        old_line: None,
                        new_line: n,
                        kind: StructuredDiffRowKind::Add,
                        content: code.to_string(),
                        file_path: current_file.clone(),
                    });
                    continue;
                }
                if let Some(code) = rest.strip_prefix("- ") {
                    let o = parse_usize(&numbered[..digits]);
                    rows.push(StructuredDiffRow {
                        old_line: o,
                        new_line: None,
                        kind: StructuredDiffRowKind::Del,
                        content: code.to_string(),
                        file_path: current_file.clone(),
                    });
                    continue;
                }
            }
        }

        if let Some(rest) = raw_line.strip_prefix('+')
            && !raw_line.starts_with("+++")
        {
            let line_no = new_ln;
            if let Some(n) = new_ln.as_mut() {
                *n += 1;
            }
            rows.push(StructuredDiffRow {
                old_line: None,
                new_line: line_no,
                kind: StructuredDiffRowKind::Add,
                content: rest.to_string(),
                file_path: current_file.clone(),
            });
            continue;
        }
        if let Some(rest) = raw_line.strip_prefix('-')
            && !raw_line.starts_with("---")
        {
            let line_no = old_ln;
            if let Some(o) = old_ln.as_mut() {
                *o += 1;
            }
            rows.push(StructuredDiffRow {
                old_line: line_no,
                new_line: None,
                kind: StructuredDiffRowKind::Del,
                content: rest.to_string(),
                file_path: current_file.clone(),
            });
            continue;
        }
        if in_hunk && let Some(rest) = raw_line.strip_prefix(' ') {
            let o = old_ln;
            let n = new_ln;
            if let Some(v) = old_ln.as_mut() {
                *v += 1;
            }
            if let Some(v) = new_ln.as_mut() {
                *v += 1;
            }
            rows.push(StructuredDiffRow {
                old_line: o,
                new_line: n,
                kind: StructuredDiffRowKind::Context,
                content: rest.to_string(),
                file_path: current_file.clone(),
            });
        }
    }

    // Trim trailing bare hunk separators if nothing followed them.
    while rows
        .last()
        .is_some_and(|r| r.kind == StructuredDiffRowKind::HunkHeader)
    {
        rows.pop();
    }

    rows
}

/// Convert `FileChangeHunk` slices (File Changes Card / Review Overlay) into
/// `StructuredDiffRow`s with exact line numbers and context lines.
pub(crate) fn rows_from_file_change_hunks(
    hunks: &[FileChangeHunk],
    file_path: Option<&str>,
) -> Vec<StructuredDiffRow> {
    let mut rows = Vec::new();
    let fp = file_path.map(str::to_string);

    for hunk in hunks {
        rows.push(StructuredDiffRow {
            old_line: None,
            new_line: None,
            kind: StructuredDiffRowKind::HunkHeader,
            content: hunk.header.clone(),
            file_path: fp.clone(),
        });
        let mut old_ln = hunk.old_start;
        let mut new_ln = hunk.new_start;
        for raw in &hunk.lines {
            let clean = raw.trim_end_matches(['\r', '\n']);
            if let Some(rest) = clean.strip_prefix('+') {
                rows.push(StructuredDiffRow {
                    old_line: None,
                    new_line: Some(new_ln),
                    kind: StructuredDiffRowKind::Add,
                    content: rest.to_string(),
                    file_path: fp.clone(),
                });
                new_ln += 1;
            } else if let Some(rest) = clean.strip_prefix('-') {
                rows.push(StructuredDiffRow {
                    old_line: Some(old_ln),
                    new_line: None,
                    kind: StructuredDiffRowKind::Del,
                    content: rest.to_string(),
                    file_path: fp.clone(),
                });
                old_ln += 1;
            } else if let Some(rest) = clean.strip_prefix(' ') {
                rows.push(StructuredDiffRow {
                    old_line: Some(old_ln),
                    new_line: Some(new_ln),
                    kind: StructuredDiffRowKind::Context,
                    content: rest.to_string(),
                    file_path: fp.clone(),
                });
                old_ln += 1;
                new_ln += 1;
            } else {
                rows.push(StructuredDiffRow {
                    old_line: None,
                    new_line: None,
                    kind: StructuredDiffRowKind::HunkHeader,
                    content: clean.to_string(),
                    file_path: fp.clone(),
                });
            }
        }
    }

    rows
}

/// Extract structured diff rows for an edit/write/patch/multiedit tool call.
///
/// Prefers structured `tool.input` for `edit` / `multiedit` / `write` /
/// `notebook_edit` so surrounding context lines and real file line numbers are
/// preserved, and parses unified/apply_patch text for `patch` / `apply_patch`.
pub(crate) fn structured_diff_rows_for_tool(
    tool: &ToolCall,
    content: &str,
    working_dir: Option<&Path>,
) -> Vec<StructuredDiffRow> {
    let default_path = tools_ui::transcript::edit_tool_file_path(tool);
    let kind = tools_ui::edit_render_name(&tool.name, &tool.input);

    let rows = match kind {
        "edit" => {
            let old = tool
                .input
                .get("old_string")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let new = tool
                .input
                .get("new_string")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if old.is_empty() && new.is_empty() {
                Vec::new()
            } else {
                let anchor_text = default_path
                    .as_deref()
                    .and_then(|p| read_anchor_file(p, working_dir));
                let base = anchor_text
                    .as_deref()
                    .and_then(|text| {
                        locate_base_line_in_text(text, new)
                            .or_else(|| locate_base_line_in_text(text, old))
                    })
                    .unwrap_or(1);
                rows_from_strings(old, new, 2, default_path.as_deref(), base, base)
            }
        }
        "multiedit" => {
            let mut all = Vec::new();
            if let Some(edits) = tool.input.get("edits").and_then(|v| v.as_array()) {
                let anchor_text = default_path
                    .as_deref()
                    .and_then(|p| read_anchor_file(p, working_dir));
                for edit in edits {
                    let old = edit
                        .get("old_string")
                        .and_then(|v| v.as_str())
                        .unwrap_or("");
                    let new = edit
                        .get("new_string")
                        .and_then(|v| v.as_str())
                        .unwrap_or("");
                    if old.is_empty() && new.is_empty() {
                        continue;
                    }
                    let base = anchor_text
                        .as_deref()
                        .and_then(|text| {
                            locate_base_line_in_text(text, new)
                                .or_else(|| locate_base_line_in_text(text, old))
                        })
                        .unwrap_or(1);
                    let hunk_rows =
                        rows_from_strings(old, new, 2, default_path.as_deref(), base, base);
                    if !hunk_rows.is_empty() {
                        if !all.is_empty() {
                            all.push(StructuredDiffRow {
                                old_line: None,
                                new_line: None,
                                kind: StructuredDiffRowKind::HunkHeader,
                                content: "…".to_string(),
                                file_path: default_path.clone(),
                            });
                        }
                        all.extend(hunk_rows);
                    }
                }
            }
            all
        }
        "write" => {
            let text = tool
                .input
                .get("content")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if text.is_empty() {
                Vec::new()
            } else {
                rows_from_strings("", text, 0, default_path.as_deref(), 1, 1)
            }
        }
        "patch" | "apply_patch" => {
            let patch_text = tool
                .input
                .get("patch_text")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let parsed = rows_from_unified_diff(patch_text, default_path.as_deref());
            if parsed.is_empty() {
                rows_from_unified_diff(content, default_path.as_deref())
            } else {
                parsed
            }
        }
        "notebook_edit" => {
            let edit_mode = tool
                .input
                .get("edit_mode")
                .and_then(|v| v.as_str())
                .unwrap_or("replace");
            if edit_mode.trim().eq_ignore_ascii_case("delete") {
                Vec::new()
            } else {
                let new_source = tool
                    .input
                    .get("new_source")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                rows_from_strings("", new_source, 0, default_path.as_deref(), 1, 1)
            }
        }
        _ => Vec::new(),
    };

    if !rows.is_empty() {
        return rows;
    }

    rows_from_unified_diff(content, default_path.as_deref())
}

// ============================================================================
// Word-level diffing
// ============================================================================

/// Split source text into code-aware tokens preserving exact byte slices:
/// - word runs (`alphanumeric` / `_`)
/// - whitespace runs
/// - individual punctuation / symbol characters
fn tokenize_for_word_diff(s: &str) -> Vec<&str> {
    let mut tokens = Vec::new();
    let mut i = 0;
    while let Some(ch) = s[i..].chars().next() {
        let start = i;
        if ch.is_alphanumeric() || ch == '_' {
            i += ch.len_utf8();
            while let Some(next) = s[i..].chars().next() {
                if next.is_alphanumeric() || next == '_' {
                    i += next.len_utf8();
                } else {
                    break;
                }
            }
        } else if ch.is_whitespace() {
            i += ch.len_utf8();
            while let Some(next) = s[i..].chars().next() {
                if next.is_whitespace() {
                    i += next.len_utf8();
                } else {
                    break;
                }
            }
        } else {
            i += ch.len_utf8();
        }
        tokens.push(&s[start..i]);
    }
    tokens
}

fn push_merged_range(ranges: &mut Vec<Range<usize>>, start: usize, end: usize) {
    if start >= end {
        return;
    }
    if let Some(last) = ranges.last_mut()
        && last.end == start
    {
        last.end = end;
        return;
    }
    ranges.push(start..end);
}

/// Changed byte ranges `(old_ranges, new_ranges)` for a paired `(Del, Add)` line.
pub(crate) type WordDiffPair = (Vec<Range<usize>>, Vec<Range<usize>>);

/// Compute changed byte ranges for a paired `(old_line, new_line)` when the
/// change is localized (changed fraction ≤ `MAX_WORD_DIFF_CHANGE_RATIO`).
pub(crate) fn compute_word_diff_ranges(old: &str, new: &str) -> Option<WordDiffPair> {
    if old.is_empty()
        || new.is_empty()
        || old == new
        || old.len() > MAX_WORD_DIFF_LINE_BYTES
        || new.len() > MAX_WORD_DIFF_LINE_BYTES
    {
        return None;
    }

    let old_tokens = tokenize_for_word_diff(old);
    let new_tokens = tokenize_for_word_diff(new);
    let diff = TextDiff::from_slices(&old_tokens, &new_tokens);

    let mut old_ranges: Vec<Range<usize>> = Vec::new();
    let mut new_ranges: Vec<Range<usize>> = Vec::new();
    let mut old_byte = 0usize;
    let mut new_byte = 0usize;
    let mut changed_bytes = 0usize;

    for change in diff.iter_all_changes() {
        let len = change.value().len();
        match change.tag() {
            ChangeTag::Equal => {
                old_byte += len;
                new_byte += len;
            }
            ChangeTag::Delete => {
                push_merged_range(&mut old_ranges, old_byte, old_byte + len);
                old_byte += len;
                changed_bytes += len;
            }
            ChangeTag::Insert => {
                push_merged_range(&mut new_ranges, new_byte, new_byte + len);
                new_byte += len;
                changed_bytes += len;
            }
        }
    }

    if old_ranges.is_empty() && new_ranges.is_empty() {
        return None;
    }

    let total_bytes = old.len().saturating_add(new.len()).max(1);
    if (changed_bytes as f32 / total_bytes as f32) > MAX_WORD_DIFF_CHANGE_RATIO {
        return None;
    }

    Some((old_ranges, new_ranges))
}

/// Pair adjacent `Del` and `Add` runs (`min(dels.len(), adds.len())`, matching
/// `rayu-cli`'s `StructuredDiff/Fallback.tsx`) and compute per-row word-diff
/// byte ranges for any slice of diff rows.
pub(crate) fn pair_word_diffs<T>(
    items: &[T],
    is_del: impl Fn(&T) -> bool,
    is_add: impl Fn(&T) -> bool,
    text: impl Fn(&T) -> &str,
) -> Vec<Vec<Range<usize>>> {
    let mut result: Vec<Vec<Range<usize>>> = vec![Vec::new(); items.len()];
    let mut i = 0;
    while i < items.len() {
        if !is_del(&items[i]) {
            i += 1;
            continue;
        }
        let del_start = i;
        while i < items.len() && is_del(&items[i]) {
            i += 1;
        }
        let del_end = i;

        let add_start = i;
        while i < items.len() && is_add(&items[i]) {
            i += 1;
        }
        let add_end = i;

        let pair_count = (del_end - del_start).min(add_end - add_start);
        for offset in 0..pair_count {
            let del_idx = del_start + offset;
            let add_idx = add_start + offset;
            if let Some((del_ranges, add_ranges)) =
                compute_word_diff_ranges(text(&items[del_idx]), text(&items[add_idx]))
            {
                result[del_idx] = del_ranges;
                result[add_idx] = add_ranges;
            }
        }
    }
    result
}

/// Pair adjacent `Del` and `Add` runs in `StructuredDiffRow` slices.
pub(crate) fn compute_word_diff_map(rows: &[StructuredDiffRow]) -> Vec<Vec<Range<usize>>> {
    pair_word_diffs(
        rows,
        |r| r.kind == StructuredDiffRowKind::Del,
        |r| r.kind == StructuredDiffRowKind::Add,
        |r| r.content.as_str(),
    )
}

// ============================================================================
// Syntax highlighting + theme-aware diff background & word overlay
// ============================================================================

/// Highlight all rows using dual stateful highlighters per file (one tracking
/// the `old` state = Context+Del, one tracking the `new` state = Context+Add)
/// so multi-line comments and strings never corrupt across deleted/added lines.
fn highlight_structured_rows(
    rows: &[StructuredDiffRow],
    default_ext: Option<&str>,
) -> Vec<Vec<Span<'static>>> {
    let mut out: Vec<Vec<Span<'static>>> = vec![Vec::new(); rows.len()];

    // Partition indices into contiguous file runs so multi-file patches reset syntax state.
    let mut start = 0;
    while start < rows.len() {
        let run_file = rows[start].file_path.as_deref();
        let mut end = start + 1;
        while end < rows.len() && rows[end].file_path.as_deref() == run_file {
            end += 1;
        }

        let ext = run_file
            .and_then(|p| Path::new(p).extension().and_then(|e| e.to_str()))
            .or(default_ext);

        let mut old_indices = Vec::new();
        let mut old_lines = Vec::new();
        let mut new_indices = Vec::new();
        let mut new_lines = Vec::new();

        for (idx, row) in rows.iter().enumerate().take(end).skip(start) {
            match row.kind {
                StructuredDiffRowKind::Del => {
                    old_indices.push(idx);
                    old_lines.push(row.content.as_str());
                }
                StructuredDiffRowKind::Add => {
                    new_indices.push(idx);
                    new_lines.push(row.content.as_str());
                }
                StructuredDiffRowKind::Context => {
                    old_indices.push(idx);
                    old_lines.push(row.content.as_str());
                    new_indices.push(idx);
                    new_lines.push(row.content.as_str());
                }
                StructuredDiffRowKind::HunkHeader => {}
            }
        }

        let old_hl = markdown::highlight_lines_slice(&old_lines, ext);
        for (idx, spans) in old_indices.into_iter().zip(old_hl) {
            if rows[idx].kind == StructuredDiffRowKind::Del {
                out[idx] = spans;
            }
        }

        let new_hl = markdown::highlight_lines_slice(&new_lines, ext);
        for (idx, spans) in new_indices.into_iter().zip(new_hl) {
            out[idx] = spans;
        }

        start = end;
    }

    out
}

/// Apply a diff row background (`row_bg`) and optional word-level highlight
/// ranges (`word_bg`) onto syntax-highlighted spans, guaranteeing WCAG ≥ 4.5:1
/// foreground contrast on every emitted span.
pub(crate) fn apply_diff_styling_to_spans(
    spans: Vec<Span<'static>>,
    row_bg: Option<Color>,
    word_bg: Option<Color>,
    word_ranges: &[Range<usize>],
) -> Vec<Span<'static>> {
    let default_fg = Color::Rgb(212, 212, 212);
    if row_bg.is_none() && (word_bg.is_none() || word_ranges.is_empty()) {
        return spans;
    }

    let style_segment = |base: Style, bg: Option<Color>, emphasize: bool| -> Style {
        let mut st = base;
        if let Some(bg_color) = bg {
            let fg = base.fg.unwrap_or(default_fg);
            let safe_fg = ensure_contrast_on_bg(fg, bg_color, 4.5);
            st = st.fg(safe_fg).bg(bg_color);
        }
        if emphasize {
            st = st.add_modifier(Modifier::BOLD);
        }
        st
    };

    if word_bg.is_none() || word_ranges.is_empty() {
        return spans
            .into_iter()
            .map(|span| {
                let st = style_segment(span.style, row_bg, false);
                Span::styled(span.content, st)
            })
            .collect();
    }

    let mut out = Vec::with_capacity(spans.len() + word_ranges.len() * 2);
    let mut byte_pos = 0usize;

    for span in spans {
        let text = span.content.as_ref();
        let span_start = byte_pos;
        let span_end = byte_pos + text.len();
        byte_pos = span_end;

        if text.is_empty() {
            continue;
        }

        let mut cursor = span_start;
        for range in word_ranges {
            if range.end <= cursor {
                continue;
            }
            if range.start >= span_end {
                break;
            }
            let hi_start = range.start.max(cursor);
            let hi_end = range.end.min(span_end);
            if hi_start > cursor {
                let rel_a = cursor - span_start;
                let rel_b = hi_start - span_start;
                if text.is_char_boundary(rel_a) && text.is_char_boundary(rel_b) {
                    out.push(Span::styled(
                        text[rel_a..rel_b].to_string(),
                        style_segment(span.style, row_bg, false),
                    ));
                }
            }
            if hi_end > hi_start {
                let rel_a = hi_start - span_start;
                let rel_b = hi_end - span_start;
                if text.is_char_boundary(rel_a) && text.is_char_boundary(rel_b) {
                    out.push(Span::styled(
                        text[rel_a..rel_b].to_string(),
                        style_segment(span.style, word_bg, true),
                    ));
                }
            }
            cursor = hi_end;
        }
        if cursor < span_end {
            let rel_a = cursor - span_start;
            if text.is_char_boundary(rel_a) {
                out.push(Span::styled(
                    text[rel_a..].to_string(),
                    style_segment(span.style, row_bg, false),
                ));
            }
        }
    }

    out
}

/// Convenience helper for surfaces (such as the lazy side-pane diff viewer)
/// that style one diff row at a time with theme row bg + optional word ranges.
pub(crate) fn style_diff_code_spans(
    code: &str,
    file_ext: Option<&str>,
    kind: StructuredDiffRowKind,
    word_ranges: &[Range<usize>],
) -> Vec<Span<'static>> {
    let highlighted = markdown::highlight_line(code, file_ext);
    let (row_bg, word_bg) = match kind {
        StructuredDiffRowKind::Add => (Some(diff_added_bg()), Some(diff_added_word_bg())),
        StructuredDiffRowKind::Del => (Some(diff_removed_bg()), Some(diff_removed_word_bg())),
        StructuredDiffRowKind::Context | StructuredDiffRowKind::HunkHeader => (None, None),
    };
    apply_diff_styling_to_spans(highlighted, row_bg, word_bg, word_ranges)
}

mod render;
pub(crate) use render::{
    pad_spans_with_bg, render_hunk_lines, render_inline_structured_diff, wrap_spans_to_cell_width,
    wrapped_cell_row_count,
};

#[cfg(test)]
mod tests;
