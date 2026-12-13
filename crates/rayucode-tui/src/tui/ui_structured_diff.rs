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
    let meta = std::fs::metadata(&resolved).ok()?;
    if !meta.is_file() || meta.len() > MAX_LINE_ANCHOR_FILE_BYTES {
        return None;
    }
    std::fs::read_to_string(&resolved).ok()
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
            old_start = old.split(',').next()?.parse::<usize>().ok();
        } else if let Some(new) = part.strip_prefix('+') {
            new_start = new.split(',').next()?.parse::<usize>().ok();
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
                    let n = numbered[..digits].parse::<usize>().ok();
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
                    let o = numbered[..digits].parse::<usize>().ok();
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
    let default_path = tools_ui::edit_tool_file_path(tool);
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
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let ch = s[i..].chars().next().unwrap();
        let start = i;
        if ch.is_alphanumeric() || ch == '_' {
            i += ch.len_utf8();
            while i < bytes.len() {
                let next = s[i..].chars().next().unwrap();
                if next.is_alphanumeric() || next == '_' {
                    i += next.len_utf8();
                } else {
                    break;
                }
            }
        } else if ch.is_whitespace() {
            i += ch.len_utf8();
            while i < bytes.len() {
                let next = s[i..].chars().next().unwrap();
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

/// Split styled spans into display-cell chunks of at most `max_width` cells.
/// Keeps every output visual row strictly `<= max_width` display cells.
pub(crate) fn wrap_spans_to_cell_width(
    spans: &[Span<'static>],
    max_width: usize,
) -> Vec<Vec<Span<'static>>> {
    if max_width == 0 {
        return vec![Vec::new()];
    }
    if spans.is_empty() {
        return vec![Vec::new()];
    }

    let mut rows: Vec<Vec<Span<'static>>> = Vec::new();
    let mut current: Vec<Span<'static>> = Vec::new();
    let mut current_width = 0usize;

    for span in spans {
        let style = span.style;
        let mut buf = String::new();
        for ch in span.content.chars() {
            // Expand tabs cleanly to 4 spaces so cell width is deterministic.
            if ch == '\t' {
                for _ in 0..4 {
                    if current_width + 1 > max_width && current_width > 0 {
                        if !buf.is_empty() {
                            current.push(Span::styled(std::mem::take(&mut buf), style));
                        }
                        rows.push(std::mem::take(&mut current));
                        current_width = 0;
                    }
                    buf.push(' ');
                    current_width += 1;
                }
                continue;
            }
            let ch_w = UnicodeWidthChar::width(ch).unwrap_or(0);
            if current_width + ch_w > max_width && current_width > 0 {
                if !buf.is_empty() {
                    current.push(Span::styled(std::mem::take(&mut buf), style));
                }
                rows.push(std::mem::take(&mut current));
                current_width = 0;
            }
            buf.push(ch);
            current_width += ch_w;
        }
        if !buf.is_empty() {
            current.push(Span::styled(buf, style));
        }
    }

    if !current.is_empty() || rows.is_empty() {
        rows.push(current);
    }

    rows
}

/// Exact number of visual rows `wrap_spans_to_cell_width` will emit for `text`
/// at `max_width` display cells (expanding `\t` to 4 spaces).
pub(crate) fn wrapped_cell_row_count(text: &str, max_width: usize) -> usize {
    if max_width == 0 || text.is_empty() {
        return 1;
    }
    let mut rows = 1usize;
    let mut current_width = 0usize;
    for ch in text.chars() {
        if ch == '\t' {
            for _ in 0..4 {
                if current_width + 1 > max_width && current_width > 0 {
                    rows += 1;
                    current_width = 0;
                }
                current_width += 1;
            }
            continue;
        }
        let ch_w = UnicodeWidthChar::width(ch).unwrap_or(0);
        if current_width + ch_w > max_width && current_width > 0 {
            rows += 1;
            current_width = 0;
        }
        current_width += ch_w;
    }
    rows
}

fn spans_width(spans: &[Span<'_>]) -> usize {
    spans
        .iter()
        .map(|s| UnicodeWidthStr::width(s.content.as_ref()))
        .sum()
}

/// Pad a span list with background-colored spaces up to `target_width` cells.
pub(crate) fn pad_spans_with_bg(spans: &mut Vec<Span<'static>>, target_width: usize, bg: Color) {
    let used = spans_width(spans);
    if used < target_width {
        spans.push(Span::styled(
            " ".repeat(target_width - used),
            Style::default().bg(bg),
        ));
    }
}

fn expand_span_tabs(spans: Vec<Span<'static>>) -> Vec<Span<'static>> {
    spans
        .into_iter()
        .map(|span| {
            if span.content.contains('\t') {
                Span::styled(span.content.replace('\t', "    "), span.style)
            } else {
                span
            }
        })
        .collect()
}

/// Render unified hunk rows (for File Review Overlay and File Changes Card)
/// with stateful VS Code syntax highlighting, theme row backgrounds, and
/// word-level diff highlights.
pub(crate) fn render_hunk_lines(
    rows: &[StructuredDiffRow],
    file_ext: Option<&str>,
    dual_gutter: bool,
    fill_width: Option<usize>,
) -> Vec<Line<'static>> {
    if rows.is_empty() {
        return Vec::new();
    }

    let max_line = rows
        .iter()
        .filter_map(|r| r.old_line.max(r.new_line))
        .max()
        .unwrap_or(1);
    let num_w = max_line.to_string().len().max(3);
    let blank_num = " ".repeat(num_w);

    let highlighted = highlight_structured_rows(rows, file_ext);
    let word_diffs = compute_word_diff_map(rows);
    let mut out = Vec::with_capacity(rows.len());

    for ((row, hl_spans), word_ranges) in rows.iter().zip(highlighted).zip(word_diffs) {
        match row.kind {
            StructuredDiffRowKind::HunkHeader => {
                out.push(Line::from(Span::styled(
                    row.content.clone(),
                    Style::default()
                        .fg(file_link_color())
                        .add_modifier(Modifier::BOLD),
                )));
            }
            StructuredDiffRowKind::Context => {
                let prefix = if dual_gutter {
                    let o = row
                        .old_line
                        .map(|n| format!("{n:>num_w$}"))
                        .unwrap_or_else(|| blank_num.clone());
                    let n = row
                        .new_line
                        .map(|n| format!("{n:>num_w$}"))
                        .unwrap_or_else(|| blank_num.clone());
                    format!("{o} {n} │  ")
                } else {
                    "  ".to_string()
                };
                let mut spans = vec![Span::styled(prefix, Style::default().fg(dim_color()))];
                spans.extend(expand_span_tabs(hl_spans));
                out.push(Line::from(spans));
            }
            StructuredDiffRowKind::Add | StructuredDiffRowKind::Del => {
                let (bg, word_bg, sign_color, prefix) = if row.kind == StructuredDiffRowKind::Add {
                    let p = if dual_gutter {
                        let n = row
                            .new_line
                            .map(|n| format!("{n:>num_w$}"))
                            .unwrap_or_else(|| blank_num.clone());
                        format!("{blank_num} {n} │+ ")
                    } else {
                        "+ ".to_string()
                    };
                    (diff_added_bg(), diff_added_word_bg(), success_color(), p)
                } else {
                    let p = if dual_gutter {
                        let o = row
                            .old_line
                            .map(|n| format!("{n:>num_w$}"))
                            .unwrap_or_else(|| blank_num.clone());
                        format!("{o} {blank_num} │- ")
                    } else {
                        "- ".to_string()
                    };
                    (diff_removed_bg(), diff_removed_word_bg(), error_color(), p)
                };
                let gutter_fg = ensure_contrast_on_bg(sign_color, bg, 4.5);
                let mut spans = vec![Span::styled(
                    prefix,
                    Style::default().fg(gutter_fg).bg(bg).bold(),
                )];
                spans.extend(expand_span_tabs(apply_diff_styling_to_spans(
                    hl_spans,
                    Some(bg),
                    Some(word_bg),
                    &word_ranges,
                )));
                if let Some(target_w) = fill_width {
                    pad_spans_with_bg(&mut spans, target_w, bg);
                }
                out.push(Line::from(spans));
            }
        }
    }

    out
}

/// Render a framed inline structured diff card for main chat and `Ctrl+O`.
///
/// Emits:
/// - `  ╭─ <clickable file path> · +A -D`
/// - Context + Del + Add lines with aligned line numbers, VS Code syntax
///   colors, full-width theme row backgrounds, word-level diff highlights, and
///   wrapped continuation rows (`  │    ↪ `) that stay strictly within
///   `row_width` display cells.
/// - Clickable `… +N more lines (click to expand · ctrl+o)` or `▾ collapse diff`
///   row when foldable and `tool_key` is provided.
/// - `  ╰─`
#[allow(clippy::too_many_arguments)]
pub(crate) fn render_inline_structured_diff(
    rows: &[StructuredDiffRow],
    default_file_path: Option<&str>,
    row_width: usize,
    indent: &str,
    fold_limit: Option<usize>,
    tool_key: Option<&str>,
    is_expanded: bool,
) -> RenderedInlineDiff {
    if rows.is_empty() || row_width < 12 {
        return RenderedInlineDiff::default();
    }

    let width = row_width;
    let border_st = Style::default().fg(border_color());
    let dim_st = Style::default().fg(dim_color());
    let add_fg = success_color();
    let del_fg = error_color();

    let default_ext =
        default_file_path.and_then(|p| Path::new(p).extension().and_then(|e| e.to_str()));

    let total_rows = rows.len();
    let (visible_count, hidden_count, hit_safety_cap) = if let Some(limit) = fold_limit {
        if total_rows > limit + 1 {
            (limit, total_rows - limit, false)
        } else {
            (total_rows, 0, false)
        }
    } else if is_expanded && total_rows > MAX_EXPANDED_INLINE_DIFF_LINES {
        (
            MAX_EXPANDED_INLINE_DIFF_LINES,
            total_rows - MAX_EXPANDED_INLINE_DIFF_LINES,
            true,
        )
    } else {
        (total_rows, 0, false)
    };

    let visible_rows = &rows[..visible_count];

    // Compute counts per file across ALL rows so header stats are always exact.
    let total_adds = rows
        .iter()
        .filter(|r| r.kind == StructuredDiffRowKind::Add)
        .count();
    let total_dels = rows
        .iter()
        .filter(|r| r.kind == StructuredDiffRowKind::Del)
        .count();

    let max_line_num = visible_rows
        .iter()
        .filter_map(|r| r.new_line.or(r.old_line))
        .max()
        .unwrap_or(1);
    let has_any_line_num = visible_rows
        .iter()
        .any(|r| r.new_line.is_some() || r.old_line.is_some());
    let num_w = if has_any_line_num {
        max_line_num.to_string().len().max(2)
    } else {
        0
    };

    let highlighted = highlight_structured_rows(visible_rows, default_ext);
    let word_diffs = compute_word_diff_map(visible_rows);

    let mut out = RenderedInlineDiff::default();

    // Helper to emit a `╭─ path · +A -D` (or `├─ path`) header with clickable path link.
    let emit_file_header = |out: &mut RenderedInlineDiff,
                            corner: &str,
                            path: &str,
                            counts: Option<(usize, usize)>,
                            target_line: Option<usize>| {
        let line_idx = out.lines.len();
        let prefix = format!("{indent}{corner}─ ");
        let prefix_w = UnicodeWidthStr::width(prefix.as_str());
        let suffix = counts
            .map(|(a, d)| format!(" · +{a} -{d}"))
            .unwrap_or_default();
        let suffix_w = UnicodeWidthStr::width(suffix.as_str());
        // Drop the `+A -D` stats suffix when the pane is too narrow to keep a
        // readable filename segment without exceeding `width`.
        let show_counts = counts.filter(|_| prefix_w + suffix_w + 6 <= width);
        let used_suffix_w = if show_counts.is_some() { suffix_w } else { 0 };
        let path_budget = width.saturating_sub(prefix_w + used_suffix_w).max(1);
        let display_path = left_truncate_path(path, path_budget);
        let path_w = UnicodeWidthStr::width(display_path.as_str());

        let mut spans = vec![
            Span::styled(prefix, border_st),
            Span::styled(
                display_path,
                Style::default()
                    .fg(file_link_color())
                    .add_modifier(Modifier::UNDERLINED),
            ),
        ];
        if let Some((a, d)) = show_counts {
            spans.push(Span::styled(" · ", dim_st));
            spans.push(Span::styled(format!("+{a}"), Style::default().fg(add_fg)));
            spans.push(Span::styled(" ", dim_st));
            spans.push(Span::styled(format!("-{d}"), Style::default().fg(del_fg)));
        }

        out.file_links.push(PreparedFileLink {
            abs_line: line_idx,
            col_start: prefix_w,
            col_width: path_w,
            path: path.to_string(),
            line_number: target_line,
        });
        out.lines.push(Line::from(spans).left_aligned());
    };

    // Determine initial header path and first changed line number.
    let first_path = visible_rows
        .iter()
        .find_map(|r| r.file_path.as_deref())
        .or(default_file_path);
    let first_changed_line = rows
        .iter()
        .find(|r| {
            matches!(
                r.kind,
                StructuredDiffRowKind::Add | StructuredDiffRowKind::Del
            )
        })
        .and_then(|r| r.new_line.or(r.old_line));

    let has_multiple_files = {
        let mut unique = None;
        let mut multi = false;
        for r in rows {
            if let Some(p) = r.file_path.as_deref() {
                match unique {
                    None => unique = Some(p),
                    Some(prev) if prev != p => {
                        multi = true;
                        break;
                    }
                    _ => {}
                }
            }
        }
        multi
    };

    if let Some(path) = first_path {
        let counts = if has_multiple_files {
            None
        } else {
            Some((total_adds, total_dels))
        };
        emit_file_header(&mut out, "╭", path, counts, first_changed_line);
    } else {
        out.lines.push(
            Line::from(vec![
                Span::styled(format!("{indent}╭─ "), border_st),
                Span::styled(format!("+{total_adds}"), Style::default().fg(add_fg)),
                Span::styled(" ", dim_st),
                Span::styled(format!("-{total_dels}"), Style::default().fg(del_fg)),
            ])
            .left_aligned(),
        );
    }

    let mut active_file = first_path.map(str::to_string);

    // Gutter geometry: `{indent}│ ` + optional `{num:>num_w} ` + `{sign} `
    let rail_prefix = format!("{indent}│ ");
    let rail_w = UnicodeWidthStr::width(rail_prefix.as_str());
    let inner_gutter_w = if num_w > 0 { num_w + 1 + 2 } else { 2 }; // `{num} + ` or `+ `
    let content_budget = width.saturating_sub(rail_w + inner_gutter_w).max(1);

    for ((row, hl_spans), word_ranges) in visible_rows.iter().zip(highlighted).zip(word_diffs) {
        // Emit mid-card file divider when a multi-file patch switches files.
        if let Some(row_path) = row.file_path.as_deref()
            && active_file.as_deref() != Some(row_path)
        {
            emit_file_header(&mut out, "├", row_path, None, row.new_line.or(row.old_line));
            active_file = Some(row_path.to_string());
        }

        match row.kind {
            StructuredDiffRowKind::HunkHeader => {
                let hdr = right_truncate_cells(&row.content, content_budget);
                let pad = if num_w > 0 {
                    format!("{:>num_w$}   ", "·")
                } else {
                    "  ".to_string()
                };
                out.lines.push(
                    Line::from(vec![
                        Span::styled(rail_prefix.clone(), border_st),
                        Span::styled(pad, dim_st),
                        Span::styled(hdr, dim_st),
                    ])
                    .left_aligned(),
                );
            }
            StructuredDiffRowKind::Context
            | StructuredDiffRowKind::Add
            | StructuredDiffRowKind::Del => {
                let (row_bg, word_bg, sign, sign_fg) = match row.kind {
                    StructuredDiffRowKind::Add => (
                        Some(diff_added_bg()),
                        Some(diff_added_word_bg()),
                        "+",
                        add_fg,
                    ),
                    StructuredDiffRowKind::Del => (
                        Some(diff_removed_bg()),
                        Some(diff_removed_word_bg()),
                        "-",
                        del_fg,
                    ),
                    StructuredDiffRowKind::Context => (None, None, " ", dim_color()),
                    StructuredDiffRowKind::HunkHeader => unreachable!(),
                };

                let styled_code =
                    apply_diff_styling_to_spans(hl_spans, row_bg, word_bg, &word_ranges);
                let wrapped = wrap_spans_to_cell_width(&styled_code, content_budget);
                let line_num = match row.kind {
                    StructuredDiffRowKind::Del => row.old_line.or(row.new_line),
                    _ => row.new_line.or(row.old_line),
                };

                for (wrap_idx, chunk) in wrapped.into_iter().enumerate() {
                    let mut spans = vec![Span::styled(rail_prefix.clone(), border_st)];
                    let (num_str, marker) = if wrap_idx == 0 {
                        let ns = if num_w > 0 {
                            line_num
                                .map(|n| format!("{n:>num_w$} "))
                                .unwrap_or_else(|| " ".repeat(num_w + 1))
                        } else {
                            String::new()
                        };
                        (ns, format!("{sign} "))
                    } else {
                        let ns = if num_w > 0 {
                            " ".repeat(num_w + 1)
                        } else {
                            String::new()
                        };
                        (ns, "↪ ".to_string())
                    };

                    if let Some(bg) = row_bg {
                        if !num_str.is_empty() {
                            let safe_num_fg = ensure_contrast_on_bg(dim_color(), bg, 3.2);
                            spans.push(Span::styled(
                                num_str,
                                Style::default().fg(safe_num_fg).bg(bg),
                            ));
                        }
                        let safe_sign_fg = ensure_contrast_on_bg(sign_fg, bg, 4.5);
                        let mut marker_style = Style::default().fg(safe_sign_fg).bg(bg);
                        if wrap_idx == 0 {
                            marker_style = marker_style.bold();
                        }
                        spans.push(Span::styled(marker, marker_style));
                        spans.extend(chunk);
                        pad_spans_with_bg(&mut spans, width, bg);
                    } else {
                        if !num_str.is_empty() {
                            spans.push(Span::styled(num_str, dim_st));
                        }
                        spans.push(Span::styled(marker, dim_st));
                        spans.extend(chunk);
                    }

                    out.lines.push(Line::from(spans).left_aligned());
                }
            }
        }
    }

    // Fold / expand / collapse footer control inside the card rail.
    let hint_budget = width.saturating_sub(rail_w).max(1);
    if hidden_count > 0 {
        let toggle_line = out.lines.len();
        if hit_safety_cap {
            let label = right_truncate_cells(
                &format!("… +{hidden_count} more lines (press ctrl+o for full transcript)"),
                hint_budget,
            );
            out.lines.push(
                Line::from(vec![
                    Span::styled(rail_prefix.clone(), border_st),
                    Span::styled(label, dim_st),
                ])
                .left_aligned(),
            );
        } else {
            let prefix_text = format!("… +{hidden_count} more lines ");
            let action_text = if tool_key.is_some() {
                "(click to expand · ctrl+o)"
            } else {
                "(ctrl+o to expand)"
            };
            let full_text =
                right_truncate_cells(&format!("{prefix_text}{action_text}"), hint_budget);
            let full_w = UnicodeWidthStr::width(full_text.as_str());

            let mut spans = vec![Span::styled(rail_prefix.clone(), border_st)];
            if full_text == format!("{prefix_text}{action_text}") {
                spans.push(Span::styled(prefix_text, dim_st));
                spans.push(Span::styled(
                    action_text,
                    Style::default().fg(theme::accent_color()),
                ));
            } else {
                spans.push(Span::styled(full_text, dim_st));
            }
            out.lines.push(Line::from(spans).left_aligned());

            if let Some(key) = tool_key {
                out.toggle = Some(PreparedToolToggle {
                    abs_line: toggle_line,
                    col_start: rail_w,
                    col_width: full_w,
                    tool_key: key.to_string(),
                });
            }
        }
    }

    if is_expanded
        && total_rows > MAX_INLINE_DIFF_LINES + 1
        && let Some(key) = tool_key
    {
        let toggle_line = out.lines.len();
        let label = right_truncate_cells("▾ collapse diff", hint_budget);
        let label_w = UnicodeWidthStr::width(label.as_str());
        out.lines.push(
            Line::from(vec![
                Span::styled(rail_prefix.clone(), border_st),
                Span::styled(label, Style::default().fg(theme::accent_color())),
            ])
            .left_aligned(),
        );
        out.toggle = Some(PreparedToolToggle {
            abs_line: toggle_line,
            col_start: rail_w,
            col_width: label_w,
            tool_key: key.to_string(),
        });
    }

    out.lines
        .push(Line::from(Span::styled(format!("{indent}╰─"), border_st)).left_aligned());

    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_from_strings_preserves_context_and_line_numbers() {
        let old = "line1\nline2\nold_val\nline4\nline5\n";
        let new = "line1\nline2\nnew_val\nline4\nline5\n";
        let rows = rows_from_strings(old, new, 2, Some("src/a.rs"), 10, 10);
        assert_eq!(rows.len(), 6);
        assert_eq!(rows[0].kind, StructuredDiffRowKind::Context);
        assert_eq!(rows[0].old_line, Some(10));
        assert_eq!(rows[0].new_line, Some(10));
        assert_eq!(rows[1].kind, StructuredDiffRowKind::Context);
        assert_eq!(rows[2].kind, StructuredDiffRowKind::Del);
        assert_eq!(rows[2].old_line, Some(12));
        assert_eq!(rows[3].kind, StructuredDiffRowKind::Add);
        assert_eq!(rows[3].new_line, Some(12));
        assert_eq!(rows[4].kind, StructuredDiffRowKind::Context);
        assert_eq!(rows[4].new_line, Some(13));
    }

    #[test]
    fn word_diff_highlights_localized_token_change_and_skips_full_rewrite() {
        let (old_r, new_r) = compute_word_diff_ranges(
            "let count = compute_total(items, false);",
            "let count = compute_total(items, true);",
        )
        .expect("localized change should produce word diff ranges");
        assert_eq!(old_r.len(), 1);
        assert_eq!(new_r.len(), 1);
        assert_eq!(
            &"let count = compute_total(items, false);"[old_r[0].clone()],
            "false"
        );
        assert_eq!(
            &"let count = compute_total(items, true);"[new_r[0].clone()],
            "true"
        );

        assert!(
            compute_word_diff_ranges(
                "fn completely_different_a() { foo(); }",
                "struct BrandNewThing { bar: usize }",
            )
            .is_none(),
            "full rewrite above 0.45 threshold must skip word-level highlight"
        );
    }

    #[test]
    fn inline_diff_does_not_fold_single_remaining_line() {
        let new_13 = (1..=13)
            .map(|i| format!("let v{i} = {i};"))
            .collect::<Vec<_>>()
            .join("\n");
        let rows = rows_from_strings("", &new_13, 0, Some("src/demo.rs"), 1, 1);
        assert_eq!(rows.len(), 13);

        let rendered = render_inline_structured_diff(
            &rows,
            Some("src/demo.rs"),
            80,
            "  ",
            Some(MAX_INLINE_DIFF_LINES),
            Some("tool-1"),
            false,
        );
        assert!(
            rendered.toggle.is_none(),
            "13 lines (limit+1) must render all 13 without folding +1 line"
        );
        let text: Vec<String> = rendered.lines.iter().map(Line::to_string).collect();
        assert!(text.iter().any(|l| l.contains("v13")));
        assert!(!text.iter().any(|l| l.contains("more lines")));
    }

    #[test]
    fn inline_diff_folds_above_13_lines_and_respects_row_widths() {
        let new_20 = (1..=20)
            .map(|i| format!("pub fn example_{i}(arg: &str) -> usize {{ arg.len() + {i} }}"))
            .collect::<Vec<_>>()
            .join("\n");
        let rows = rows_from_strings("", &new_20, 0, Some("src/demo.rs"), 1, 1);

        for width in [48usize, 80, 120, 160] {
            let rendered = render_inline_structured_diff(
                &rows,
                Some("src/demo.rs"),
                width,
                "  ",
                Some(MAX_INLINE_DIFF_LINES),
                Some("tool-2"),
                false,
            );
            assert!(
                rendered.toggle.is_some(),
                "width {width} should emit toggle"
            );
            assert_eq!(rendered.file_links.len(), 1);
            assert_eq!(rendered.file_links[0].path, "src/demo.rs");

            for line in &rendered.lines {
                assert!(
                    line.width() <= width,
                    "line exceeded width {width}: got {} cells in {:?}",
                    line.width(),
                    line.to_string()
                );
            }

            // Added rows should be full-width padded with diff_added_bg.
            let add_line = &rendered.lines[1];
            assert_eq!(add_line.width(), width);
            assert!(
                add_line
                    .spans
                    .iter()
                    .any(|s| s.style.bg == Some(diff_added_bg())),
                "added row must carry theme diff_added_bg"
            );
        }
    }

    #[test]
    fn unified_diff_parser_preserves_context_and_hunk_line_numbers() {
        let patch = "\
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -10,4 +10,4 @@
 fn keep() {}
-let x = 1;
+let x = 2;
 fn after() {}
";
        let rows = rows_from_unified_diff(patch, None);
        assert_eq!(rows.len(), 4);
        assert_eq!(rows[0].kind, StructuredDiffRowKind::Context);
        assert_eq!(rows[0].old_line, Some(10));
        assert_eq!(rows[0].new_line, Some(10));
        assert_eq!(rows[1].kind, StructuredDiffRowKind::Del);
        assert_eq!(rows[1].old_line, Some(11));
        assert_eq!(rows[2].kind, StructuredDiffRowKind::Add);
        assert_eq!(rows[2].new_line, Some(11));
        assert_eq!(rows[3].kind, StructuredDiffRowKind::Context);
        assert_eq!(rows[3].new_line, Some(12));
    }

    #[test]
    fn context_line_with_checkmark_colon_is_not_misparsed_as_file_header() {
        let patch = "\
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -1,3 +1,3 @@
 ✓ ok: keep this context line
-let a = 1;
+let a = 2;
";
        let rows = rows_from_unified_diff(patch, None);
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].kind, StructuredDiffRowKind::Context);
        assert_eq!(rows[0].file_path.as_deref(), Some("src/lib.rs"));
        assert_eq!(rows[1].file_path.as_deref(), Some("src/lib.rs"));
    }

    #[test]
    fn narrow_inline_diff_never_exceeds_row_width_and_handles_blank_lines() {
        let rows = rows_from_strings(
            "a\n\nb\n",
            "a\n\nc\n",
            1,
            Some("very/long/dir/file.rs"),
            1,
            1,
        );
        for width in [16usize, 24, 32] {
            let rendered = render_inline_structured_diff(
                &rows,
                Some("very/long/dir/file.rs"),
                width,
                "  ",
                Some(MAX_INLINE_DIFF_LINES),
                Some("t"),
                false,
            );
            for line in &rendered.lines {
                assert!(
                    line.width() <= width,
                    "width={width}: line exceeded budget ({} cells): {:?}",
                    line.width(),
                    line.to_string()
                );
            }
            // Header must preserve the filename rather than truncating it away.
            assert!(
                rendered.lines[0].to_string().contains("file.rs"),
                "width={width}: header lost filename: {:?}",
                rendered.lines[0].to_string()
            );
        }
    }

    #[test]
    fn context_line_starting_with_digits_plus_inside_hunk_stays_context() {
        let patch = "\
--- a/math.rs
+++ b/math.rs
@@ -10,3 +10,3 @@
 1+ 2
-let x = 3;
+let x = 4;
";
        let rows = rows_from_unified_diff(patch, None);
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].kind, StructuredDiffRowKind::Context);
        assert_eq!(rows[0].old_line, Some(10));
        assert_eq!(rows[0].new_line, Some(10));
        assert_eq!(rows[0].content, "1+ 2");
    }

    #[test]
    fn render_hunk_lines_expands_tabs_and_pads_exact_width() {
        let rows = rows_from_strings("\told_call()\n", "\tnew_call()\n", 0, Some("main.go"), 1, 1);
        let lines = render_hunk_lines(&rows, Some("go"), true, Some(60));
        assert_eq!(lines.len(), 2);
        for line in &lines {
            let text = line.to_string();
            assert!(!text.contains('\t'), "tab must be expanded: {text:?}");
            assert_eq!(line.width(), 60, "padded width must match fill_width");
        }
    }
}
